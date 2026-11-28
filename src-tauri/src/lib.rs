use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hydrargyum::modules::call_session::{
    CallSession, SessionConfig, SessionError, SessionStatus, ShutdownHandle,
};
use hydrargyum::modules::protocol::validate_rendezvous_url;
use hydrargyum::modules::signaling::SignalingError;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::sync::watch;

const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
const SIGNALING_NOT_CONFIGURED: &str =
    "Configure HYDRARGYUM_ADVERTISE_URL (servidor do host) ou HYDRARGYUM_RENDEZVOUS_URL";
const DEFAULT_HOST_BIND: &str = "0.0.0.0:9000";
const INVALID_RENDEZVOUS_URL: &str =
    "URL do Rendezvous inválida (use wss://; em debug, ws:// de loopback/LAN)";
const INVALID_ADVERTISE_URL: &str = "URL anunciada inválida (use wss://)";

/// Dados da tela de entrada para criar uma chamada.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequest {
    name: String,
    audio: bool,
}

/// Dados da tela de entrada para entrar com um convite.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinRequest {
    name: String,
    audio: bool,
    invite: String,
}

/// Evento emitido quando o loop da sessão termina, com ou sem erro.
#[derive(Clone, Debug, Serialize)]
struct SessionEnded {
    ok: bool,
    error: Option<String>,
}

struct ActiveCall {
    shutdown: ShutdownHandle,
    task: tauri::async_runtime::JoinHandle<()>,
    status: watch::Receiver<SessionStatus>,
    finished: Arc<AtomicBool>,
    /// Convite pré-calculado; `None` no modo LAN, onde não há URL pública.
    invite_text: Option<String>,
}

impl ActiveCall {
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct AppState {
    call: Mutex<Option<ActiveCall>>,
    join_lock: tokio::sync::Mutex<()>,
}

/// O modo LAN é secundário e nunca é exposto na interface: só pode ser ligado
/// por variável de ambiente na inicialização do aplicativo.
fn lan_mode() -> bool {
    std::env::var("HYDRARGYUM_LAN_MODE").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Como o host disponibiliza a sinalização para a chamada.
enum SignalingMode {
    /// Servidor público externo: o host apenas se conecta.
    Public(String),
    /// O app do host sobe o servidor e anuncia a URL no convite.
    Hosted { bind: String, advertise_url: String },
    /// Modo LAN secundário com endereço efêmero, sem convite compartilhável.
    Lan,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn host_bind() -> Result<String, String> {
    let bind = env_nonempty("HYDRARGYUM_HOST_BIND").unwrap_or_else(|| DEFAULT_HOST_BIND.to_owned());
    bind.parse::<SocketAddr>()
        .map_err(|_| "HYDRARGYUM_HOST_BIND inválido".to_owned())?;
    Ok(bind)
}

/// IP LAN usado por padrão em debug. O `connect` não envia pacotes: só pede ao
/// sistema o endereço de saída para escolher um IP local alcançável na rede.
fn lan_ip() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Sem configuração, o build de debug anuncia o IP LAN do host com TLS
/// autoassinado. Em release não há chute: é preciso informar a URL explicitamente.
fn default_advertise_url(bind: &str) -> String {
    let port = bind
        .rsplit_once(':')
        .and_then(|(_, value)| value.parse::<u16>().ok())
        .unwrap_or(9000);
    let ip = lan_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    format!("wss://{}", SocketAddr::new(ip, port))
}

/// `HYDRARGYUM_ADVERTISE_URL` liga o modo em que o próprio host roda o
/// sinalizador; a URL precisa ser alcançável pelos convidados (`wss://`).
fn signaling_mode() -> Result<SignalingMode, String> {
    if lan_mode() {
        return Ok(SignalingMode::Lan);
    }

    if let Some(advertise_url) = env_nonempty("HYDRARGYUM_ADVERTISE_URL") {
        validate_advertise_url(&advertise_url)?;
        return Ok(SignalingMode::Hosted {
            bind: host_bind()?,
            advertise_url,
        });
    }

    if let Some(url) = env_nonempty("HYDRARGYUM_RENDEZVOUS_URL") {
        validate_public_url(&url)?;
        return Ok(SignalingMode::Public(url));
    }

    if cfg!(debug_assertions) {
        let bind = host_bind()?;
        return Ok(SignalingMode::Hosted {
            advertise_url: default_advertise_url(&bind),
            bind,
        });
    }

    Err(SIGNALING_NOT_CONFIGURED.to_owned())
}

/// A URL anunciada pelo host sempre termina TLS localmente, então exige
/// `wss://` mesmo em debug (o certificado é autoassinado e fixado no convite).
fn validate_advertise_url(url: &str) -> Result<(), String> {
    if !url.to_ascii_lowercase().starts_with("wss://") {
        return Err(INVALID_ADVERTISE_URL.to_owned());
    }
    validate_public_url(url).map_err(|_| INVALID_ADVERTISE_URL.to_owned())
}

/// Em debug, `ws://` é aceito apenas para loopback/LAN em um Rendezvous externo;
/// em release continua obrigatório `wss://`.
fn validate_public_url(url: &str) -> Result<(), String> {
    validate_rendezvous_url(url, cfg!(debug_assertions))
        .map_err(|_| INVALID_RENDEZVOUS_URL.to_owned())
}

fn display_name(value: String) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "Convidado".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Mensagens de erro mostradas na interface. Nunca ecoam convite, segredo ou
/// endereço de rede.
fn session_error(error: SessionError) -> String {
    match error {
        SessionError::CallNotActive => "chamada não está mais ativa".to_owned(),
        SessionError::InvalidInvite(_) => "convite inválido".to_owned(),
        SessionError::JoinRejected(reason) => reason.to_string(),
        // As variantes abaixo podem carregar detalhes de rede ou URLs. A UI
        // recebe apenas mensagens fixas, sem ip, convite ou SDP.
        SessionError::Signaling(SignalingError::InvalidUrl(_)) => {
            "URL do Rendezvous inválida".to_owned()
        }
        SessionError::Signaling(_) => {
            "não foi possível conectar ao Rendezvous: confira se o servidor do host está acessível"
                .to_owned()
        }
        SessionError::Transport(_) => "falha na conexão com os participantes".to_owned(),
        SessionError::Audio(_) => "microfone indisponível".to_owned(),
        SessionError::Rendezvous(message) => {
            // Mensagens fixas criadas aqui não carregam endereço nem convite e
            // podem ser mostradas; qualquer outra é substituída por texto seguro.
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

/// Inicia a sessão e mantém o loop rodando em segundo plano.
async fn start_session(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    config: SessionConfig,
) -> Result<SessionStatus, SessionError> {
    let _join_guard = state.join_lock.lock().await;

    // Uma sessão que terminou sozinha não deve bloquear uma nova entrada.
    {
        let mut guard = state
            .call
            .lock()
            .map_err(|_| SessionError::Rendezvous("estado da chamada indisponível".to_owned()))?;
        if let Some(active) = guard.as_ref()
            && !active.is_finished()
        {
            return Err(SessionError::Rendezvous(
                "já existe uma chamada ativa".to_owned(),
            ));
        }
        *guard = None;
    }

    let (session, shutdown) = CallSession::connect(config).await?;

    let invite_text = session.invite().ok().map(|invite| invite.encode());
    let status_rx = session.status_receiver();
    let initial_status = status_rx.borrow().clone();

    let finished = Arc::new(AtomicBool::new(false));
    let finished_for_task = Arc::clone(&finished);
    let app_for_events = app.clone();
    let mut forward_rx = status_rx.clone();
    let task = tauri::async_runtime::spawn(async move {
        let _finish_guard = FinishGuard(Arc::clone(&finished_for_task));

        // A sessão e o encaminhamento de status ficam na mesma tarefa para
        // garantir que nenhum status chegue depois do evento de fim.
        let run = session.run();
        tokio::pin!(run);
        let mut status_open = true;
        let result = loop {
            tokio::select! {
                result = &mut run => break result,
                changed = forward_rx.changed(), if status_open => {
                    match changed {
                        Ok(()) => {
                            let status = forward_rx.borrow_and_update().clone();
                            if let Err(error) = app_for_events.emit("session-status", status) {
                                log::warn!("não foi possível emitir o status da sessão: {error}");
                            }
                        }
                        Err(_) => status_open = false,
                    }
                }
            }
        };

        finished_for_task.store(true, Ordering::SeqCst);
        let payload = match result {
            Ok(()) => SessionEnded {
                ok: true,
                error: None,
            },
            Err(error) => SessionEnded {
                ok: false,
                // O papel do fluxo já foi decidido em `connect`; aqui apenas
                // sinalizamos que a chamada terminou, sem detalhes sensíveis.
                error: Some(session_error(error)),
            },
        };
        if let Err(error) = app_for_events.emit("session-ended", payload) {
            log::warn!("não foi possível emitir o fim da sessão: {error}");
        }
    });

    {
        let mut guard = state
            .call
            .lock()
            .map_err(|_| SessionError::Rendezvous("estado da chamada indisponível".to_owned()))?;
        *guard = Some(ActiveCall {
            shutdown,
            task,
            status: status_rx,
            finished,
            invite_text,
        });
    }

    Ok(initial_status)
}

/// Cria uma chamada. O host é definido pelo fluxo, nunca por escolha manual:
/// quem cria coordena a sala e pode servir o próprio Rendezvous.
#[tauri::command]
async fn create_call(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request: CreateRequest,
) -> Result<SessionStatus, String> {
    let name = display_name(request.name);
    let config = match signaling_mode()? {
        SignalingMode::Public(url) => SessionConfig::create(url, name, request.audio),
        SignalingMode::Hosted {
            bind,
            advertise_url,
        } => SessionConfig::create_hosted(bind, advertise_url, name, request.audio),
        SignalingMode::Lan => SessionConfig::create(String::new(), name, request.audio),
    };
    start_session(app, state, config)
        .await
        .map_err(session_error)
}

/// Entra na chamada usando apenas o texto do convite.
#[tauri::command]
async fn join_call(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request: JoinRequest,
) -> Result<SessionStatus, String> {
    let config = SessionConfig::join_from_invite(
        request.invite.trim(),
        display_name(request.name),
        request.audio,
    )
    .map_err(|_| "convite inválido".to_owned())?;

    start_session(app, state, config)
        .await
        .map_err(session_error)
}

/// Devolve o convite da chamada ativa para a interface copiar na área de
/// transferência. No modo LAN não existe convite compartilhável.
#[tauri::command]
async fn copy_invite(state: State<'_, AppState>) -> Result<String, String> {
    let guard = state
        .call
        .lock()
        .map_err(|_| "estado da chamada indisponível".to_owned())?;
    let active = guard
        .as_ref()
        .filter(|call| !call.is_finished())
        .ok_or_else(|| "nenhuma chamada ativa".to_owned())?;

    active
        .invite_text
        .clone()
        .ok_or_else(|| "convite disponível apenas com URL pública configurada".to_owned())
}

/// Solicita o encerramento gracioso e aguarda o loop terminar.
#[tauri::command]
async fn leave_call(state: State<'_, AppState>) -> Result<(), String> {
    let _join_guard = state.join_lock.lock().await;

    let active = {
        let mut guard = state
            .call
            .lock()
            .map_err(|_| "estado da chamada indisponível".to_owned())?;
        guard.take()
    };

    if let Some(active) = active {
        active.shutdown.request();
        if tokio::time::timeout(LEAVE_TIMEOUT, active.task)
            .await
            .is_err()
        {
            log::warn!("a sessão não encerrou em {LEAVE_TIMEOUT:?}");
        }
    }

    Ok(())
}

/// Retorna o status atual, limpando uma sessão que já terminou.
#[tauri::command]
async fn get_status(state: State<'_, AppState>) -> Result<Option<SessionStatus>, String> {
    let mut guard = state
        .call
        .lock()
        .map_err(|_| "estado da chamada indisponível".to_owned())?;

    if let Some(active) = guard.as_ref() {
        if active.is_finished() {
            *guard = None;
            return Ok(None);
        }
        return Ok(Some(active.status.borrow().clone()));
    }

    Ok(None)
}

struct FinishGuard(Arc<AtomicBool>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let app = tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            create_call,
            join_call,
            copy_invite,
            leave_call,
            get_status
        ])
        .build(tauri::generate_context!())
        .expect("erro ao criar a aplicação Tauri");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { .. } = event {
            let state = app_handle.state::<AppState>();
            if let Ok(mut guard) = state.call.lock()
                && let Some(active) = guard.take()
            {
                active.shutdown.request();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_publica_aceita_wss() {
        assert!(validate_public_url("wss://rendezvous.example.com").is_ok());
    }

    #[test]
    fn url_publica_rejeita_ws_remoto() {
        assert!(validate_public_url("ws://rendezvous.example.com").is_err());
    }

    #[test]
    fn debug_aceita_ws_de_loopback() {
        let result = validate_public_url("ws://127.0.0.1:9000");
        if cfg!(debug_assertions) {
            assert!(result.is_ok());
        } else {
            assert!(result.is_err());
        }
    }

    #[test]
    fn host_anunciado_exige_wss_mesmo_em_debug() {
        assert!(validate_advertise_url("wss://192.168.1.10:9000").is_ok());
        assert!(validate_advertise_url("ws://192.168.1.10:9000").is_err());
        assert!(validate_advertise_url("ws://127.0.0.1:9000").is_err());
    }

    #[test]
    fn url_padrao_do_host_e_wss() {
        let url = default_advertise_url("0.0.0.0:9000");
        assert!(url.starts_with("wss://"));
        assert!(validate_advertise_url(&url).is_ok());
    }
}
