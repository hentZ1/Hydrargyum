use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use rtc::rtp;
use tokio::sync::{Mutex, mpsc};
use webrtc::peer_connection::{RTCIceCandidateInit, RTCIceServer};

use crate::modules::protocol::{ControlMessage, ParticipantId, PeerId, SignalPayload};

use super::config::TransportConfig;
use super::peer::PeerLink;
use super::{TransportError, TransportEvent};

/// Sinal que precisa ser enviado ao peer remoto pelo servidor Rendezvous.
#[derive(Clone, Debug)]
pub struct OutboundSignal {
    pub to: PeerId,
    pub payload: SignalPayload,
}

/// Malha de conexões diretas entre todos os participantes.
pub struct MeshTransport {
    local_peer_id: PeerId,
    config: TransportConfig,
    event_tx: mpsc::UnboundedSender<TransportEvent>,
    links: Mutex<HashMap<PeerId, Arc<PeerLink>>>,
    outbound_tx: mpsc::UnboundedSender<OutboundSignal>,
    pending_candidates: Mutex<HashMap<PeerId, Vec<RTCIceCandidateInit>>>,
    /// Candidatos já encaminhados por peer. Evita aplicar duas vezes o mesmo
    /// candidato quando trickle ICE e o fallback `IceGatheringDone` se encontram.
    seen_candidates: Mutex<HashMap<PeerId, HashSet<String>>>,
    /// Serializa a construção por peer: `ensure_peer` pode ser chamado ao
    /// mesmo tempo pelo loop da sessão e pelo relay de SDP, e dois
    /// `PeerConnection`s para o mesmo peer causam glare/fechamento prematuro.
    creating: Mutex<HashSet<PeerId>>,
}

const MAX_SEEN_CANDIDATES_PER_PEER: usize = 64;

impl MeshTransport {
    pub fn new(
        local_peer_id: PeerId,
        config: TransportConfig,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<TransportEvent>,
        mpsc::UnboundedReceiver<OutboundSignal>,
    ) {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();

        (
            Self {
                local_peer_id,
                config,
                event_tx,
                links: Mutex::new(HashMap::new()),
                outbound_tx,
                pending_candidates: Mutex::new(HashMap::new()),
                seen_candidates: Mutex::new(HashMap::new()),
                creating: Mutex::new(HashSet::new()),
            },
            event_rx,
            outbound_rx,
        )
    }

    pub fn local_peer_id(&self) -> PeerId {
        self.local_peer_id
    }

    pub async fn peer_ids(&self) -> Vec<PeerId> {
        self.links.lock().await.keys().copied().collect()
    }

    pub async fn has_link(&self, peer_id: PeerId) -> bool {
        self.links.lock().await.contains_key(&peer_id)
    }

    /// `true` se o link existe e a conexão foi estabelecida.
    pub async fn is_connected(&self, peer_id: PeerId) -> bool {
        self.link(peer_id)
            .await
            .is_some_and(|link| link.is_connected())
    }

    /// Substitui/funde os servidores ICE e aplica a nova configuração em todos
    /// os links existentes. Nenhum mutex é mantido durante os awaits.
    pub async fn update_ice_servers(
        &mut self,
        ice_servers: Vec<RTCIceServer>,
    ) -> Result<(), TransportError> {
        self.config.ice_servers = merge_ice_servers(&self.config.ice_servers, ice_servers);
        self.config.validate_ice_config()?;

        let links: Vec<Arc<PeerLink>> = {
            let links = self.links.lock().await;
            links.values().cloned().collect()
        };

        let mut first_error = None;
        for link in links {
            if let Err(error) = link.apply_configuration(&self.config).await {
                log::warn!(
                    "peer {}: falha ao atualizar configuração ICE: {error}",
                    link.peer_id
                );
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Reinicia o ICE de um peer e envia uma nova oferta pelo canal existente.
    pub async fn restart_peer(&self, peer_id: PeerId) -> Result<(), TransportError> {
        let link = self
            .link(peer_id)
            .await
            .ok_or_else(|| TransportError::PeerNotFound {
                peer_id: peer_id.to_string(),
            })?;

        let (negotiation_id, sdp) = link.restart_negotiation().await?;
        let _ = self.outbound_tx.send(OutboundSignal {
            to: peer_id,
            payload: SignalPayload::Offer {
                negotiation_id,
                sdp,
                participant_id: link.participant_id,
            },
        });
        Ok(())
    }

    /// Garante que existe um `PeerLink` para o peer. O lado com menor
    /// `PeerId` inicia a oferta; o outro apenas espera e responde.
    pub async fn ensure_peer(
        &self,
        peer_id: PeerId,
        participant_id: ParticipantId,
    ) -> Result<(), TransportError> {
        if peer_id == self.local_peer_id {
            return Ok(());
        }

        // Reserva a criação deste peer. O mutex `links` não é mantido durante
        // o `await` de `PeerLink::new`, mas apenas uma tarefa constrói o link.
        loop {
            let mut creating = self.creating.lock().await;
            if self.link(peer_id).await.is_some() {
                return Ok(());
            }
            if creating.insert(peer_id) {
                break;
            }
            drop(creating);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        let built = PeerLink::new(
            self.local_peer_id,
            peer_id,
            participant_id,
            &self.config,
            self.event_tx.clone(),
        )
        .await;

        let link = match built {
            Ok(link) => Arc::new(link),
            Err(error) => {
                self.creating.lock().await.remove(&peer_id);
                return Err(error);
            }
        };

        // Publica o link antes de liberar a reserva: outra tarefa não pode
        // iniciar uma segunda PeerConnection no intervalo entre `remove` e
        // `insert`.
        {
            let mut creating = self.creating.lock().await;
            self.links.lock().await.insert(peer_id, Arc::clone(&link));
            creating.remove(&peer_id);
        }

        let pending = self
            .pending_candidates
            .lock()
            .await
            .remove(&peer_id)
            .unwrap_or_default();
        for candidate in pending {
            if let Err(error) = link.add_ice_candidate(candidate).await {
                log::warn!("peer {peer_id}: candidato ICE pendente rejeitado: {error}");
            }
        }

        if link.is_offerer() {
            match link.create_offer().await {
                Ok((negotiation_id, sdp)) => {
                    let _ = self.outbound_tx.send(OutboundSignal {
                        to: peer_id,
                        payload: SignalPayload::Offer {
                            negotiation_id,
                            sdp,
                            participant_id,
                        },
                    });
                }
                Err(error) => {
                    log::warn!("peer {peer_id}: falha ao criar oferta: {error}");
                    self.remove_peer(peer_id).await;
                    return Err(error);
                }
            }
        }

        Ok(())
    }

    /// Trata SDP/ICE vindos do servidor Rendezvous. Outros tipos de payload são
    /// responsabilidade da sessão (admissão, roster e host).
    pub async fn handle_signal(
        &self,
        from: PeerId,
        payload: SignalPayload,
    ) -> Result<bool, TransportError> {
        match payload {
            SignalPayload::Offer {
                negotiation_id,
                sdp,
                participant_id,
            } => {
                self.ensure_peer(from, participant_id).await?;
                let link = self.link(from).await.ok_or(TransportError::Closed {
                    contexto: "sem link para o peer".to_owned(),
                })?;
                if let Some(answer_sdp) = link.accept_offer(negotiation_id, sdp).await? {
                    let _ = self.outbound_tx.send(OutboundSignal {
                        to: from,
                        payload: SignalPayload::Answer {
                            negotiation_id,
                            sdp: answer_sdp,
                            participant_id: link.participant_id,
                        },
                    });
                }
                Ok(true)
            }
            SignalPayload::Answer {
                negotiation_id,
                sdp,
                participant_id,
            } => {
                self.ensure_peer(from, participant_id).await?;
                if let Some(link) = self.link(from).await {
                    link.accept_answer(negotiation_id, sdp).await?;
                }
                Ok(true)
            }
            SignalPayload::IceCandidate { candidate } => {
                if let Some(link) = self.link(from).await {
                    if self.mark_candidate_seen(from, &candidate).await
                        && let Err(error) = link.add_ice_candidate(candidate).await
                    {
                        log::warn!("peer {from}: candidato ICE rejeitado: {error}");
                    }
                } else {
                    self.queue_candidate(from, candidate).await;
                }
                Ok(true)
            }
            SignalPayload::IceCandidates { candidates } => {
                let link = self.link(from).await;
                for candidate in candidates {
                    if !self.mark_candidate_seen(from, &candidate).await {
                        continue;
                    }

                    if let Some(link) = &link {
                        // Um candidato inválido não pode impedir os demais.
                        if let Err(error) = link.add_ice_candidate(candidate).await {
                            log::warn!("peer {from}: candidato ICE rejeitado: {error}");
                        }
                    } else {
                        self.pending_candidates
                            .lock()
                            .await
                            .entry(from)
                            .or_default()
                            .push(candidate);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn link(&self, peer_id: PeerId) -> Option<Arc<PeerLink>> {
        self.links.lock().await.get(&peer_id).cloned()
    }

    async fn mark_candidate_seen(&self, peer_id: PeerId, candidate: &RTCIceCandidateInit) -> bool {
        let fingerprint = candidate_fingerprint(candidate);
        let mut seen = self.seen_candidates.lock().await;
        let entry = seen.entry(peer_id).or_default();
        // Limite o número de impressões digitais armazenadas por peer para
        // evitar crescimento ilimitado de memória.
        if entry.len() >= MAX_SEEN_CANDIDATES_PER_PEER {
            // Remove a metade mais antiga (aproximação simples).
            let keys: Vec<String> = entry.iter().cloned().collect();
            for key in keys.iter().take(MAX_SEEN_CANDIDATES_PER_PEER / 2) {
                entry.remove(key);
            }
        }
        entry.insert(fingerprint)
    }

    async fn queue_candidate(&self, peer_id: PeerId, candidate: RTCIceCandidateInit) {
        if self.mark_candidate_seen(peer_id, &candidate).await {
            self.pending_candidates
                .lock()
                .await
                .entry(peer_id)
                .or_default()
                .push(candidate);
        }
    }

    /// Divide um pacote Opus codificado entre todas as tracks ativas.
    pub async fn broadcast_audio(&self, opus: &[u8]) {
        let links: Vec<Arc<PeerLink>> = {
            let links = self.links.lock().await;
            links.values().cloned().collect()
        };

        for link in links {
            if let Err(error) = link.send_audio(opus).await {
                log::debug!("peer {}: falha ao enviar áudio: {error}", link.peer_id);
            }
        }
    }

    pub async fn send_control(
        &self,
        peer_id: PeerId,
        message: &ControlMessage,
    ) -> Result<bool, TransportError> {
        match self.link(peer_id).await {
            Some(link) => link.send_control(message).await,
            None => Ok(false),
        }
    }

    pub async fn broadcast_control(&self, message: &ControlMessage) -> usize {
        let links: Vec<Arc<PeerLink>> = {
            let links = self.links.lock().await;
            links.values().cloned().collect()
        };

        let mut sent = 0;
        for link in links {
            if link.send_control(message).await.unwrap_or(false) {
                sent += 1;
            }
        }
        sent
    }

    pub async fn connected_peers(&self) -> Vec<PeerId> {
        let links = self.links.lock().await;
        links
            .iter()
            .filter_map(|(peer_id, link)| link.is_connected().then_some(*peer_id))
            .collect()
    }

    /// Retorna os peers cuja conexão excedeu o `timeout` sem ser estabelecida.
    pub async fn peers_with_connection_timeout(&self, timeout: Duration) -> Vec<PeerId> {
        let links = self.links.lock().await;
        links
            .iter()
            .filter_map(|(peer_id, link)| link.is_connection_timed_out(timeout).then_some(*peer_id))
            .collect()
    }

    pub async fn remove_peer(&self, peer_id: PeerId) {
        let link = self.links.lock().await.remove(&peer_id);
        self.pending_candidates.lock().await.remove(&peer_id);
        self.seen_candidates.lock().await.remove(&peer_id);
        if let Some(link) = link {
            link.close().await;
        }
    }

    pub async fn shutdown(&self) {
        let links: Vec<Arc<PeerLink>> = {
            let mut links = self.links.lock().await;
            links.drain().map(|(_, link)| link).collect()
        };
        for link in links {
            link.close().await;
        }
        self.pending_candidates.lock().await.clear();
        self.seen_candidates.lock().await.clear();
    }
}

fn is_turn_server(server: &RTCIceServer) -> bool {
    server
        .urls
        .iter()
        .any(|url| url.starts_with("turn:") || url.starts_with("turns:"))
}

/// Mantém os servidores recebidos e acrescenta os antigos que ainda são úteis.
/// Servidores com o mesmo conjunto de URLs são substituídos pelos novos (o que
/// permite rotacionar credenciais de TURN).
fn merge_ice_servers(existing: &[RTCIceServer], incoming: Vec<RTCIceServer>) -> Vec<RTCIceServer> {
    let incoming_has_turn = incoming.iter().any(is_turn_server);
    let mut merged = incoming;
    for server in existing {
        // Um novo TURN é autoritativo: descarta URLs de TURN obsoletas.
        if incoming_has_turn && is_turn_server(server) {
            continue;
        }
        if merged.iter().any(|candidate| candidate.urls == server.urls) {
            continue;
        }
        merged.push(server.clone());
    }
    merged
}

fn candidate_fingerprint(candidate: &RTCIceCandidateInit) -> String {
    format!(
        "{}|{:?}|{:?}|{:?}",
        candidate.candidate,
        candidate.username_fragment,
        candidate.sdp_mline_index,
        candidate.sdp_mid
    )
}

pub type InboundRtp = rtp::Packet;

#[cfg(test)]
mod tests {
    use super::*;

    fn ice_server(url: &str, username: &str) -> RTCIceServer {
        RTCIceServer {
            urls: vec![url.to_owned()],
            username: username.to_owned(),
            credential: "segredo".to_owned(),
        }
    }

    #[test]
    fn merge_substitui_mesma_url_e_mantem_stun() {
        let stun = ice_server("stun:stun.example.com:3478", "");
        let old_turn = ice_server("turn:turn.example.com:3478", "antigo");
        let new_turn = ice_server("turn:turn.example.com:3478", "novo");

        let merged = merge_ice_servers(&[stun.clone(), old_turn], vec![new_turn.clone()]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|server| server.urls == stun.urls));
        assert!(merged.iter().any(|server| server.username == "novo"));
    }

    #[test]
    fn fingerprint_distingue_geracoes_de_ice() {
        let mut candidate = RTCIceCandidateInit {
            candidate: "candidate:1 1 udp 1 127.0.0.1 1000 typ host".to_owned(),
            ..Default::default()
        };
        let first = candidate_fingerprint(&candidate);
        candidate.username_fragment = Some("novo".to_owned());
        assert_ne!(first, candidate_fingerprint(&candidate));
    }
}
