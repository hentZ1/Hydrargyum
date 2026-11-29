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
}

impl AppSettings {
    /// Carrega do disco, retornando padrão se não existir.
    pub fn load() -> Self {
        match config_path() {
            Some(path) => {
                if let Ok(text) = fs::read_to_string(&path) {
                    serde_json::from_str(&text).unwrap_or_default()
                } else {
                    Self::default()
                }
            }
            None => Self::default(),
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

    /// Retorna a URL anunciada, ou o padrão embutido se não configurada.
    pub fn advertise_url_or_default(&self) -> String {
        self.advertise_url
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or(super::config::DEFAULT_ADVERTISE_URL)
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
