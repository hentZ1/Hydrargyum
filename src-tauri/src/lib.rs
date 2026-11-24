use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hydrargyum::modules::call_session::{
    CallSession, SessionConfig, SessionStatus, ShutdownHandle,
};
use hydrargyum::modules::signaling::RendezvousServer;
use hydrargyum::modules::webrtc_transport::TransportConfig;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::sync::watch;

const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_LOCAL_SERVER_PORT: u16 = 9000;

/// Configuração enviada pela tela de entrada.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinRequest {
    server: String,
    room: String,
    name: String,
    audio: bool,
    loopback: bool,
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
    server_lock: tokio::sync::Mutex<()>,
    local_server: Mutex<Option<SocketAddr>>,
}

/// Entra em uma sala e deixa a sessão rodando em segundo plano.
#[tauri::command]
async fn join_call(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request: JoinRequest,
) -> Result<SessionStatus, String> {
    let _join_guard = state.join_lock.lock().await;

    // Uma sessão que terminou sozinha não deve bloquear uma nova entrada.
    {
        let mut guard = state
            .call
            .lock()
            .map_err(|_| "estado da chamada indisponível".to_owned())?;
        if let Some(active) = guard.as_ref()
            && !active.is_finished()
        {
            return Err("já existe uma chamada ativa".to_owned());
        }
        *guard = None;
    }

    let server = request.server.trim();
    if server.is_empty() {
        return Err("informe a URL do servidor Rendezvous".to_owned());
    }

    let room = if request.room.trim().is_empty() {
        "geral".to_owned()
    } else {
        request.room.trim().to_owned()
    };
    let name = if request.name.trim().is_empty() {
        "Convidado".to_owned()
    } else {
        request.name.trim().to_owned()
    };

    let transport = if request.loopback {
        TransportConfig::loopback()
    } else {
        TransportConfig::default()
    };
    let config = SessionConfig {
        rendezvous_url: server.to_owned(),
        room,
        display_name: name,
        enable_audio: request.audio,
        transport,
        ..SessionConfig::default()
    };

    let (session, shutdown) = CallSession::connect(config)
        .await
        .map_err(|error| error.to_string())?;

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
                error: Some(error.to_string()),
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
            .map_err(|_| "estado da chamada indisponível".to_owned())?;
        *guard = Some(ActiveCall {
            shutdown,
            task,
            status: status_rx,
            finished,
        });
    }

    Ok(initial_status)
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

/// Inicia um Rendezvous local em `0.0.0.0` e devolve a URL de loopback.
#[tauri::command]
async fn start_local_server(
    state: State<'_, AppState>,
    port: Option<u16>,
) -> Result<String, String> {
    let _server_guard = state.server_lock.lock().await;

    let existing = {
        let guard = state
            .local_server
            .lock()
            .map_err(|_| "estado do servidor indisponível".to_owned())?;
        *guard
    };
    if let Some(addr) = existing {
        return Ok(format!("ws://127.0.0.1:{}", addr.port()));
    }

    let port = port.unwrap_or(DEFAULT_LOCAL_SERVER_PORT);
    let (_server, addr) = RendezvousServer::bind(("0.0.0.0", port))
        .await
        .map_err(|error| format!("não foi possível iniciar o servidor local: {error}"))?;

    {
        let mut guard = state
            .local_server
            .lock()
            .map_err(|_| "estado do servidor indisponível".to_owned())?;
        *guard = Some(addr);
    }

    log::info!("Rendezvous local ouvindo em 0.0.0.0:{}", addr.port());
    Ok(format!("ws://127.0.0.1:{}", addr.port()))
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
            join_call,
            leave_call,
            get_status,
            start_local_server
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
