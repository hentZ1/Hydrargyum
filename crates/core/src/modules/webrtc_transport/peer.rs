use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::SSRC;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use tokio::sync::Mutex;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceCandidateInit,
    RTCIceGatheringState, RTCPeerConnectionIceErrorEvent, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState, Registry,
};

use crate::modules::audio_types::{FRAME_MS, OPUS_PAYLOAD_TYPE};
use crate::modules::protocol::{CONTROL_CHANNEL_LABEL, ControlMessage, ParticipantId, PeerId};

use super::config::TransportConfig;
use super::control::{ChannelRole, channel_role, decode_control, encode_control_mut};
use super::{TransportError, TransportEvent};

/// Estado compartilhado entre o `PeerLink` e o handler da `PeerConnection`.
struct SharedState {
    control: Mutex<Option<Arc<dyn DataChannel>>>,
    connected: AtomicBool,
    control_ready: AtomicBool,
    /// Snapshot local usado como fallback quando a coleta termina. O envio
    /// normal continua sendo trickle ICE (um evento por candidato).
    /// Limitado para evitar crescimento ilimitado de memória.
    gathered_candidates: Mutex<Vec<RTCIceCandidateInit>>,
}

const MAX_GATHERED_CANDIDATES: usize = 32;
const MAX_PENDING_CANDIDATES: usize = 32;

/// Uma conexão WebRTC direta com outro participante.
pub struct PeerLink {
    pub peer_id: PeerId,
    pub participant_id: ParticipantId,
    pub pc: Arc<dyn PeerConnection>,
    local_track: Arc<TrackLocalStaticSample>,
    ssrc: SSRC,
    payload_type: u8,
    shared: Arc<SharedState>,
    polite: bool,
    has_local_offer: AtomicBool,
    remote_description_set: AtomicBool,
    remote_ufrag: Mutex<Option<String>>,
    negotiation_id: AtomicU64,
    negotiation_lock: Mutex<()>,
    pending_candidates: Mutex<Vec<RTCIceCandidateInit>>,
    /// Reiniciado em cada ICE restart para dar uma nova janela de timeout.
    created_at: StdMutex<Instant>,
}

impl PeerLink {
    pub async fn new(
        local_peer_id: PeerId,
        peer_id: PeerId,
        participant_id: ParticipantId,
        config: &TransportConfig,
        event_tx: tokio::sync::mpsc::UnboundedSender<TransportEvent>,
    ) -> Result<Self, TransportError> {
        config.validate_ice_config()?;

        let shared = Arc::new(SharedState {
            control: Mutex::new(None),
            connected: AtomicBool::new(false),
            control_ready: AtomicBool::new(false),
            gathered_candidates: Mutex::new(Vec::new()),
        });

        let handler = Arc::new(TransportHandler {
            peer_id,
            event_tx: event_tx.clone(),
            shared: Arc::clone(&shared),
        });

        let mut media_engine = TransportConfig::media_engine()?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;

        // Timeouts mais curtos que os defaults da biblioteca (5s/25s): uma
        // conexão morta precisa ser detectada dentro do peer_timeout da malha.
        let setting_engine = SettingEngineBuilder::new()
            .with_ice_timeouts(
                Some(Duration::from_secs(3)),
                Some(Duration::from_secs(8)),
                Some(Duration::from_secs(2)),
            )
            .with_dcep_handshake_timeout(Some(Duration::from_secs(5)))
            .with_multicast_dns_mode(MulticastDnsMode::Disabled)
            .build();

        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(config.rtc_configuration())
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(handler)
                .with_setting_engine(setting_engine)
                .with_udp_addrs(vec![config.udp_bind.clone()])
                .build()
                .await?,
        );

        let ssrc = (uuid::Uuid::new_v4().as_u128() as u32) ^ participant_id.rotate_left(16);
        let codec = TransportConfig::opus_parameters().rtp_codec;
        let media_track = MediaStreamTrack::new(
            format!("hydrargyum-{local_peer_id}"),
            format!("audio-{peer_id}"),
            "hydrargyum microphone".to_owned(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec,
                ..Default::default()
            }],
        );
        let local_track = Arc::new(TrackLocalStaticSample::new(Instant::now(), media_track)?);
        pc.add_track(Arc::clone(&local_track) as Arc<dyn TrackLocal>)
            .await?;

        // Apenas o lado com menor PeerId cria o canal de controle. Isso
        // elimina a criação duplicada do canal e complementa o Perfect
        // Negotiation, no qual o lado com maior PeerId é o "polite".
        let is_offerer = local_peer_id < peer_id;
        if is_offerer {
            let channel = pc.create_data_channel(CONTROL_CHANNEL_LABEL, None).await?;
            *shared.control.lock().await = Some(Arc::clone(&channel));
            spawn_data_channel_reader(peer_id, channel, Arc::clone(&shared), event_tx);
        }

        Ok(Self {
            peer_id,
            participant_id,
            pc,
            local_track,
            ssrc,
            payload_type: OPUS_PAYLOAD_TYPE,
            shared,
            polite: local_peer_id > peer_id,
            has_local_offer: AtomicBool::new(false),
            remote_description_set: AtomicBool::new(false),
            remote_ufrag: Mutex::new(None),
            negotiation_id: AtomicU64::new(0),
            negotiation_lock: Mutex::new(()),
            pending_candidates: Mutex::new(Vec::new()),
            created_at: StdMutex::new(Instant::now()),
        })
    }

    /// Retorna `true` se a conexão ainda não foi estabelecida e já excedeu o
    /// `timeout` desde a criação deste `PeerLink`.
    pub fn is_connection_timed_out(&self, timeout: Duration) -> bool {
        !self.is_connected()
            && self
                .created_at
                .lock()
                .is_ok_and(|created| created.elapsed() > timeout)
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }

    pub fn has_control_channel(&self) -> bool {
        self.shared.control_ready.load(Ordering::Acquire)
    }

    pub fn is_offerer(&self) -> bool {
        !self.polite
    }

    /// Aplica uma nova configuração ICE (URLs/credenciais) nesta conexão.
    pub async fn apply_configuration(
        &self,
        config: &TransportConfig,
    ) -> Result<(), TransportError> {
        self.pc
            .set_configuration(config.rtc_configuration())
            .await?;
        Ok(())
    }

    /// Cria a oferta inicial. Retorna `(negotiation_id, sdp)`.
    pub async fn create_offer(&self) -> Result<(u64, String), TransportError> {
        let _guard = self.negotiation_lock.lock().await;
        let offer = self.pc.create_offer(None).await?;
        self.pc.set_local_description(offer.clone()).await?;
        self.has_local_offer.store(true, Ordering::Release);
        let id = self.negotiation_id.fetch_add(1, Ordering::AcqRel) + 1;
        Ok((id, offer.sdp))
    }

    /// Reinicia o ICE e cria uma nova oferta para este peer.
    ///
    /// Chamado quando o peer estourou o timeout de ICE. Candidatos da geração
    /// anterior são descartados para não serem aplicados com ufrag antigo.
    pub async fn restart_negotiation(&self) -> Result<(u64, String), TransportError> {
        let _guard = self.negotiation_lock.lock().await;
        self.reset_remote_negotiation().await;

        self.pc.restart_ice().await?;
        let offer = self.pc.create_offer(None).await?;
        self.pc.set_local_description(offer.clone()).await?;
        self.has_local_offer.store(true, Ordering::Release);
        if let Ok(mut created_at) = self.created_at.lock() {
            *created_at = Instant::now();
        }
        let id = self.negotiation_id.fetch_add(1, Ordering::AcqRel) + 1;
        Ok((id, offer.sdp))
    }

    /// Aplica uma oferta remota e devolve a resposta.
    ///
    /// Se já existir uma oferta local, o lado "polite" faz rollback e aceita a
    /// remota; o lado "impolite" ignora a oferta concorrente.
    pub async fn accept_offer(
        &self,
        negotiation_id: u64,
        sdp: String,
    ) -> Result<Option<String>, TransportError> {
        let _guard = self.negotiation_lock.lock().await;
        self.reject_stale_negotiation(negotiation_id)?;

        if self.has_local_offer.load(Ordering::Acquire) {
            if !self.polite {
                log::debug!(
                    "peer {}: oferta concorrente ignorada (impolite)",
                    self.peer_id
                );
                return Ok(None);
            }

            let rollback = RTCSessionDescription::rollback(None)?;
            self.pc.set_local_description(rollback).await?;
            self.has_local_offer.store(false, Ordering::Release);
            self.reset_remote_negotiation().await;
        }

        let ufrag = sdp_ice_ufrag(&sdp);
        let offer = RTCSessionDescription::offer(sdp)?;
        self.pc.set_remote_description(offer).await?;
        self.remote_description_set.store(true, Ordering::Release);
        *self.remote_ufrag.lock().await = ufrag;
        self.drain_pending_candidates().await;

        let answer = self.pc.create_answer(None).await?;
        self.pc.set_local_description(answer.clone()).await?;
        self.has_local_offer.store(false, Ordering::Release);
        self.advance_negotiation(negotiation_id);
        Ok(Some(answer.sdp))
    }

    pub async fn accept_answer(
        &self,
        negotiation_id: u64,
        sdp: String,
    ) -> Result<(), TransportError> {
        let _guard = self.negotiation_lock.lock().await;
        self.reject_stale_negotiation(negotiation_id)?;

        let ufrag = sdp_ice_ufrag(&sdp);
        let answer = RTCSessionDescription::answer(sdp)?;
        self.pc.set_remote_description(answer).await?;
        self.has_local_offer.store(false, Ordering::Release);
        self.remote_description_set.store(true, Ordering::Release);
        *self.remote_ufrag.lock().await = ufrag;
        self.drain_pending_candidates().await;
        self.advance_negotiation(negotiation_id);
        Ok(())
    }

    pub async fn add_ice_candidate(
        &self,
        candidate: RTCIceCandidateInit,
    ) -> Result<(), TransportError> {
        // Sempre enfileira: a aplicação acontece sob `negotiation_lock`, depois
        // que a descrição remota da geração correspondente foi instalada.
        let _guard = self.negotiation_lock.lock().await;
        {
            let mut pending = self.pending_candidates.lock().await;
            // Limita o número de candidatos pendentes para evitar crescimento
            // ilimitado de memória.
            if pending.len() >= MAX_PENDING_CANDIDATES {
                let drain_len = pending.len() - MAX_PENDING_CANDIDATES + 1;
                pending.drain(..drain_len);
            }
            pending.push(candidate);
        }
        self.drain_pending_candidates().await;
        Ok(())
    }

    /// Drena candidatos pendentes. Chamado sempre com `negotiation_lock` tomado.
    async fn drain_pending_candidates(&self) {
        if !self.remote_description_set.load(Ordering::Acquire) {
            return;
        }

        let candidates = {
            let mut pending = self.pending_candidates.lock().await;
            std::mem::take(&mut *pending)
        };
        if candidates.is_empty() {
            return;
        }

        let active_ufrag = self.remote_ufrag.lock().await.clone();
        for candidate in candidates {
            if !ufrag_matches(
                active_ufrag.as_deref(),
                candidate.username_fragment.as_deref(),
            ) {
                log::debug!(
                    "peer {}: candidato ICE descartado por ufrag antigo",
                    self.peer_id
                );
                continue;
            }
            if let Err(error) = self.pc.add_ice_candidate(candidate).await {
                log::warn!(
                    "peer {}: falha ao aplicar candidato ICE pendente: {error}",
                    self.peer_id
                );
            }
        }
    }

    /// Rejeita negociações atrasadas (ex.: resposta de um offer já substituído).
    fn reject_stale_negotiation(&self, negotiation_id: u64) -> Result<(), TransportError> {
        let active = self.negotiation_id.load(Ordering::Acquire);
        if negotiation_id < active {
            log::debug!(
                "peer {}: negociação {negotiation_id} ignorada (ativa {active})",
                self.peer_id
            );
            return Err(TransportError::InvalidState {
                operacao: "negociação SDP".to_owned(),
                detalhe: format!("id {negotiation_id} é mais antigo que o ativo {active}"),
            });
        }
        Ok(())
    }

    fn advance_negotiation(&self, negotiation_id: u64) {
        self.negotiation_id
            .fetch_max(negotiation_id, Ordering::AcqRel);
    }

    /// Limpa todo o estado ligado à descrição remota atual.
    ///
    /// Os candidatos ICE pendentes são preservados: eles são aplicados por
    /// `drain_pending_candidates` depois que a descrição remota é definida.
    async fn reset_remote_negotiation(&self) {
        self.remote_description_set.store(false, Ordering::Release);
        *self.remote_ufrag.lock().await = None;
    }

    /// Envia um pacote Opus já codificado para este peer.
    pub async fn send_audio(&self, opus: &[u8]) -> Result<(), TransportError> {
        if !self.is_connected() {
            return Ok(());
        }

        let sample = Sample {
            data: Bytes::copy_from_slice(opus),
            timestamp: Instant::now(),
            duration: Duration::from_millis(u64::from(FRAME_MS)),
            ..Sample::new(Instant::now())
        };

        self.local_track
            .sample_writer(self.ssrc, self.payload_type)
            .write_sample(&sample)
            .await?;
        Ok(())
    }

    /// Envia uma mensagem de controle pelo DataChannel. Retorna `false` se o
    /// canal ainda não estiver disponível.
    pub async fn send_control(&self, message: &ControlMessage) -> Result<bool, TransportError> {
        // Clona o Arc e libera o guard ANTES de esperar o send: segurar o mutex
        // durante o await bloquearia o handler que substitui o DataChannel.
        let channel = {
            let guard = self.shared.control.lock().await;
            guard.as_ref().cloned()
        };
        let Some(channel) = channel else {
            return Ok(false);
        };

        if !self.shared.control_ready.load(Ordering::Acquire) {
            return Ok(false);
        }

        let data: BytesMut = encode_control_mut(message)?;
        channel.send(data).await?;
        Ok(true)
    }

    pub async fn close(&self) {
        let _ = self.pc.close().await;
        self.shared.connected.store(false, Ordering::Release);
        self.shared.control_ready.store(false, Ordering::Release);
        self.reset_remote_negotiation().await;
        self.shared.gathered_candidates.lock().await.clear();
    }
}

struct TransportHandler {
    peer_id: PeerId,
    event_tx: tokio::sync::mpsc::UnboundedSender<TransportEvent>,
    shared: Arc<SharedState>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for TransportHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        // Trickle ICE: cada candidato é enviado assim que é coletado. O fallback
        // `IceGatheringDone` é emitido quando a coleta termina (ver abaixo).
        if event.candidate.address.is_empty() {
            return;
        }

        match event.candidate.to_json() {
            Ok(candidate) => {
                let should_send = {
                    let mut gathered = self.shared.gathered_candidates.lock().await;
                    gathered.push(candidate.clone());
                    // Limita o número de candidatos armazenados para evitar
                    // crescimento ilimitado de memória.
                    if gathered.len() > MAX_GATHERED_CANDIDATES {
                        let drain_len = gathered.len() - MAX_GATHERED_CANDIDATES;
                        gathered.drain(..drain_len);
                    }
                    true
                };
                if should_send {
                    let _ = self.event_tx.send(TransportEvent::LocalIceCandidate {
                        peer_id: self.peer_id,
                        candidate,
                    });
                }
            }
            Err(error) => {
                log::warn!(
                    "peer {}: falha ao serializar candidato ICE: {error}",
                    self.peer_id
                );
            }
        }
    }

    async fn on_ice_candidate_error(&self, event: RTCPeerConnectionIceErrorEvent) {
        log::warn!(
            "peer {}: erro ao coletar candidato ICE (url={}, code={}, texto={})",
            self.peer_id,
            if event.url.is_empty() {
                "<none>"
            } else {
                event.url.as_str()
            },
            event.error_code,
            event.error_text
        );
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state != RTCIceGatheringState::Complete {
            return;
        }

        let candidates = {
            let mut gathered = self.shared.gathered_candidates.lock().await;
            std::mem::take(&mut *gathered)
        };
        let _ = self.event_tx.send(TransportEvent::IceGatheringDone {
            peer_id: self.peer_id,
            candidates,
        });
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let connected = state == RTCPeerConnectionState::Connected;
        self.shared.connected.store(connected, Ordering::Release);
        let _ = self.event_tx.send(TransportEvent::ConnectionStateChanged {
            peer_id: self.peer_id,
            state,
        });
    }

    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        let label = match data_channel.label().await {
            Ok(label) => label,
            Err(error) => {
                log::warn!(
                    "peer {}: falha ao ler label do DataChannel: {error}",
                    self.peer_id
                );
                return;
            }
        };

        if channel_role(&label) != Some(ChannelRole::Control) {
            log::debug!("peer {}: DataChannel ignorado ({label})", self.peer_id);
            return;
        }

        *self.shared.control.lock().await = Some(Arc::clone(&data_channel));
        spawn_data_channel_reader(
            self.peer_id,
            data_channel,
            Arc::clone(&self.shared),
            self.event_tx.clone(),
        );
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await != RtpCodecKind::Audio {
            return;
        }

        let peer_id = self.peer_id;
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            while let Some(event) = track.poll().await {
                match event {
                    TrackRemoteEvent::OnRtpPacket(packet) => {
                        if event_tx
                            .send(TransportEvent::InboundRtp { peer_id, packet })
                            .is_err()
                        {
                            break;
                        }
                    }
                    TrackRemoteEvent::OnEnded => {
                        let _ = event_tx.send(TransportEvent::RemoteTrackEnded { peer_id });
                        break;
                    }
                    _ => {}
                }
            }
        });
    }
}

fn spawn_data_channel_reader(
    peer_id: PeerId,
    channel: Arc<dyn DataChannel>,
    shared: Arc<SharedState>,
    event_tx: tokio::sync::mpsc::UnboundedSender<TransportEvent>,
) {
    tokio::spawn(async move {
        while let Some(event) = channel.poll().await {
            match event {
                DataChannelEvent::OnOpen => {
                    shared.control_ready.store(true, Ordering::Release);
                    let _ = event_tx.send(TransportEvent::ControlChannelOpen { peer_id });
                }
                DataChannelEvent::OnMessage(message) => {
                    match decode_control(message.data.as_ref()) {
                        Ok(message) => {
                            let _ =
                                event_tx.send(TransportEvent::ControlMessage { peer_id, message });
                        }
                        Err(error) => {
                            log::warn!("peer {peer_id}: controle inválido: {error}");
                        }
                    }
                }
                DataChannelEvent::OnClose | DataChannelEvent::OnClosing => {
                    shared.control_ready.store(false, Ordering::Release);
                    break;
                }
                DataChannelEvent::OnError => {
                    log::warn!("peer {peer_id}: erro no DataChannel de controle");
                }
                _ => {}
            }
        }
    });
}

/// Extrai o `ice-ufrag` remoto do SDP para validar a geração dos candidatos.
fn sdp_ice_ufrag(sdp: &str) -> Option<String> {
    sdp.lines().find_map(|line| {
        line.strip_prefix("a=ice-ufrag:")
            .map(str::trim)
            .filter(|ufrag| !ufrag.is_empty())
            .map(str::to_owned)
    })
}

/// Candidatos sem ufrag são aceitos (algumas implementações omitem o campo);
/// quando informado, o ufrag precisa ser o da descrição remota ativa.
fn ufrag_matches(active: Option<&str>, candidate: Option<&str>) -> bool {
    match (active, candidate) {
        (Some(active), Some(candidate)) => active == candidate,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrai_ufrag_do_sdp() {
        let sdp = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\na=ice-ufrag:abc123\r\na=ice-pwd:xyz\r\n";
        assert_eq!(sdp_ice_ufrag(sdp).as_deref(), Some("abc123"));
        assert_eq!(sdp_ice_ufrag("v=0\r\na=ice-pwd:xyz\r\n"), None);
    }

    #[test]
    fn ufrag_antigo_e_rejeitado() {
        assert!(ufrag_matches(Some("novo"), Some("novo")));
        assert!(!ufrag_matches(Some("novo"), Some("antigo")));
        assert!(ufrag_matches(Some("novo"), None));
        assert!(ufrag_matches(None, Some("qualquer")));
    }
}
