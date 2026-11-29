use tauri::{Builder, Manager, generate_context};

use crate::state::AppState;

pub struct FinishGuard(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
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
