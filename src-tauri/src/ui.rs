use hydrargyum::modules::call_session::SessionError;

/// Mensagens de erro mostradas na interface. Nunca ecoam convite, segredo ou
/// endereço de rede.
pub fn session_error(error: SessionError) -> String {
    match error {
        SessionError::CallNotActive => "chamada não está mais ativa".to_owned(),
        SessionError::InvalidInvite(_) => "convite inválido".to_owned(),
        SessionError::JoinRejected(reason) => reason.to_string(),
        SessionError::Signaling(hydrargyum::modules::signaling::SignalingError::InvalidUrl(_)) => {
            "URL do Rendezvous inválida".to_owned()
        }
        SessionError::Signaling(_) => {
            "não foi possível conectar ao Rendezvous: confira se o servidor do host está acessível"
                .to_owned()
        }
        SessionError::Transport(_) => "falha na conexão com os participantes".to_owned(),
        SessionError::Audio(_) => "microfone indisponível".to_owned(),
        SessionError::Rendezvous(message) => {
            const FIXED: &[&str] = &[
                "já existe uma chamada ativa",
                "estado da chamada indisponível",
                "convite disponível apenas com URL pública configurada",
            ];
            if FIXED.contains(&message.as_str()) {
                message
            } else {
                "falha no servidor de sinalização do host".to_owned()
            }
        }
        SessionError::SignalingClosed(_) => "conexão de sinalização encerrada".to_owned(),
        SessionError::JoinTimeout => "tempo limite para entrar na chamada".to_owned(),
        SessionError::InvalidRoster(_) => "estado da sala inválido".to_owned(),
        SessionError::RemovedFromRoom => "você foi removido da sala".to_owned(),
    }
}
