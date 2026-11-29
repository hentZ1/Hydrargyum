use std::time::Duration;

use thiserror::Error;

use crate::modules::signaling::SignalingError;

/// Erros da camada de transporte WebRTC.
///
/// Estes erros são tipados para a camada `call_session` mostrar mensagens
/// significativas ao usuário em vez de crashes ou mensagens genéricas.
///
/// As variantes cobrem:
/// - Falhas de signaling (WebSocket, JSON, timeout, URL inválida).
/// - Falhas de ICE (sem caminho, timeout, sem candidatos).
/// - Falhas de credenciais TURN (compatível com coturn via TURN REST API).
/// - Erros de transporte subjacente.
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("sinalização: {0}")]
    Signaling(#[from] SignalingError),

    #[error(
        "nenhum par de candidatos ICE funcionou para o peer {peer_id} (testados {candidatos_testados})"
    )]
    IceNoPath {
        peer_id: String,
        candidatos_testados: usize,
    },

    #[error("credenciais TURN rejeitadas para {url}: {motivo}")]
    TurnCredentials { url: String, motivo: String },

    #[error("timeout de conexão ICE após {timeout:?} para o peer {peer_id}")]
    IceTimeout { peer_id: String, timeout: Duration },

    #[error("erro WebRTC: {0}")]
    WebRtc(#[from] webrtc::error::Error),

    #[error("erro de JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("conexão encerrada: {contexto}")]
    Closed { contexto: String },

    #[error("peer {peer_id} não possui link na malha")]
    PeerNotFound { peer_id: String },

    #[error("estado inválido: {operacao} — {detalhe}")]
    InvalidState { operacao: String, detalhe: String },
}
