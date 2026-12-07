use std::net::SocketAddr;

/// Endereço TCP onde o servidor Rendezvous do host escuta localmente.
pub const DEFAULT_HOST_BIND: &str = "0.0.0.0:9000";

/// Placeholder histórico mantido apenas para compatibilidade. Não é uma URL
/// utilizável: `advertise_url_or_default()` devolve string vazia para ele.
pub const DEFAULT_ADVERTISE_URL: &str = "wss://SEU_IP_PUBLICO:9000";

const INVALID_ADVERTISE_URL: &str = "URL anunciada inválida (use wss://)";

/// Mensagem acionável para o placeholder/não configuração.
pub const ADVERTISE_URL_NOT_CONFIGURED: &str = "URL anunciada não configurada: abra Configurações e informe o IP/domínio público do host (wss://...) ou ative o UPnP automático";

/// Como o host disponibiliza a sinalização para a chamada.
/// O próprio host sobe o servidor Rendezvous e anuncia `advertise_url` no convite.
#[derive(Clone, Debug)]
pub enum SignalingMode {
    Hosted { bind: String, advertise_url: String },
}

/// Valida que a URL é `wss://` e aponta para um host público (não loopback).
pub fn validate_public_url(url: &str) -> Result<(), String> {
    hydrargyum::modules::protocol::validate_rendezvous_url(url, false)
        .map_err(|_| "URL do Rendezvous inválida (use wss://)".to_owned())
}

/// Verifica se o valor é o placeholder embutido (ou está vazio).
///
/// O texto `SEU_IP_PUBLICO` nunca deve chegar a um convite nem a uma conexão:
/// é tratado como "não configurado", com erro acionável.
pub fn is_placeholder_advertise_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(DEFAULT_ADVERTISE_URL)
        || trimmed.to_ascii_lowercase().contains("seu_ip_publico")
}

/// Valida a URL anunciada pelo host: sempre `wss://`, sempre pública.
pub fn validate_advertise_url(url: &str) -> Result<(), String> {
    if is_placeholder_advertise_url(url) {
        return Err(ADVERTISE_URL_NOT_CONFIGURED.to_owned());
    }
    if !url.to_ascii_lowercase().starts_with("wss://") {
        return Err(INVALID_ADVERTISE_URL.to_owned());
    }
    validate_public_url(url).map_err(|_| INVALID_ADVERTISE_URL.to_owned())
}

/// Retorna o modo de sinalização a partir das configurações do usuário.
/// O host inicia seu próprio servidor Rendezvous.
/// Não há variáveis de ambiente, não há modo LAN, não há fallback de debug.
pub async fn signaling_mode(
    settings: &crate::settings::AppSettings,
) -> Result<SignalingMode, String> {
    let advertise_url = settings.advertise_url_or_default();
    if is_placeholder_advertise_url(&advertise_url) {
        return Err(ADVERTISE_URL_NOT_CONFIGURED.to_owned());
    }
    validate_advertise_url(&advertise_url)?;
    let bind = DEFAULT_HOST_BIND.to_owned();
    bind.parse::<SocketAddr>()
        .map_err(|_| "endereço de bind inválido".to_owned())?;
    Ok(SignalingMode::Hosted {
        bind,
        advertise_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::settings::AppSettings;

    #[test]
    fn url_publica_aceita_wss() {
        assert!(validate_public_url("wss://rendezvous.example.com").is_ok());
    }

    #[test]
    fn url_publica_rejeita_ws_remoto() {
        assert!(validate_public_url("ws://rendezvous.example.com").is_err());
    }

    #[test]
    fn host_anunciado_exige_wss() {
        assert!(validate_advertise_url("wss://192.168.1.10:9000").is_ok());
        assert!(validate_advertise_url("ws://192.168.1.10:9000").is_err());
        assert!(validate_advertise_url("ws://127.0.0.1:9000").is_err());
    }

    #[test]
    fn bind_padrao_e_valido() {
        let _: SocketAddr = DEFAULT_HOST_BIND.parse().expect("endereço válido");
    }

    #[test]
    fn advertise_url_default_quando_nao_configurado() {
        let settings = AppSettings::default();
        assert_eq!(settings.advertise_url_or_default(), "");
        assert!(validate_advertise_url(&settings.advertise_url_or_default()).is_err());
    }

    #[test]
    fn placeholder_advertise_url_nao_e_valido() {
        assert!(is_placeholder_advertise_url(DEFAULT_ADVERTISE_URL));
        assert!(is_placeholder_advertise_url(" wss://SEU_IP_PUBLICO:9000 "));
        let error = validate_advertise_url(DEFAULT_ADVERTISE_URL).unwrap_err();
        assert_eq!(error, ADVERTISE_URL_NOT_CONFIGURED);

        let mut settings = AppSettings::default();
        settings.advertise_url = Some(DEFAULT_ADVERTISE_URL.to_owned());
        assert_eq!(settings.advertise_url_or_default(), "");
    }

    #[test]
    fn advertise_url_personalizada() {
        let mut settings = AppSettings::default();
        settings.advertise_url = Some("wss://meudominio.com:9000".to_owned());
        assert_eq!(
            settings.advertise_url_or_default(),
            "wss://meudominio.com:9000"
        );
    }

    #[test]
    fn tema_padrao_sem_override() {
        let settings = AppSettings::default();
        assert_eq!(settings.theme.as_deref(), None);
    }

    #[test]
    fn tema_personalizado() {
        let mut settings = AppSettings::default();
        settings.theme = Some("light".to_owned());
        assert_eq!(settings.theme.as_deref(), Some("light"));
    }

    #[test]
    fn auto_detect_ip_padrao_e_falso() {
        let settings = AppSettings::default();
        assert!(!settings.auto_detect_ip.unwrap_or(false));
    }
}
