use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hydrargyum::modules::call_session::{
    CallSession, SessionConfig, SessionError, SessionStatus, ShutdownHandle,
};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};
use tokio::sync::watch;

use crate::settings::AppSettings;
use crate::state::AppState;
use crate::ui::session_error;
use crate::upnp;

const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Tempo extra para recolher a task depois de `abort()`.
const ABORT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Dados da tela de entrada para criar uma chamada.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRequest {
    pub name: String,
    pub audio: bool,
}

/// Dados da tela de entrada para entrar com um convite.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequest {
    pub name: String,
    pub audio: bool,
    pub invite: String,
}

/// Evento emitido quando o loop da sessão termina, com ou sem erro.
#[derive(Clone, Debug, Serialize)]
pub struct SessionEnded {
    pub ok: bool,
    pub error: Option<String>,
}

pub struct ActiveCall {
    pub shutdown: ShutdownHandle,
    pub task: tauri::async_runtime::JoinHandle<()>,
    pub status: watch::Receiver<SessionStatus>,
    pub finished: Arc<AtomicBool>,
    pub invite_text: Option<String>,
}

impl ActiveCall {
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
}

fn display_name(value: String) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "Convidado".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Inicia a sessão e mantém o loop rodando em segundo plano.
pub async fn start_session(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    config: SessionConfig,
) -> Result<SessionStatus, SessionError> {
    let _join_guard = state.join_lock.lock().await;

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
        let _finish_guard = crate::app::FinishGuard(Arc::clone(&finished_for_task));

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

/// Cria uma chamada. O host sobe seu próprio Rendezvous local.
/// Se UPnP estiver ativado, tenta abrir a porta 9000 no roteador.
#[tauri::command]
pub async fn create_call(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request: CreateRequest,
) -> Result<SessionStatus, String> {
    use crate::config::signaling_mode;

    let mut settings = AppSettings::load();
    let name = display_name(request.name);

    // Validação cedo: se o usuário deixou o placeholder ou uma URL inválida,
    // falha antes de abrir portas no roteador.
    let configured = settings.advertise_url_or_default();
    if !configured.is_empty() {
        crate::config::validate_advertise_url(&configured)?;
    }

    // UPnP acontece FORA do `join_lock` (que só é tomado em `start_session`):
    // uma chamada SOAP lenta não pode bloquear entrada/saída de chamadas.
    if settings.auto_upnp_or_default() {
        let result = upnp::upnp_add_mapping().await;
        if result.success {
            // O roteador pode escolher uma porta externa diferente de 9000.
            // O convite precisa anunciar exatamente o endereço mapeado.
            if let (Some(ip), Some(port)) = (result.external_ip, result.external_port) {
                settings.advertise_url = Some(format!("wss://{ip}:{port}"));
            }
        } else if let Some(error) = result.error {
            log::warn!("UPnP não mapeou a porta: {error}");
        }
    }

    let config = match signaling_mode(&settings).await? {
        crate::config::SignalingMode::Hosted {
            bind,
            advertise_url,
        } => SessionConfig::create_hosted(bind, advertise_url, name, request.audio),
    };
    start_session(app, state, config)
        .await
        .map_err(session_error)
}

/// Retorna as configurações atuais.
#[tauri::command]
pub async fn get_settings() -> Result<AppSettings, String> {
    Ok(AppSettings::load())
}

/// Entra na chamada usando apenas o texto do convite.
#[tauri::command]
pub async fn join_call(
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

/// Devolve o convite da chamada ativa para exibição em texto na interface.
/// Diferente de `copy_invite`, não falha quando não há convite disponível.
#[tauri::command]
pub async fn get_invite(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let guard = state
        .call
        .lock()
        .map_err(|_| "estado da chamada indisponível".to_owned())?;

    Ok(guard
        .as_ref()
        .filter(|call| !call.is_finished())
        .and_then(|call| call.invite_text.clone()))
}

/// Devolve o convite da chamada ativa.
#[tauri::command]
pub async fn copy_invite(state: State<'_, AppState>) -> Result<String, String> {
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

/// Encerra a chamada e remove o mapeamento UPnP se houver.
#[tauri::command]
pub async fn leave_call(state: State<'_, AppState>) -> Result<(), String> {
    // Mantém o lock apenas durante o encerramento da tarefa, para que outra
    // chamada não comece enquanto a anterior ainda está sendo desligada.
    let join_guard = state.join_lock.lock().await;

    let active = {
        let mut guard = state
            .call
            .lock()
            .map_err(|_| "estado da chamada indisponível".to_owned())?;
        guard.take()
    };

    if let Some(mut active) = active {
        active.shutdown.request();
        // Não move o handle para o timeout: se ele expirar, ainda é preciso
        // abortar a task, senão ela fica órfã após o handle ser descartado.
        if tokio::time::timeout(LEAVE_TIMEOUT, &mut active.task)
            .await
            .is_err()
        {
            log::warn!("a sessão não encerrou em {LEAVE_TIMEOUT:?}; abortando a task");
            active.task.abort();
            if tokio::time::timeout(ABORT_DRAIN_TIMEOUT, &mut active.task)
                .await
                .is_err()
            {
                log::warn!("a task da sessão não respondeu ao abort");
            }
        }
        active.finished.store(true, Ordering::SeqCst);
    }

    // UPnP é rede externa: solta o lock antes de mexer no roteador.
    drop(join_guard);

    let settings = AppSettings::load();
    if settings.auto_upnp_or_default() {
        let result = upnp::upnp_remove_mapping().await;
        if !result.success {
            if let Some(error) = result.error {
                log::warn!("falha ao remover mapeamento UPnP: {error}");
            }
        }
    }

    Ok(())
}

/// Retorna o status atual.
#[tauri::command]
pub async fn get_status(state: State<'_, AppState>) -> Result<Option<SessionStatus>, String> {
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

/// Carrega configurações do disco.
#[tauri::command]
pub async fn settings_load() -> Result<AppSettings, String> {
    Ok(AppSettings::load())
}

/// Salva configurações no disco.
#[tauri::command]
pub async fn settings_save(settings: AppSettings) -> Result<(), String> {
    settings.save()
}

/// Detecta IP público via serviço externo.
#[tauri::command]
pub async fn settings_detect_ip() -> Result<String, String> {
    crate::settings::detect_public_ip().await
}

/// Tenta adicionar mapeamento UPnP.
#[tauri::command]
pub async fn upnp_add_mapping() -> crate::upnp::UpnpResult {
    upnp::upnp_add_mapping().await
}

/// Remove mapeamento UPnP.
#[tauri::command]
pub async fn upnp_remove_mapping() -> crate::upnp::UpnpResult {
    upnp::upnp_remove_mapping().await
}
