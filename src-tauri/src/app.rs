use std::time::Duration;

use tauri::{Builder, Manager, generate_context};

use crate::state::AppState;

const EXIT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const EXIT_ABORT_TIMEOUT: Duration = Duration::from_millis(250);

pub struct FinishGuard(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Retira a chamada ativa do estado e pede o shutdown gracioso.
///
/// Não adquire `join_lock`: o callback de saída roda na thread principal e
/// esperar por um mutex assíncrono aqui poderia travar o processo. A task da
/// chamada não usa esse lock, apenas emite eventos para a interface.
fn take_active_call(state: &AppState) -> Option<tauri::async_runtime::JoinHandle<()>> {
    let active = {
        let Ok(mut guard) = state.call.lock() else {
            log::warn!("estado da chamada corrompido ao encerrar");
            return None;
        };
        guard.take()?
    };
    active.shutdown.request();
    Some(active.task)
}

pub fn run() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let app = Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            crate::commands::create_call,
            crate::commands::join_call,
            crate::commands::copy_invite,
            crate::commands::get_invite,
            crate::commands::leave_call,
            crate::commands::get_status,
            crate::commands::get_settings,
            crate::commands::settings_load,
            crate::commands::settings_save,
            crate::commands::settings_detect_ip,
            crate::commands::upnp_add_mapping,
            crate::commands::upnp_remove_mapping,
        ])
        .build(generate_context!())
        .expect("erro ao criar a aplicação Tauri");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
            let state = app_handle.state::<AppState>();
            let Some(mut task) = take_active_call(&state) else {
                // Sem chamada ativa, o evento de saída segue normalmente.
                return;
            };

            // Segura o encerramento até a sessão liberar portas/áudio.
            api.prevent_exit();

            tauri::async_runtime::block_on(async {
                if tokio::time::timeout(EXIT_SHUTDOWN_TIMEOUT, &mut task)
                    .await
                    .is_err()
                {
                    log::warn!("a sessão não encerrou em {EXIT_SHUTDOWN_TIMEOUT:?}; abortando");
                    task.abort();
                    let _ = tokio::time::timeout(EXIT_ABORT_TIMEOUT, &mut task).await;
                }
            });

            // Reinício é tratado pelo próprio Tauri; não reenvia o código especial.
            if code != Some(tauri::RESTART_EXIT_CODE) {
                app_handle.exit(code.unwrap_or(0));
            }
        }
    });
}
