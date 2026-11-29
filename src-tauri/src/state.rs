use std::sync::Mutex;

/// Estado compartilhado da aplicação Tauri.
#[derive(Default)]
pub struct AppState {
    pub call: Mutex<Option<crate::commands::ActiveCall>>,
    pub join_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }
}
