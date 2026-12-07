use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hydrargyum::modules::call_session::{
    CallSession, SessionConfig, SessionError, SessionStatus, ShutdownHandle,
    find_available_port,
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
    /// Se o host deve subir um servidor TURN (coturn) temporário para
    /// auxiliar convidados atrás de NATs restritivos.
    pub enable_turn: bool,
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
    /// Se `create_call` conseguiu criar um mapeamento UPnP para esta chamada.
    /// Só é true quando o roteador respondeu e o port forwarding foi efetivado.
    pub upnp_mapped: bool,
    /// Servidor TURN (coturn) temporário subido pelo host para NAT traversal.
    /// Só é Some quando o host criou a chamada com TURN habilitado.
    pub turn_server: Option<hydrargyum::modules::turn_server::TurnServer>,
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
            upnp_mapped: false,
            turn_server: None,
        });
    }

    Ok(initial_status)
}

/// Cria uma chamada. O host sobe seu próprio Rendezvous local.
/// Se UPnP estiver ativado, tenta abrir a porta 9000 no roteador.
/// Se `enable_turn` for true, sobe um servidor TURN (coturn) temporário
/// para auxiliar convidados atrás de NATs restritivos.
#[tauri::command]
pub async fn create_call(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request: CreateRequest,
) -> Result<SessionStatus, String> {
    use crate::config::signaling_mode;
    use hydrargyum::modules::turn_server::TurnServer;
    use hydrargyum::modules::webrtc_transport::TransportConfig;

    let mut settings = AppSettings::load();
    let name = display_name(request.name);

    // Sobe o coturn temporário se o host solicitou TURN.
    // Isso acontece ANTES de criar a sessão para que as credenciais
    // estejam disponíveis no Rendezvous quando o convidado se registrar.
    let mut turn_server: Option<TurnServer> = None;
    if request.enable_turn {
        match TurnServer::spawn().await {
            Ok(ts) => {
                turn_server = Some(ts);
                log::info!(
                    "coturn temporário iniciado: {}",
                    turn_server.as_ref().unwrap().config().turn_url
                );
            }
            Err(error) => {
                log::warn!("não foi possível iniciar o coturn: {error}");
                return Err(format!("não foi possível iniciar o servidor TURN: {error}"));
            }
        }
    }

    // Constrói a configuração de transporte com credenciais TURN se configuradas
    // nas settings (para uso direto do WebRTC, independente do coturn).
    let mut transport = TransportConfig::default();
    if let (Some(url), Some(username), Some(password)) = (
        &settings.turn_url,
        &settings.turn_username,
        &settings.turn_password,
    ) {
        transport = transport
            .with_turn(url.clone(), username.clone(), password.clone())
            .map_err(|e| format!("configuração TURN inválida: {e}"))?;
        log::info!("servidor TURN configurado: {}", url);
    }

    // Validação cedo: se o usuário deixou o placeholder ou uma URL inválida,
    // falha antes de abrir portas no roteador.
    let configured = settings.advertise_url_or_default();
    if !configured.is_empty() {
        crate::config::validate_advertise_url(&configured)?;
    }

    // UPnP acontece FORA do `join_lock` (que só é tomado em `start_session`):
    // uma chamada SOAP lenta não pode bloquear entrada/saída de chamadas.
    let mut upnp_mapped = false;
    let mut detected_port: Option<u16> = None;
    if settings.auto_upnp_or_default() {
        let _upnp_guard = state.upnp_lock.lock().await;
        let result = upnp::upnp_add_mapping().await;
        if result.success {
            // O roteador pode escolher uma porta externa diferente de 9000.
            // O convite precisa anunciar exatamente o endereço mapeado.
            if let (Some(ip), Some(port)) = (result.external_ip, result.external_port) {
                settings.advertise_url = Some(format!("wss://{ip}:{port}"));
                detected_port = Some(port);
            }
            upnp_mapped = true;
        } else if let Some(error) = result.error {
            // UPnP não respondeu: desativa automaticamente o port forwarding
            // automático para não travar tentativas futuras, e continua sem UPnP.
            log::warn!("UPnP não respondeu ({error}); desativando port forwarding automático");
            settings.auto_upnp = Some(false);
            let _ = settings.save();
        }
    }

    // Se ainda não há porta detectada (UPnP desativado ou falhou), detecta o IP
    // público automaticamente para que o usuário não precise configurá-lo.
    if detected_port.is_none() && settings.advertise_url_or_default().is_empty() {
        match crate::settings::detect_public_ip().await {
            Ok(public_ip) => {
                settings.advertise_url = Some(format!("wss://{public_ip}:9000"));
                log::info!("IP público detectado automaticamente: {public_ip}");
            }
            Err(error) => {
                log::warn!("não foi possível detectar IP público automaticamente: {error}");
            }
        }
    }

    // Se UPnP não está ativado (ou não mapeou), tenta encontrar uma porta
    // disponível localmente começando por 9000, para que o host possa iniciar
    // o Rendezvous mesmo quando a porta padrão estiver ocupada.
    if detected_port.is_none() {
        if let Some(port) = find_available_port(9000) {
            detected_port = Some(port);
            // Atualiza a porta no advertise_url mantendo o IP já detectado.
            if let Some(url) = &settings.advertise_url {
                let host = url
                    .trim_start_matches("wss://")
                    .split(':')
                    .next()
                    .unwrap_or("0.0.0.0")
                    .to_owned();
                settings.advertise_url = Some(format!("wss://{host}:{port}"));
            } else {
                settings.advertise_url = Some(format!("wss://0.0.0.0:{port}"));
            }
        } else {
            return Err("nenhuma porta disponível para o Rendezvous".to_owned());
        }
    }

    let mut mode = signaling_mode(&settings).await?;
    // Se detectamos uma porta diferente de 9000, atualiza o bind do servidor
    // para escutar nessa porta (caso a padrão esteja ocupada).
    if let Some(port) = detected_port {
        let crate::config::SignalingMode::Hosted { bind, .. } = &mut mode;
        *bind = format!("0.0.0.0:{port}");
    }
    let config = match mode {
        crate::config::SignalingMode::Hosted {
            bind,
            advertise_url,
        } => SessionConfig {
            embedded_server: Some(hydrargyum::modules::call_session::EmbeddedServerConfig {
                bind,
                advertise_url,
            }),
            display_name: name,
            enable_audio: request.audio,
            transport,
            // Passa a config do coturn para o Rendezvous gerar credenciais TURN
            // temporárias para o convidado.
            turn_config: turn_server.as_ref().map(|ts| ts.config().clone()),
            ..SessionConfig::default()
        },
    };
    let state_for_session = state.clone();
    let initial_status = match start_session(app, state_for_session, config).await {
        Ok(status) => status,
        Err(error) => {
            // Se a sessão falhar após o UPnP ter mapeado a porta, remove o
            // mapeamento para não deixar portas abertas no roteador órfãs.
            if upnp_mapped {
                let _ = upnp::upnp_remove_mapping().await;
            }
            // O TurnServer será dropado aqui (saindo do escopo), encerrando o coturn.
            return Err(session_error(error));
        }
    };

    // Marca se o mapeamento UPnP foi criado, para que `leave_call` só tente
    // removê-lo quando houver realmente algo para remover.
    if upnp_mapped
        && let Ok(mut guard) = state.call.lock()
        && let Some(active) = guard.as_mut()
    {
        active.upnp_mapped = true;
        active.turn_server = turn_server;
    }

    Ok(initial_status)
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
    let invite_text = request.invite.trim();
    let mut config = SessionConfig::join_from_invite(
        invite_text,
        display_name(request.name),
        request.audio,
    )
    .map_err(|_| "convite inválido".to_owned())?;

    // Aplica credenciais TURN se configuradas nas settings.
    let settings = AppSettings::load();
    if let (Some(url), Some(username), Some(password)) = (
        &settings.turn_url,
        &settings.turn_username,
        &settings.turn_password,
    ) {
        config.transport = config
            .transport
            .with_turn(url.clone(), username.clone(), password.clone())
            .map_err(|e| format!("configuração TURN inválida: {e}"))?;
    }

    // Extrai o host do convite para tentar outras portas se a conexão falhar.
    let host = config
        .rendezvous_url
        .trim_start_matches("wss://")
        .split(':')
        .next()
        .unwrap_or("")
        .to_owned();

    // Portas a tentar, começando pela especificada no convite.
    let invite_port: u16 = config
        .rendezvous_url
        .rsplit(':')
        .next()
        .and_then(|s| s.trim_end_matches('/').parse().ok())
        .unwrap_or(9000);
    let ports_to_try: Vec<u16> = std::iter::once(invite_port)
        .chain((9000..=9010).filter(|&p| p != invite_port))
        .collect();

    let mut last_error: Option<String> = None;
    for port in ports_to_try {
        let mut attempt_config = config.clone();
        attempt_config.rendezvous_url = format!("wss://{host}:{port}");

        match start_session(app.clone(), state.clone(), attempt_config).await {
            Ok(status) => return Ok(status),
            Err(error) => {
                last_error = Some(session_error(error));
                // Se o erro não é de conexão/timeout, não adianta tentar outras portas.
                if !last_error.as_ref().unwrap().contains("tempo limite")
                    && !last_error.as_ref().unwrap().contains("Timeout")
                {
                    break;
                }
                log::debug!("porta {port} falhou, tentando próxima");
            }
        }
    }

    Err(last_error.unwrap_or_else(|| "não foi possível conectar em nenhuma porta".to_owned()))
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

    let mut drain_failed = false;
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
                drain_failed = true;
            }
        }

        if drain_failed {
            // A task pode ainda estar usando portas/áudio: não libera o lock
            // nem remove o mapeamento UPnP de uma chamada que continua viva.
            if let Ok(mut guard) = state.call.lock() {
                *guard = Some(active);
            }
            return Err("a sessão não encerrou; tente novamente".to_owned());
        }
        active.finished.store(true, Ordering::SeqCst);
    }

    // UPnP é rede externa: solta o lock antes de mexer no roteador.
    drop(join_guard);

    let settings = AppSettings::load();
    if settings.auto_upnp_or_default() {
        // Só tenta remover se `create_call` efetivamente criou um mapeamento.
        // Se não houve roteador ou o mapeamento falhou, não há nada para remover.
        let has_mapping = {
            let guard = state
                .call
                .lock()
                .map_err(|_| "estado da chamada indisponível".to_owned())?;
            guard.as_ref().map(|c| c.upnp_mapped).unwrap_or(false)
        };
        if has_mapping {
            let _upnp_guard = state.upnp_lock.lock().await;
            let result = upnp::upnp_remove_mapping().await;
            if !result.success && let Some(error) = result.error {
                log::debug!("falha ao remover mapeamento UPnP: {error}");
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
pub async fn upnp_add_mapping(
    state: State<'_, AppState>,
) -> Result<crate::upnp::UpnpResult, String> {
    let _guard = state.upnp_lock.lock().await;
    Ok(upnp::upnp_add_mapping().await)
}

/// Remove mapeamento UPnP.
#[tauri::command]
pub async fn upnp_remove_mapping(
    state: State<'_, AppState>,
) -> Result<crate::upnp::UpnpResult, String> {
    let _guard = state.upnp_lock.lock().await;
    Ok(upnp::upnp_remove_mapping().await)
}
