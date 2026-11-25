//! Kantoku backend.
//!
//! * [`memory`] — SQLite persistent context store (projects, sessions,
//!   messages, decisions, glossary, plans, worker runs, graph links) with
//!   Japanese-aware cross-project search.
//! * [`daihon`] — bridge to the Daihon scenario harness (CLI + file fallback).
//! * [`graph`] — context graph over memory and Daihon scenarios.

pub mod commands;
pub mod daihon;
pub mod graph;
pub mod memory;

use std::path::PathBuf;

use tauri::Manager;

/// Database location: `$KANTOKU_DB_PATH`, else `<app data dir>/kantoku.db`.
fn database_path(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(p) = std::env::var_os("KANTOKU_DB_PATH") {
        return Ok(PathBuf::from(p));
    }
    Ok(app.path().app_data_dir()?.join("kantoku.db"))
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let store = memory::MemoryStore::open(database_path(app)?)?;
            app.manage(commands::AppState::new(store));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_projects,
            commands::upsert_project,
            commands::record_decision,
            commands::upsert_term,
            commands::search_memory,
            commands::daihon_snapshot,
            commands::context_graph,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kantoku");
}
