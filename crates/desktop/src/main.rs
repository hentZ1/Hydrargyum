#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;
mod config;
mod settings;
mod state;
mod ui;
mod upnp;

fn main() {
    app::run()
}
