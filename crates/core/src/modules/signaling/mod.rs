//! Sinalização inicial via servidor Rendezvous.
//!
//! O servidor apenas conhece salas, identidades e envelopes de SDP/ICE. Não
//! recebe áudio, não mantém histórico e não decide quem é o host.

pub mod client;
pub mod config;
pub mod server;
pub mod tls;

use thiserror::Error;

use crate::modules::webrtc_transport::crypto::CryptoError;

pub use client::{SignalingClient, SignalingEvent, wait_registered};
pub use server::{IpPrefix, RendezvousConfig, RendezvousServer, serve};

#[derive(Debug, Error)]
pub enum SignalingError {
    #[error("erro de WebSocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),

    #[error("erro de JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("erro de cifragem: {0}")]
    Crypto(#[from] CryptoError),

    #[error("conexão de sinalização encerrada")]
    Closed,

    #[error("timeout aguardando o servidor de sinalização")]
    Timeout,

    #[error("sala cheia no Rendezvous")]
    RoomFull,

    #[error("erro de transporte: {0}")]
    Transport(String),

    #[error("URL do Rendezvous inválida: {0}")]
    InvalidUrl(String),
}
