//! Transporte WebRTC da malha P2P.
//!
//! Esta camada conhece `PeerConnection`, tracks, RTP e DataChannels. Ela não
//! importa `cpal`, `ring_buff`, `AudioEncoder` ou `AudioReceiver`: o acoplamento
//! com áudio fica em `call_session::audio_bridge`.

pub mod config;
pub mod control;
pub mod crypto;
pub mod error;
pub mod mesh;
pub mod peer;

use rtc::rtp;
use webrtc::peer_connection::RTCIceCandidateInit;
use webrtc::peer_connection::RTCPeerConnectionState;

use crate::modules::protocol::{ControlMessage, PeerId};

pub use config::{MAX_PARTICIPANTS, TransportConfig};
pub use control::{ChannelRole, channel_role};
pub use mesh::{MeshTransport, OutboundSignal};
pub use peer::PeerLink;

/// Erros estendidos do transporte WebRTC.
///
/// Esta enumeração foi definida em `error.rs` com variantes para signaling,
/// ICE e TURN, estendendo a enumeração base. Re-exportada de
/// `crate::modules::webrtc_transport::error::TransportError`.
pub use crate::modules::webrtc_transport::error::TransportError;

/// Eventos emitidos pelos handlers das `PeerConnection`.
#[derive(Debug)]
pub enum TransportEvent {
    /// Fim da coleta de candidatos ICE (sem trickle): todos os candidatos
    /// locais de uma vez, para envio único via signaling.
    IceGatheringDone {
        peer_id: PeerId,
        candidates: Vec<RTCIceCandidateInit>,
    },
    LocalIceCandidate {
        peer_id: PeerId,
        candidate: RTCIceCandidateInit,
    },
    InboundRtp {
        peer_id: PeerId,
        packet: rtp::Packet,
    },
    ControlMessage {
        peer_id: PeerId,
        message: ControlMessage,
    },
    ControlChannelOpen {
        peer_id: PeerId,
    },
    ConnectionStateChanged {
        peer_id: PeerId,
        state: RTCPeerConnectionState,
    },
    RemoteTrackEnded {
        peer_id: PeerId,
    },
}
