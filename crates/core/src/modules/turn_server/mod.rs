//! Gerenciamento do servidor TURN (coturn) temporário.
//!
//! Quando o host cria uma chamada, ele sobe um coturn temporário para
//! fornecer credenciais de relay aos convidados que estão atrás de NATs
//! restritivos. O coturn fica ativo durante toda a chamada e é encerrado
//! quando a sessão termina.
//!
//! O fluxo é:
//! 1. Host cria chamada → sobe Rendezvous + coturn temporário
//! 2. Coturn gera credenciais temporárias (HMAC-SHA1, válidas por 1h)
//! 3. Rendezvous passa as credenciais via IceConfig para o convidado
//! 4. Convidado usa TURN como fallback quando conexão direta P2P falha
//! 5. Chamada acaba → coturn é desligado

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;
use tokio::process::{Child, Command};

type HmacSha1 = Hmac<Sha1>;

/// Configuração do servidor TURN temporário.
#[derive(Clone, Debug)]
pub struct TurnServerConfig {
    /// URL do TURN (ex: turn:1.2.3.4:3478?transport=udp)
    pub turn_url: String,
    /// Segredo compartilhado para gerar credenciais HMAC-SHA1
    pub turn_secret: Vec<u8>,
    /// Endereço onde o coturn escuta
    pub listen_addr: String,
}

/// Gerencia o ciclo de vida de um processo coturn temporário.
///
/// Quando este struct é dropado, o processo coturn é encerrado.
pub struct TurnServer {
    /// Processo filho do coturn.
    child: Option<Child>,
    /// Diretório temporário com arquivos de configuração (se aplicável).
    _temp_dir: Option<PathBuf>,
    /// Configuração efetiva do TURN.
    config: TurnServerConfig,
}

impl TurnServer {
    /// Sobe um coturn temporário para fornecer credenciais TURN durante a chamada.
    ///
    /// Procura o binário `coturn` ou `turnserver` no PATH. Se não encontrar,
    /// retorna um erro informativo.
    pub async fn spawn() -> Result<Self> {
        // Gera um segredo aleatório para HMAC-SHA1 (compatível com coturn).
        let mut secret_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut secret_bytes);

        // Porta de escuta do coturn (3478 é o padrão TURN).
        let listen_port: u16 = 3478;
        let turn_url = format!("turn:0.0.0.0:{listen_port}?transport=udp");

        // Tenta encontrar o binário do coturn.
        let binary = Self::find_coturn_binary()?;

        // Cria um diretório temporário para arquivos de configuração/pid.
        let temp_dir = env::temp_dir().join(format!("hydrargyum-coturn-{}", std::process::id()));
        fs::create_dir_all(&temp_dir)
            .context("não foi possível criar diretório temporário para o coturn")?;

        let pid_file = temp_dir.join("coturn.pid");
        let config_file = temp_dir.join("coturn.conf");

        // Escreve arquivo de configuração do coturn.
        let config_content = format!(
            r#"no-stun
listening-port={listen_port}
min-port=49152
max-port=65535
pidfile="{}"
realm=hydrargyum
verbose
"#,
            pid_file.display()
        );
        fs::write(&config_file, config_content)
            .context("não foi escrever arquivo de configuração do coturn")?;

        // Monta argumentos para o coturn.
        let args = vec![
            "-c".to_owned(),
            config_file.to_string_lossy().into_owned(),
        ];

        log::info!("Iniciando coturn temporário na porta {listen_port}");

        let mut child = Command::new(&binary)
            .args(&args)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("não foi possível iniciar o coturn ({binary})"))?;

        // Pequena pausa para o coturn inicializar.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // Verifica se o processo ainda está vivo.
        if child.try_wait().context("erro ao verificar status do coturn")?.is_some() {
            anyhow::bail!("o coturn encerrou imediatamente após a inicialização");
        }

        Ok(Self {
            child: Some(child),
            _temp_dir: Some(temp_dir),
            config: TurnServerConfig {
                turn_url,
                turn_secret: secret_bytes.to_vec(),
                listen_addr: format!("0.0.0.0:{listen_port}"),
            },
        })
    }

    /// Encontra o binário do coturn.
    ///
    /// A ordem de busca é:
    /// 1. Binário vendored nos recursos da aplicação (relativo ao executável)
    /// 2. Binário vendored no diretório de trabalho atual (desenvolvimento)
    /// 3. Binário no PATH do sistema
    fn find_coturn_binary() -> Result<String> {
        // 1. Tentar binário vendored nos recursos da aplicação
        if let Some(vendored) = Self::find_vendored_binary()? {
            log::info!("Usando coturn vendored: {}", vendored);
            return Ok(vendored);
        }

        // 2. Fallback para PATH do sistema
        for name in ["coturn", "turnserver"] {
            if let Ok(path) = Self::which(name) {
                log::info!("Usando coturn do PATH: {}", path);
                return Ok(path);
            }
        }

        // Coletar caminhos buscados para mensagem de erro
        let mut searched_paths: Vec<String> = Vec::new();
        let platform = Self::platform_name();
        let arch = Self::arch_name();
        let exe_name = if cfg!(target_os = "windows") {
            "coturn.exe"
        } else {
            "coturn"
        };

        if let Ok(exe_path) = env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                searched_paths.push(format!("{}/resources/coturn/{}-{}/{}", exe_dir.display(), platform, arch, exe_name));
                let mut current = exe_dir;
                for _ in 0..5 {
                    if let Some(parent) = current.parent() {
                        searched_paths.push(format!("{}/crates/desktop/resources/coturn/{}-{}/{}", parent.display(), platform, arch, exe_name));
                        searched_paths.push(format!("{}/resources/coturn/{}-{}/{}", parent.display(), platform, arch, exe_name));
                        current = parent;
                    } else {
                        break;
                    }
                }
            }
        }
        if let Ok(cwd) = env::current_dir() {
            searched_paths.push(format!("{}/crates/desktop/resources/coturn/{}-{}/{}", cwd.display(), platform, arch, exe_name));
            searched_paths.push(format!("{}/resources/coturn/{}-{}/{}", cwd.display(), platform, arch, exe_name));
        }

        anyhow::bail!(
            "coturn não encontrado. Verifique se os binários vendored estão em resources/coturn/ \
             ou instale o coturn no sistema (ex: sudo apt install coturn). \
             Caminhos buscados: {:?}",
            searched_paths
        )
    }

    /// Procura o binário vendored do coturn nos recursos da aplicação.
    ///
    /// O binário vendored é esperado na estrutura:
    /// resources/coturn/<plataforma>-<arquitetura>/coturn[.exe]
    ///
    /// No Tauri, os recursos ficam relativos ao executável da aplicação.
    ///
    /// A ordem de busca é:
    /// 1. Relativo ao executável atual (exe_dir/resources/coturn/...)
    /// 2. Subindo diretórios a partir do executável para encontrar a raiz do projeto
    /// 3. Relativo ao diretório de trabalho atual (cwd)
    fn find_vendored_binary() -> Result<Option<String>> {
        let platform = Self::platform_name();
        let arch = Self::arch_name();
        let exe_name = if cfg!(target_os = "windows") {
            "coturn.exe"
        } else {
            "coturn"
        };

        // Candidatos de diretório base para procurar recursos
        let mut base_dirs: Vec<PathBuf> = Vec::new();

        // 1. Relativo ao executável atual
        if let Ok(exe_path) = env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                // No macOS, o executável está dentro do .app bundle
                #[cfg(target_os = "macos")]
                {
                    if let Some(contents_dir) = exe_dir.parent() {
                        if let Some(app_dir) = contents_dir.parent() {
                            if app_dir.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
                                if let Some(resources) = app_dir.parent() {
                                    base_dirs.push(resources.join("Resources"));
                                }
                            }
                        }
                    }
                }

                // Diretório resources ao lado do executável
                base_dirs.push(exe_dir.join("resources"));

                // Subindo diretórios a partir do executável para encontrar
                // a raiz do projeto (útil em desenvolvimento)
                let mut current = exe_dir;
                for _ in 0..5 {
                    if let Some(parent) = current.parent() {
                        base_dirs.push(parent.join("crates/desktop/resources/coturn"));
                        base_dirs.push(parent.join("resources/coturn"));
                        current = parent;
                    } else {
                        break;
                    }
                }
            }
        }

        // 2. Diretório de trabalho atual (para desenvolvimento)
        if let Ok(cwd) = env::current_dir() {
            base_dirs.push(cwd.join("crates/desktop/resources/coturn"));
            base_dirs.push(cwd.join("resources/coturn"));
        }

        // Log de debug: mostrar todos os caminhos que serão testados
        for base in &base_dirs {
            let candidate = base
                .join("coturn")
                .join(format!("{platform}-{arch}"))
                .join(&exe_name);
            log::debug!("Procurando coturn vendored em: {}", candidate.display());
        }

        // Procurar em cada diretório base
        for base in &base_dirs {
            let candidate = base
                .join("coturn")
                .join(format!("{platform}-{arch}"))
                .join(&exe_name);
            // Usar metadata() em vez de is_file() para ser mais robusto
            // com diferentes tipos de arquivo (binário, script, symlink)
            match std::fs::metadata(&candidate) {
                Ok(metadata) if metadata.is_file() => {
                    log::info!("Coturn vendored encontrado em: {}", candidate.display());
                    return Ok(Some(candidate.to_string_lossy().into_owned()));
                }
                Ok(_) => {
                    log::debug!("Caminho existe mas não é um arquivo regular: {}", candidate.display());
                }
                Err(_) => {
                    log::debug!("Caminho não encontrado: {}", candidate.display());
                }
            }
        }

        log::warn!(
            "Coturn vendored não encontrado para plataforma {}-{}. \
             Caminhos buscados acima. Fallback para PATH do sistema.",
            platform, arch
        );
        Ok(None)
    }

    /// Retorna o nome da plataforma para o diretório vendored.
    fn platform_name() -> &'static str {
        match std::env::consts::OS {
            "linux" => "linux",
            "windows" => "win",
            "macos" => "mac",
            _ => "unknown",
        }
    }

    /// Retorna o nome da arquitetura para o diretório vendored.
    fn arch_name() -> &'static str {
        match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => std::env::consts::ARCH,
        }
    }

    /// Implementação simples de `which` para encontrar executáveis no PATH.
    fn which(name: &str) -> Result<String> {
        if let Ok(path) = env::var("PATH") {
            for dir in path.split(':') {
                let full = Path::new(dir).join(name);
                if full.is_file() {
                    return Ok(full.to_string_lossy().into_owned());
                }
            }
        }
        anyhow::bail!("binário '{name}' não encontrado no PATH")
    }

    /// Retorna a configuração do TURN (URL e segredo).
    pub fn config(&self) -> &TurnServerConfig {
        &self.config
    }
}

impl Drop for TurnServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Encerra o processo coturn.
            let _ = child.start_kill();
            let _ = child.try_wait();
            log::info!("Coturn temporário encerrado");
        }
    }
}

/// Gera credenciais TURN temporárias usando HMAC-SHA1 (compatível com coturn).
///
/// O username é `{timestamp}:hydrargyum` e a credential é o HMAC-SHA1 do
/// username usando o segredo compartilhado, codificado em base64.
pub fn generate_turn_credentials(
    turn_secret: &[u8],
    ttl_seconds: u64,
) -> (String, String) {
    let exp_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + ttl_seconds;
    let username = format!("{exp_secs}:hydrargyum");

    let mut mac = HmacSha1::new_from_slice(turn_secret)
        .expect("HMAC-SHA1 aceita qualquer tamanho de chave");
    mac.update(username.as_bytes());
    let result = mac.finalize();
    let code_bytes = result.into_bytes();
    let credential = base64::engine::general_purpose::STANDARD.encode(code_bytes);

    (username, credential)
}

/// Gera a lista de servidores ICE (STUN + TURN com credenciais temporárias).
pub fn generate_ice_servers(
    turn_url: &str,
    turn_secret: &[u8],
    ttl_seconds: u64,
) -> Vec<IceServerInit> {
    let mut servers = Vec::new();

    // STUN público sempre incluído.
    servers.push(IceServerInit {
        urls: vec!["stun:stun.cloudflare.com:3478".to_owned()],
        username: None,
        credential: None,
    });

    // TURN com credenciais temporárias HMAC-SHA1.
    let (username, credential) = generate_turn_credentials(turn_secret, ttl_seconds);
    servers.push(IceServerInit {
        urls: vec![turn_url.to_owned()],
        username: Some(username),
        credential: Some(credential),
    });

    servers
}

/// Representação de um servidor ICE para envio via signaling.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct IceServerInit {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_turn_credentials_produces_valid_format() {
        let secret = b"teste-de-segredo-32-bytes-abcdefgh";
        let (username, credential) = generate_turn_credentials(secret, 3600);

        // Username deve conter timestamp e sufixo.
        assert!(username.contains(":hydrargyum"));
        // Credential não vazia.
        assert!(!credential.is_empty());
        // Base64 válido.
        assert!(base64::engine::general_purpose::STANDARD.decode(&credential).is_ok());
    }

    #[test]
    fn generate_ice_servers_includes_stun_and_turn() {
        let secret = b"teste-de-segredo-32-bytes-abcdefgh";
        let servers = generate_ice_servers("turn:1.2.3.4:3478?transport=udp", secret, 3600);

        assert_eq!(servers.len(), 2);
        assert!(servers[0].urls.iter().any(|u| u.starts_with("stun:")));
        assert!(servers[0].username.is_none());
        assert!(servers[0].credential.is_none());

        assert!(servers[1].urls.iter().any(|u| u.starts_with("turn:")));
        assert!(servers[1].username.is_some());
        assert!(servers[1].credential.is_some());
    }
}
