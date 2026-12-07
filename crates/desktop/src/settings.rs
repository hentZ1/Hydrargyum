use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Caminho do arquivo de configuração do usuário (multiplataforma).
fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("hydrargyum").join("settings.json"))
}

/// Configurações persistidas do usuário.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppSettings {
    /// URL anunciada no convite (IP público ou domínio). Vazio = não configurado.
    pub advertise_url: Option<String>,
    /// Tema da interface: "dark" ou "light".
    pub theme: Option<String>,
    /// Se o IP público deve ser detectado automaticamente ao iniciar.
    pub auto_detect_ip: Option<bool>,
    /// Se o port forwarding automático (UPnP) deve ser tentado ao criar chamada.
    pub auto_upnp: Option<bool>,
    /// URL do servidor TURN (ex.: turn:turn.example.com:3478 ou turns:...).
    pub turn_url: Option<String>,
    /// Usuário do servidor TURN.
    pub turn_username: Option<String>,
    /// Senha do servidor TURN.
    pub turn_password: Option<String>,
}

impl AppSettings {
    /// Carrega do disco, retornando padrão se não existir.
    ///
    /// Um JSON corrompido é sinalizado no log e o arquivo **não** é sobrescrito
    /// aqui: assim o conteúdo original continua disponível para recuperação.
    pub fn load() -> Self {
        let Some(path) = config_path() else {
            return Self::default();
        };

        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                log::warn!(
                    "não foi possível ler {}: {error}; usando configurações padrão",
                    path.display()
                );
                return Self::default();
            }
        };

        match serde_json::from_str(&text) {
            Ok(settings) => settings,
            Err(error) => {
                log::warn!(
                    "configuração corrompida em {} ({error}); arquivo preservado, usando padrões até o próximo salvamento",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Salva no disco.
    pub fn save(&self) -> Result<(), String> {
        let path =
            config_path().ok_or_else(|| "não foi possível obter diretório de config".to_owned())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, text).map_err(|e| e.to_string())
    }

    /// Retorna a URL anunciada. Placeholders (`wss://SEU_IP_PUBLICO:9000`) e
    /// campos vazios são tratados como "não configurado": devolvem `""` para
    /// que a validação falhe cedo com uma mensagem acionável.
    pub fn advertise_url_or_default(&self) -> String {
        self.advertise_url
            .as_deref()
            .filter(|value| !super::config::is_placeholder_advertise_url(value))
            .unwrap_or("")
            .trim()
            .to_owned()
    }

    /// Retorna se o port forwarding automático (UPnP) está ativado.
    pub fn auto_upnp_or_default(&self) -> bool {
        self.auto_upnp.unwrap_or(false)
    }
}

/// Detecta o IP público consultando um serviço externo (multiplataforma).
pub async fn detect_public_ip() -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;
    let resp: serde_json::Value = client
        .get("https://api.ipify.org?format=json")
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    resp.get("ip")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned())
        .ok_or_else(|| "resposta do serviço de IP não contém o campo ip".to_owned())
}
