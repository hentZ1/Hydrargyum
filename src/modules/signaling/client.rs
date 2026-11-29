use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use crate::modules::protocol::{
    ClientMessage, EncryptedSignal, ErrorCode, IceServer, PeerId, ServerMessage, SignalPayload,
    TLS_FINGERPRINT_LEN, validate_rendezvous_url as validate_url,
};
use crate::modules::webrtc_transport::crypto::{AeadContext, RoomSecret, decrypt, encrypt};

use super::SignalingError;
use super::tls::pinned_client_config;

/// Timeout para DNS + TCP + TLS + upgrade WebSocket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Limite para cada escrita no socket, evitando que Pongs fiquem presos atrás
/// de um relay lento.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// Eventos entregues pelo servidor Rendezvous ao restante da aplicação.
///
/// O payload de `Relay` já está decifrado: a cifragem/decifragem dos
/// envelopes `Signal` acontece dentro deste cliente, usando o room secret.
#[derive(Debug)]
pub enum SignalingEvent {
    Registered {
        peers: Vec<PeerId>,
    },
    PeerJoined {
        peer_id: PeerId,
        display_name: String,
    },
    PeerLeft {
        peer_id: PeerId,
    },
    Relay {
        from: PeerId,
        payload: SignalPayload,
    },
    IceConfig {
        ice_servers: Vec<IceServer>,
    },
    /// Erro tipado do Rendezvous (sala cheia, limite excedido, etc.).
    Error {
        code: ErrorCode,
        message: String,
    },
    Closed {
        reason: String,
    },
}

/// Resultado do registro, mantido em um canal separado dos eventos. Assim a
/// espera pelo `Registered` não descarta `IceConfig`/`Relay` que chegam junto.
#[derive(Clone, Debug)]
enum RegistrationResult {
    Registered(Vec<PeerId>),
    Error(ErrorCode, String),
    Closed(String),
}

#[derive(Clone, Debug)]
struct ConnectParams {
    url: String,
    room: String,
    peer_id: PeerId,
    display_name: String,
    room_secret: RoomSecret,
    allow_insecure: bool,
    fingerprint: Option<[u8; TLS_FINGERPRINT_LEN]>,
}

/// Cliente WebSocket do Rendezvous.
///
/// A conexão tem duas tasks: uma escreve comandos e outra lê eventos. A mídia
/// nunca passa por aqui. Todos os payloads de `Signal` (SDP, candidatos ICE)
/// são cifrados com AEAD antes de sair e decifrados ao chegar, usando o
/// room secret compartilhado apenas entre os clientes.
pub struct SignalingClient {
    tx: mpsc::UnboundedSender<ClientMessage>,
    pong_tx: mpsc::UnboundedSender<Vec<u8>>,
    event_tx: mpsc::UnboundedSender<SignalingEvent>,
    peer_id: PeerId,
    secret: RoomSecret,
    params: Arc<ConnectParams>,
    registration_tx: watch::Sender<Option<RegistrationResult>>,
    registration: watch::Receiver<Option<RegistrationResult>>,
}

fn websocket_config() -> WebSocketConfig {
    // O servidor pode responder com um erro logo acima de MAX_MESSAGE_SIZE;
    // manter a mesma margem evita fechar o socket antes de ler esse erro.
    let max = 1024 * 1024;
    WebSocketConfig::default()
        .max_message_size(Some(max))
        .max_frame_size(Some(max))
        .max_write_buffer_size(MAX_MESSAGE_SIZE * 4)
}

async fn establish(
    params: &ConnectParams,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, SignalingError> {
    let url = params.url.trim();
    validate_url(url, params.allow_insecure)
        .map_err(|error| SignalingError::InvalidUrl(error.to_string()))?;

    // Valida o room secret cedo, antes de estabelecer a conexão.
    let _cipher = AeadContext::new(&params.room_secret)?;

    let socket = match params.fingerprint {
        Some(fingerprint) => {
            let config = pinned_client_config(&fingerprint).map_err(|error| {
                SignalingError::Transport(format!("falha na configuração TLS: {error}"))
            })?;
            connect_async_tls_with_config(
                url,
                Some(websocket_config()),
                true, // disable_nagle: SDP/ICE são mensagens pequenas e interativas
                Some(Connector::Rustls(config)),
            )
            .await?
            .0
        }
        None => {
            connect_async_with_config(url, Some(websocket_config()), true)
                .await?
                .0
        }
    };

    Ok(socket)
}

fn notify_closed(
    flag: &AtomicBool,
    event_tx: &mpsc::UnboundedSender<SignalingEvent>,
    registration_tx: &watch::Sender<Option<RegistrationResult>>,
    reason: String,
) {
    if !flag.swap(true, Ordering::AcqRel) {
        let _ = event_tx.send(SignalingEvent::Closed {
            reason: reason.clone(),
        });
        if registration_tx.borrow().is_none() {
            let _ = registration_tx.send(Some(RegistrationResult::Closed(reason)));
        }
    }
}

fn spawn_writer<S>(
    mut sink: SplitSink<WebSocketStream<S>, Message>,
    mut command_rx: mpsc::UnboundedReceiver<ClientMessage>,
    mut pong_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    event_tx: mpsc::UnboundedSender<SignalingEvent>,
    registration_tx: watch::Sender<Option<RegistrationResult>>,
    closed: Arc<AtomicBool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                pong = pong_rx.recv() => {
                    let Some(pong) = pong else { break };
                    if tokio::time::timeout(
                        WRITE_TIMEOUT,
                        sink.send(Message::Pong(pong.into())),
                    ).await.is_err() {
                        break;
                    }
                }
                command = command_rx.recv() => {
                    let Some(command) = command else { break };
                    let serialized = match serde_json::to_string(&command) {
                        Ok(value) => value,
                        Err(error) => {
                            log::warn!("sinalização: falha ao serializar comando: {error}");
                            continue;
                        }
                    };
                    if tokio::time::timeout(
                        WRITE_TIMEOUT,
                        sink.send(Message::Text(serialized.into())),
                    ).await.is_err() {
                        break;
                    }
                }
            }
        }

        let _ = tokio::time::timeout(WRITE_TIMEOUT, sink.close()).await;
        notify_closed(
            &closed,
            &event_tx,
            &registration_tx,
            "canal de escrita encerrado".to_owned(),
        );
    });
}

fn spawn_reader<S>(
    mut stream: SplitStream<WebSocketStream<S>>,
    event_tx: mpsc::UnboundedSender<SignalingEvent>,
    pong_tx: mpsc::UnboundedSender<Vec<u8>>,
    registration_tx: watch::Sender<Option<RegistrationResult>>,
    secret: RoomSecret,
    closed: Arc<AtomicBool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<ServerMessage>(&text) {
                        Ok(ServerMessage::Registered { peers }) => {
                            if registration_tx.borrow().is_none() {
                                let _ = registration_tx
                                    .send(Some(RegistrationResult::Registered(peers.clone())));
                            }
                            if event_tx.send(SignalingEvent::Registered { peers }).is_err() {
                                break;
                            }
                        }
                        Ok(ServerMessage::PeerJoined {
                            peer_id,
                            display_name,
                        }) => {
                            if event_tx
                                .send(SignalingEvent::PeerJoined {
                                    peer_id,
                                    display_name,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(ServerMessage::PeerLeft { peer_id }) => {
                            if event_tx.send(SignalingEvent::PeerLeft { peer_id }).is_err() {
                                break;
                            }
                        }
                        Ok(ServerMessage::Relay { from, payload }) => {
                            match decrypt(&secret, &payload.nonce, &payload.sealed) {
                                Ok(json) => match serde_json::from_slice::<SignalPayload>(&json) {
                                    Ok(signal) => {
                                        if event_tx
                                            .send(SignalingEvent::Relay {
                                                from,
                                                payload: signal,
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    Err(error) => {
                                        log::warn!(
                                            "sinalização: falha ao desserializar payload decifrado: {error}"
                                        );
                                    }
                                },
                                Err(error) => {
                                    log::warn!(
                                        "sinalização: falha ao decifrar relay de {from}: {error}"
                                    );
                                }
                            }
                        }
                        Ok(ServerMessage::IceConfig { ice_servers }) => {
                            if event_tx
                                .send(SignalingEvent::IceConfig { ice_servers })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(ServerMessage::Error { code, message }) => {
                            if registration_tx.borrow().is_none() {
                                let _ = registration_tx.send(Some(RegistrationResult::Error(
                                    code.clone(),
                                    message.clone(),
                                )));
                            }
                            if event_tx
                                .send(SignalingEvent::Error { code, message })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(error) => {
                            log::warn!("sinalização: mensagem inválida: {error}");
                        }
                    }
                }
                Some(Ok(Message::Ping(data))) => {
                    // O tungstenite responde automaticamente ao Ping quando o
                    // reader continua sendo pollado; o envio manual entra na
                    // mesma fila do writer, com prioridade sobre os relays.
                    let _ = pong_tx.send(data.to_vec());
                }
                Some(Ok(Message::Close(frame))) => {
                    let reason = frame
                        .map(|frame| frame.reason.to_string())
                        .unwrap_or_else(|| "conexão fechada pelo servidor".to_owned());
                    notify_closed(&closed, &event_tx, &registration_tx, reason);
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    notify_closed(&closed, &event_tx, &registration_tx, error.to_string());
                    break;
                }
                None => {
                    notify_closed(
                        &closed,
                        &event_tx,
                        &registration_tx,
                        "conexão encerrada".to_owned(),
                    );
                    break;
                }
            }
        }
    });
}

impl SignalingClient {
    pub async fn connect(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
        room_secret: &RoomSecret,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        Self::connect_with_policy(url, room, peer_id, display_name, room_secret, false, None).await
    }

    /// Conexão com certificado fixado: o cliente confia apenas no certificado
    /// cuja impressão digital veio no convite do host.
    pub async fn connect_pinned(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
        room_secret: &RoomSecret,
        fingerprint: &[u8; TLS_FINGERPRINT_LEN],
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        Self::connect_with_policy(
            url,
            room,
            peer_id,
            display_name,
            room_secret,
            false,
            Some(*fingerprint),
        )
        .await
    }

    /// Bypass restrito aos testes de integração que usam um Rendezvous local.
    ///
    /// A aplicação e a CLI nunca chamam esta função: elas exigem `wss://`.
    #[doc(hidden)]
    pub async fn connect_insecure(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
        room_secret: &RoomSecret,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        Self::connect_with_policy(url, room, peer_id, display_name, room_secret, true, None).await
    }

    async fn connect_with_policy(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
        room_secret: &RoomSecret,
        allow_insecure: bool,
        fingerprint: Option<[u8; TLS_FINGERPRINT_LEN]>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        let params = Arc::new(ConnectParams {
            url: url.trim().to_owned(),
            room: room.to_owned(),
            peer_id,
            display_name: display_name.to_owned(),
            room_secret: room_secret.clone(),
            allow_insecure,
            fingerprint,
        });

        let socket = tokio::time::timeout(CONNECT_TIMEOUT, establish(&params))
            .await
            .map_err(|_| SignalingError::Timeout)??;

        let (command_tx, command_rx) = mpsc::unbounded_channel::<ClientMessage>();
        let (pong_tx, pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<SignalingEvent>();
        let (registration_tx, registration) = watch::channel(None);

        let (sink, stream) = socket.split();
        let closed = Arc::new(AtomicBool::new(false));
        spawn_writer(
            sink,
            command_rx,
            pong_rx,
            event_tx.clone(),
            registration_tx.clone(),
            Arc::clone(&closed),
        );
        spawn_reader(
            stream,
            event_tx.clone(),
            pong_tx.clone(),
            registration_tx.clone(),
            room_secret.clone(),
            closed,
        );

        let client = Self {
            tx: command_tx,
            pong_tx,
            event_tx,
            peer_id,
            secret: room_secret.clone(),
            params,
            registration_tx,
            registration,
        };
        client.send_register()?;

        Ok((client, event_rx))
    }

    fn send_register(&self) -> Result<(), SignalingError> {
        self.tx
            .send(ClientMessage::Register {
                room: self.params.room.clone(),
                peer_id: self.params.peer_id,
                display_name: self.params.display_name.clone(),
            })
            .map_err(|_| SignalingError::Closed)
    }

    /// Reconecta ao Rendezvous após uma queda, preservando o mesmo canal de
    /// eventos e aguardando o novo registro.
    pub async fn reconnect(&mut self, timeout: Duration) -> Result<Vec<PeerId>, SignalingError> {
        self.registration_tx.send_replace(None);
        let socket = tokio::time::timeout(timeout, establish(&self.params))
            .await
            .map_err(|_| SignalingError::Timeout)??;

        let (command_tx, command_rx) = mpsc::unbounded_channel::<ClientMessage>();
        let (pong_tx, pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (sink, stream) = socket.split();
        let closed = Arc::new(AtomicBool::new(false));
        spawn_writer(
            sink,
            command_rx,
            pong_rx,
            self.event_tx.clone(),
            self.registration_tx.clone(),
            Arc::clone(&closed),
        );
        spawn_reader(
            stream,
            self.event_tx.clone(),
            pong_tx.clone(),
            self.registration_tx.clone(),
            self.secret.clone(),
            closed,
        );
        self.tx = command_tx;
        self.pong_tx = pong_tx;
        self.send_register()?;
        self.wait_registered(timeout).await
    }

    /// Aguarda o registro com um único deadline, sem consumir os eventos.
    pub async fn wait_registered(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<PeerId>, SignalingError> {
        let mut registration = self.registration.clone();
        let outcome = tokio::time::timeout(timeout, async {
            loop {
                if let Some(result) = registration.borrow_and_update().clone() {
                    return result;
                }
                if registration.changed().await.is_err() {
                    return RegistrationResult::Closed("canal de registro encerrado".to_owned());
                }
            }
        })
        .await
        .map_err(|_| SignalingError::Timeout)?;

        match outcome {
            RegistrationResult::Registered(peers) => Ok(peers),
            RegistrationResult::Error(ErrorCode::RoomFull, _) => Err(SignalingError::RoomFull),
            RegistrationResult::Error(code, message) => Err(SignalingError::Transport(format!(
                "rendezvous: {code:?}: {message}"
            ))),
            RegistrationResult::Closed(reason) => Err(SignalingError::Transport(reason)),
        }
    }

    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// Cifra um `SignalPayload` e o envia ao rendezvous como envelope opaco.
    pub fn relay(&self, to: Option<PeerId>, payload: &SignalPayload) -> Result<(), SignalingError> {
        let json = serde_json::to_vec(payload).map_err(SignalingError::Json)?;
        let (nonce, sealed) = encrypt(&self.secret, &json).map_err(|error| {
            SignalingError::Transport(format!("falha ao cifrar sinal: {error}"))
        })?;
        self.tx
            .send(ClientMessage::Relay {
                to,
                payload: EncryptedSignal { nonce, sealed },
            })
            .map_err(|_| SignalingError::Closed)
    }

    pub fn broadcast(&self, payload: &SignalPayload) -> Result<(), SignalingError> {
        self.relay(None, payload)
    }

    pub fn leave(&self) -> Result<(), SignalingError> {
        self.tx
            .send(ClientMessage::Leave)
            .map_err(|_| SignalingError::Closed)
    }
}

/// Compatibilidade com chamadores que só possuem o canal de eventos.
///
/// Novos chamadores devem usar `SignalingClient::wait_registered`, que não
/// consome nenhum evento e reporta erros tipados do servidor.
pub async fn wait_registered(
    events: &mut mpsc::UnboundedReceiver<SignalingEvent>,
    timeout: Duration,
) -> Result<Vec<PeerId>, SignalingError> {
    let outcome = tokio::time::timeout(timeout, async {
        loop {
            match events.recv().await {
                Some(SignalingEvent::Registered { peers }) => {
                    return Ok(peers);
                }
                Some(SignalingEvent::Error { code, message }) => {
                    return Err(match code {
                        ErrorCode::RoomFull => SignalingError::RoomFull,
                        other => {
                            SignalingError::Transport(format!("rendezvous: {other:?}: {message}"))
                        }
                    });
                }
                Some(SignalingEvent::Closed { reason }) => {
                    return Err(SignalingError::Transport(reason));
                }
                Some(_) => continue,
                None => return Err(SignalingError::Closed),
            }
        }
    })
    .await
    .map_err(|_| SignalingError::Timeout)??;

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use crate::modules::protocol::validate_rendezvous_url;

    #[test]
    fn aceita_wss_e_ws_local_apenas_com_bypass() {
        assert!(validate_rendezvous_url("wss://rendezvous.example.com", false).is_ok());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", true).is_ok());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", false).is_err());
        assert!(validate_rendezvous_url("ws://rendezvous.example.com", true).is_err());
        assert!(validate_rendezvous_url("http://rendezvous.example.com", false).is_err());
    }
}
