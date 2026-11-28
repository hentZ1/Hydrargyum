use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async, connect_async_tls_with_config,
    tungstenite::Message,
};

use crate::modules::protocol::{
    ClientMessage, EncryptedSignal, ErrorCode, IceServer, PeerId, ServerMessage, SignalPayload,
    validate_rendezvous_url as validate_url,
};
use crate::modules::webrtc_transport::crypto::{AeadContext, RoomSecret, decrypt, encrypt};

use super::SignalingError;
use super::tls::pinned_client_config;
use crate::modules::protocol::TLS_FINGERPRINT_LEN;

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

/// Cliente WebSocket do Rendezvous.
///
/// A conexão tem duas tasks: uma escreve comandos e outra lê eventos. A mídia
/// nunca passa por aqui. Todos os payloads de `Signal` (SDP, candidatos ICE)
/// são cifrados com AEAD antes de sair e decifrados ao chegar, usando o
/// room secret compartilhado apenas entre os clientes.
pub struct SignalingClient {
    tx: mpsc::UnboundedSender<ClientMessage>,
    peer_id: PeerId,
    secret: RoomSecret,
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
            Some(fingerprint),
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
        fingerprint: Option<&[u8; TLS_FINGERPRINT_LEN]>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        let url = url.trim();
        validate_rendezvous_url(url, allow_insecure || cfg!(debug_assertions))?;

        // Valida o room secret cedo, antes de estabelecer a conexão.
        let _cipher = AeadContext::new(room_secret)?;

        let socket = match fingerprint {
            Some(fingerprint) => {
                let config = pinned_client_config(fingerprint).map_err(|_| {
                    SignalingError::Transport("falha na configuração TLS".to_owned())
                })?;
                let (socket, _) = connect_async_tls_with_config(
                    url,
                    None,
                    false,
                    Some(Connector::Rustls(config)),
                )
                .await?;
                socket
            }
            None => connect_async(url).await?.0,
        };
        let (mut sink, mut stream) = socket.split();

        let register = ClientMessage::Register {
            room: room.to_owned(),
            peer_id,
            display_name: display_name.to_owned(),
        };
        sink.send(Message::Text(serde_json::to_string(&register)?.into()))
            .await?;

        let (command_tx, mut command_rx) = mpsc::unbounded_channel::<ClientMessage>();
        let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<SignalingEvent>();

        let secret = room_secret.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    command = command_rx.recv() => {
                        let Some(command) = command else { break; };
                        let serialized = match serde_json::to_string(&command) {
                            Ok(value) => value,
                            Err(error) => {
                                log::warn!("sinalização: falha ao serializar comando: {error}");
                                continue;
                            }
                        };

                        if sink.send(Message::Text(serialized.into())).await.is_err() {
                            break;
                        }
                    }
                    pong = pong_rx.recv() => {
                        let Some(pong) = pong else { break; };
                        if sink.send(Message::Pong(pong.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }

            let _ = sink.close().await;
        });

        let event_tx_closed = event_tx;
        let secret_for_read = secret.clone();
        tokio::spawn(async move {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ServerMessage>(&text) {
                            Ok(ServerMessage::Registered { peers }) => {
                                if event_tx_closed
                                    .send(SignalingEvent::Registered { peers })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(ServerMessage::PeerJoined {
                                peer_id,
                                display_name,
                            }) => {
                                if event_tx_closed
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
                                if event_tx_closed
                                    .send(SignalingEvent::PeerLeft { peer_id })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(ServerMessage::Relay { from, payload }) => {
                                match decrypt(&secret_for_read, &payload.nonce, &payload.sealed) {
                                    Ok(json) => {
                                        match serde_json::from_slice::<SignalPayload>(&json) {
                                            Ok(signal) => {
                                                if event_tx_closed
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
                                        }
                                    }
                                    Err(error) => {
                                        log::warn!(
                                            "sinalização: falha ao decifrar relay de {from}: {error}"
                                        );
                                    }
                                }
                            }
                            Ok(ServerMessage::IceConfig { ice_servers }) => {
                                if event_tx_closed
                                    .send(SignalingEvent::IceConfig { ice_servers })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(ServerMessage::Error { code, message }) => {
                                if event_tx_closed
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
                        let _ = pong_tx.send(data.to_vec());
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let reason = frame
                            .map(|frame| frame.reason.to_string())
                            .unwrap_or_else(|| "conexão fechada pelo servidor".to_owned());
                        let _ = event_tx_closed.send(SignalingEvent::Closed { reason });
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        let _ = event_tx_closed.send(SignalingEvent::Closed {
                            reason: error.to_string(),
                        });
                        break;
                    }
                    None => {
                        let _ = event_tx_closed.send(SignalingEvent::Closed {
                            reason: "conexão encerrada".to_owned(),
                        });
                        break;
                    }
                }
            }
        });

        Ok((
            Self {
                tx: command_tx,
                peer_id,
                secret,
            },
            event_rx,
        ))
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

/// Aguarda a confirmação de registro sem consumir o receiver de eventos.
pub async fn wait_registered(
    events: &mut mpsc::UnboundedReceiver<SignalingEvent>,
    timeout: Duration,
) -> Result<Vec<PeerId>, SignalingError> {
    while let Ok(Some(event)) = tokio::time::timeout(timeout, events.recv()).await {
        match event {
            SignalingEvent::Registered { peers } => return Ok(peers),
            SignalingEvent::Error {
                code: ErrorCode::RoomFull,
                ..
            } => return Err(SignalingError::RoomFull),
            SignalingEvent::Closed { reason } => {
                return Err(SignalingError::Transport(reason));
            }
            _ => {}
        }
    }

    Err(SignalingError::Timeout)
}

fn validate_rendezvous_url(url: &str, allow_insecure: bool) -> Result<(), SignalingError> {
    validate_url(url, allow_insecure).map_err(|error| {
        SignalingError::InvalidUrl(match error {
            crate::modules::protocol::InviteError::InvalidRendezvousUrl => {
                "URL do Rendezvous inválida; use wss:// (ws:// apenas em LAN/debug)".to_owned()
            }
            other => other.to_string(),
        })
    })
}

// Mantém o tipo público do WebSocket nomeável em logs e testes, sem expor
// detalhes do tungstenite no restante da aplicação.
pub type SignalingSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[cfg(test)]
mod tests {
    use super::validate_rendezvous_url;

    #[test]
    fn aceita_wss_e_ws_local_apenas_com_bypass() {
        assert!(validate_rendezvous_url("wss://rendezvous.example.com", false).is_ok());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", true).is_ok());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", false).is_err());
        assert!(validate_rendezvous_url("ws://rendezvous.example.com", true).is_err());
        assert!(validate_rendezvous_url("http://rendezvous.example.com", false).is_err());
    }
}
