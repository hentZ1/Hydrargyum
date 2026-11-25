use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::modules::protocol::{ClientMessage, PeerId, ServerMessage, SignalPayload};

use super::SignalingError;

/// Eventos entregues pelo servidor Rendezvous ao restante da aplicação.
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
    Closed {
        reason: String,
    },
}

/// Cliente WebSocket do Rendezvous.
///
/// A conexão tem duas tasks: uma escreve comandos e outra lê eventos. A mídia
/// nunca passa por aqui.
pub struct SignalingClient {
    tx: mpsc::UnboundedSender<ClientMessage>,
    peer_id: PeerId,
}

impl SignalingClient {
    pub async fn connect(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        Self::connect_with_policy(url, room, peer_id, display_name, false).await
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
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        Self::connect_with_policy(url, room, peer_id, display_name, true).await
    }

    async fn connect_with_policy(
        url: &str,
        room: &str,
        peer_id: PeerId,
        display_name: &str,
        allow_insecure: bool,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>), SignalingError> {
        let url = url.trim();
        validate_rendezvous_url(url, allow_insecure)?;
        let (socket, _) = connect_async(url).await?;
        let (mut sink, mut stream) = socket.split();

        let register = ClientMessage::Register {
            room: room.to_owned(),
            peer_id,
            display_name: display_name.to_owned(),
        };
        sink.send(Message::Text(serde_json::to_string(&register)?.into()))
            .await?;

        let (command_tx, mut command_rx) = mpsc::unbounded_channel::<ClientMessage>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<SignalingEvent>();

        tokio::spawn(async move {
            while let Some(command) = command_rx.recv().await {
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

            let _ = sink.close().await;
        });

        let event_tx_closed = event_tx;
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
                                if event_tx_closed
                                    .send(SignalingEvent::Relay { from, payload })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(ServerMessage::Error { message }) => {
                                log::warn!("sinalização: erro do servidor: {message}");
                            }
                            Err(error) => {
                                log::warn!("sinalização: mensagem inválida: {error}");
                            }
                        }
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
            },
            event_rx,
        ))
    }

    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    pub fn relay(&self, to: Option<PeerId>, payload: SignalPayload) -> Result<(), SignalingError> {
        self.tx
            .send(ClientMessage::Relay { to, payload })
            .map_err(|_| SignalingError::Closed)
    }

    pub fn broadcast(&self, payload: SignalPayload) -> Result<(), SignalingError> {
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
            SignalingEvent::Closed { reason } => {
                return Err(SignalingError::Transport(reason));
            }
            _ => {}
        }
    }

    Err(SignalingError::Timeout)
}

fn validate_rendezvous_url(url: &str, allow_insecure: bool) -> Result<(), SignalingError> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("wss://") {
        return Ok(());
    }
    if allow_insecure && lower.starts_with("ws://") {
        return Ok(());
    }

    Err(SignalingError::InvalidUrl(
        "use wss://; conexões ws:// são aceitas apenas em testes internos".to_owned(),
    ))
}

// Mantém o tipo público do WebSocket nomeável em logs e testes, sem expor
// detalhes do tungstenite no restante da aplicação.
pub type SignalingSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[cfg(test)]
mod tests {
    use super::validate_rendezvous_url;

    #[test]
    fn exige_wss_sem_bypass_de_teste() {
        assert!(validate_rendezvous_url("wss://rendezvous.example.com", false).is_ok());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", false).is_err());
        assert!(validate_rendezvous_url("http://rendezvous.example.com", false).is_err());
        assert!(validate_rendezvous_url("ws://127.0.0.1:9000", true).is_ok());
    }
}
