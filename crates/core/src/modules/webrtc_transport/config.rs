use std::time::Duration;

use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::RTCIceTransportPolicy;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_OPUS, MediaEngine};
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use webrtc::peer_connection::RTCIceServer;

use crate::modules::audio_types::OPUS_PAYLOAD_TYPE;

use super::TransportError;

/// Limite rígido de participantes ativos por sala, incluindo o host.
pub const MAX_PARTICIPANTS: usize = 8;

/// Canal de áudio: 48 kHz, mono, Opus payload type 111.
pub const OPUS_CLOCK_RATE: u32 = 48_000;
pub const OPUS_CHANNELS: u16 = 1;

/// Configuração da malha e do handshake.
#[derive(Clone)]
pub struct TransportConfig {
    pub ice_servers: Vec<RTCIceServer>,
    pub udp_bind: String,
    pub heartbeat_interval: Duration,
    pub peer_timeout: Duration,
    pub max_participants: usize,
    /// Política de transporte ICE. `Some(Relay)` força apenas candidatos de
    /// relay (modo privacidade/teste). `None` (default) usa todos os tipos.
    pub ice_transport_policy: Option<RTCIceTransportPolicy>,
}

impl std::fmt::Debug for TransportConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Credenciais de TURN nunca devem aparecer em logs.
        let ice_urls: Vec<&[String]> = self
            .ice_servers
            .iter()
            .map(|server| server.urls.as_slice())
            .collect();
        f.debug_struct("TransportConfig")
            .field("ice_servers", &ice_urls)
            .field("udp_bind", &self.udp_bind)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("peer_timeout", &self.peer_timeout)
            .field("max_participants", &self.max_participants)
            .finish()
    }
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            ice_servers: vec![RTCIceServer {
                urls: vec!["stun:stun.cloudflare.com:3478".to_owned()],
                ..Default::default()
            }],
            udp_bind: "0.0.0.0:0".to_owned(),
            heartbeat_interval: Duration::from_secs(2),
            // A especificação exige timeout estritamente maior que 3000 ms.
            peer_timeout: Duration::from_millis(3_500),
            max_participants: MAX_PARTICIPANTS,
            ice_transport_policy: None,
        }
    }
}

impl TransportConfig {
    /// Configuração sem STUN/TURN, adequada para testes em loopback.
    pub fn loopback() -> Self {
        Self {
            ice_servers: Vec::new(),
            // Evita vazar candidatos host de todas as interfaces em testes.
            udp_bind: "127.0.0.1:0".to_owned(),
            ..Self::default()
        }
    }

    /// Verdadeiro se algum servidor TURN da configuração possui credenciais.
    pub fn has_authenticated_turn(&self) -> bool {
        self.ice_servers.iter().any(|server| {
            !server.username.is_empty()
                && !server.credential.is_empty()
                && server
                    .urls
                    .iter()
                    .any(|url| url.starts_with("turn:") || url.starts_with("turns:"))
        })
    }

    /// Valida combinações de configuração que não podem funcionar.
    ///
    /// Em particular, `RTCIceTransportPolicy::Relay` sem um TURN autenticado
    /// não gera nenhum candidato utilizável e a conexão travaria até o timeout.
    pub fn validate_ice_config(&self) -> Result<(), TransportError> {
        if self.ice_transport_policy == Some(RTCIceTransportPolicy::Relay)
            && !self.has_authenticated_turn()
        {
            return Err(TransportError::InvalidState {
                operacao: "configuração ICE".to_owned(),
                detalhe: "política Relay exige ao menos um servidor TURN com usuário e credencial"
                    .to_owned(),
            });
        }
        Ok(())
    }

    /// Constrói a configuração WebRTC com as URLs e a política atuais.
    ///
    /// Usada tanto na criação quanto em `set_configuration` (atualização de
    /// credenciais ICE recebidas do Rendezvous).
    pub fn rtc_configuration(&self) -> rtc::peer_connection::configuration::RTCConfiguration {
        let mut builder = RTCConfigurationBuilder::new().with_ice_servers(self.ice_servers.clone());
        if let Some(policy) = self.ice_transport_policy {
            builder = builder.with_ice_transport_policy(policy);
        }
        builder.build()
    }

    /// Força o uso apenas de candidatos de relay (TURN).
    ///
    /// Útil apenas para testes que precisam validar o caminho TURN mesmo
    /// quando a conexão direta seria possível. Não afeta o desempenho de áudio
    /// em produção, pois o ICE padrão já prefere direto e usa relay só se
    /// necessário.
    pub fn force_relay(mut self) -> Self {
        self.ice_transport_policy = Some(RTCIceTransportPolicy::Relay);
        self
    }

    /// Adiciona um servidor TURN com credenciais de longo prazo.
    ///
    /// `url` deve usar `turn:` ou `turns:`. Usuário e credencial são
    /// obrigatórios. A URL é validada antes de entrar na configuração.
    pub fn with_turn(
        mut self,
        url: impl Into<String>,
        username: impl Into<String>,
        credential: impl Into<String>,
    ) -> Result<Self, TransportError> {
        let server = RTCIceServer {
            urls: vec![url.into()],
            username: username.into(),
            credential: credential.into(),
        };
        server
            .urls()
            .map_err(|error| TransportError::InvalidState {
                operacao: "validação de servidor TURN".to_owned(),
                detalhe: format!("servidor TURN inválido: {error}"),
            })?;
        self.ice_servers.push(server);
        Ok(self)
    }

    pub fn opus_parameters() -> RTCRtpCodecParameters {
        RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: OPUS_CLOCK_RATE,
                channels: OPUS_CHANNELS,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                rtcp_feedback: Vec::new(),
            },
            payload_type: OPUS_PAYLOAD_TYPE,
        }
    }

    /// MediaEngine restrita a Opus mono no payload type usado pelo NetEq.
    pub fn media_engine() -> Result<MediaEngine, webrtc::error::Error> {
        let mut media_engine = MediaEngine::default();
        media_engine.register_codec(Self::opus_parameters(), RtpCodecKind::Audio)?;
        Ok(media_engine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_valido_e_adicionado() {
        let config = TransportConfig::default()
            .with_turn(
                "turn:turn.example.com:3478?transport=udp",
                "alice",
                "segredo",
            )
            .expect("TURN válido");

        assert_eq!(config.ice_servers.len(), 2);
        assert_eq!(config.ice_servers[1].username, "alice");
        assert_eq!(config.ice_servers[1].credential, "segredo");
        assert_eq!(
            config.ice_servers[1].urls,
            vec!["turn:turn.example.com:3478?transport=udp"]
        );
    }

    #[test]
    fn turn_sem_credenciais_falha() {
        let result = TransportConfig::default().with_turn(
            "turn:turn.example.com:3478?transport=udp",
            "",
            "",
        );
        assert!(result.is_err());
    }

    #[test]
    fn turn_com_tls_e_aceito() {
        let config = TransportConfig::default()
            .with_turn(
                "turns:turn.example.com:5349?transport=tcp",
                "alice",
                "segredo",
            )
            .expect("turns válido");
        assert_eq!(config.ice_servers.len(), 2);
    }

    #[test]
    fn loopback_usa_apenas_loopback_e_sem_servidores() {
        let config = TransportConfig::loopback();
        assert_eq!(config.udp_bind, "127.0.0.1:0");
        assert!(config.ice_servers.is_empty());
    }

    #[test]
    fn relay_sem_turn_e_rejeitado() {
        let config = TransportConfig::loopback().force_relay();
        assert!(config.validate_ice_config().is_err());
        assert!(!config.has_authenticated_turn());
    }

    #[test]
    fn relay_com_turn_e_aceito() {
        let config = TransportConfig::loopback()
            .with_turn("turn:turn.example.com:3478", "alice", "segredo")
            .expect("TURN válido")
            .force_relay();
        assert!(config.has_authenticated_turn());
        assert!(config.validate_ice_config().is_ok());
    }

    #[test]
    fn debug_nao_expoe_credenciais() {
        let config = TransportConfig::default()
            .with_turn("turn:turn.example.com:3478", "alice", "segredo")
            .expect("TURN válido");
        let debug = format!("{config:?}");
        assert!(!debug.contains("alice"));
        assert!(!debug.contains("segredo"));
        assert!(debug.contains("turn:turn.example.com:3478"));
    }
}
