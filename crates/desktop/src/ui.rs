use hydrargyum::modules::call_session::SessionError;
use hydrargyum::modules::signaling::SignalingError;
use hydrargyum::modules::webrtc_transport::TransportError;

const GENERIC_SIGNALING: &str =
    "não foi possível conectar ao Rendezvous: confira se o servidor do host está acessível";
const GENERIC_RENDEZVOUS: &str = "falha no servidor de sinalização do host";

const FIXED: &[&str] = &[
    "já existe uma chamada ativa",
    "estado da chamada indisponível",
    "convite disponível apenas com URL pública configurada",
    "URL do host inválida",
];

/// Traduz erros diagnósticos conhecidos em mensagens seguras e específicas.
///
/// Nunca devolve o texto original: ele pode conter convites, URLs com segredo
/// ou endereços de rede. Apenas a *categoria* do problema é preservada.
pub fn diagnostic_detail(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();

    if lower.contains("address already in use")
        || lower.contains("endereço já em uso")
        || (lower.contains("porta") && lower.contains("em uso"))
    {
        return Some("a porta do Rendezvous do host já está em uso por outro programa");
    }

    if lower.contains("upnp") && (lower.contains("tempo limite") || lower.contains("timeout")) {
        return Some("tempo limite ao configurar o roteador UPnP");
    }
    if lower.contains("upnp") {
        return Some("falha no roteador UPnP: verifique se o IGD está ativado");
    }

    if (lower.contains("host") || lower.contains("advertise") || lower.contains("url"))
        && (lower.contains("inválid") || lower.contains("invalid"))
    {
        return Some("host do Rendezvous inválido: informe IP ou domínio público com wss://");
    }

    if lower.contains("falha na configuração tls") {
        return Some("falha na configuração TLS do Rendezvous");
    }

    None
}

/// Mensagens de erro mostradas na interface. Nunca ecoam convite, segredo ou
/// endereço de rede, mas preservam diagnósticos úteis (porta em uso, host
/// inválido, timeout de UPnP/TURN) em vez de uma mensagem genérica única.
pub fn session_error(error: SessionError) -> String {
    match error {
        SessionError::CallNotActive => "chamada não está mais ativa".to_owned(),
        SessionError::InvalidInvite(_) => "convite inválido".to_owned(),
        SessionError::JoinRejected(reason) => reason.to_string(),
        SessionError::Signaling(SignalingError::InvalidUrl(_)) => {
            "URL do Rendezvous inválida (use wss:// com host e porta válidos)".to_owned()
        }
        SessionError::Signaling(SignalingError::Timeout) => {
            "tempo limite ao conectar ao Rendezvous".to_owned()
        }
        SessionError::Signaling(SignalingError::RoomFull) => "sala cheia no Rendezvous".to_owned(),
        SessionError::Signaling(SignalingError::Closed) => {
            "conexão de sinalização encerrada".to_owned()
        }
        SessionError::Signaling(SignalingError::Transport(detail)) => diagnostic_detail(&detail)
            .unwrap_or(GENERIC_SIGNALING)
            .to_owned(),
        SessionError::Signaling(_) => GENERIC_SIGNALING.to_owned(),
        SessionError::Transport(TransportError::TurnCredentials { .. }) => {
            "credenciais TURN rejeitadas pelo servidor".to_owned()
        }
        SessionError::Transport(TransportError::IceTimeout { .. }) => {
            "tempo limite de conexão ICE com um participante".to_owned()
        }
        SessionError::Transport(TransportError::IceNoPath { .. }) => {
            "nenhum caminho direto com um participante; verifique o TURN".to_owned()
        }
        SessionError::Transport(_) => "falha na conexão com os participantes".to_owned(),
        SessionError::Audio(_) => "microfone indisponível".to_owned(),
        SessionError::Rendezvous(message) => {
            if FIXED.contains(&message.as_str()) {
                message
            } else {
                diagnostic_detail(&message)
                    .unwrap_or(GENERIC_RENDEZVOUS)
                    .to_owned()
            }
        }
        SessionError::SignalingClosed(_) => "conexão de sinalização encerrada".to_owned(),
        SessionError::JoinTimeout => "tempo limite para entrar na chamada".to_owned(),
        SessionError::InvalidRoster(_) => "estado da sala inválido".to_owned(),
        SessionError::RemovedFromRoom => "você foi removido da sala".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detalhes_especificos_nao_viram_mensagem_generica() {
        assert_eq!(
            diagnostic_detail("Address already in use (os error 98)"),
            Some("a porta do Rendezvous do host já está em uso por outro programa")
        );
        assert_eq!(
            diagnostic_detail("tempo limite ao procurar o roteador UPnP"),
            Some("tempo limite ao configurar o roteador UPnP")
        );
        assert_eq!(
            diagnostic_detail("URL do host inválida"),
            Some("host do Rendezvous inválido: informe IP ou domínio público com wss://")
        );
        assert_eq!(diagnostic_detail("erro sem detalhe seguro"), None);
    }

    #[test]
    fn erro_de_rendezvous_preserva_detalhe_seguro() {
        let message = session_error(SessionError::Rendezvous(
            "bind falhou: Address already in use (os error 98)".to_owned(),
        ));
        assert!(message.contains("porta"));
        assert!(!message.contains("os error 98"));
    }
}
