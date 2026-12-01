//! Kantoku backend.
//!
//! * [`memory`] — SQLite persistent context store (projects, sessions,
//!   messages, decisions, glossary, plans, worker runs, settings, events)
//!   with Japanese-aware cross-project search.
//! * [`daihon`] — bridge to the Daihon scenario harness (CLI + file fallback).
//! * [`graph`] — context graph over memory and Daihon scenarios.
//! * [`llm`] — the overseer brain (local CLI, HTTP API, deterministic).
//! * [`workers`] — claude / codex / agy routing and runners.
//! * [`orchestrator`] — planning → autonomous execution → Daihon course
//!   correction → verified completion report, and cross-project Q&A.
//! * [`runtime_log`] — ring buffer of live process activity for the UI.
//! * [`commands`] — Tauri IPC surface; [`headless`] — CLI smoke entry.

pub mod active_agents;
pub mod attachments;
pub mod commands;
pub mod daemon;
pub mod daihon;
pub mod graph;
pub mod headless;
pub mod llm;
pub mod memory;
pub mod models;
pub mod notify;
pub mod orchestrator;
pub mod process;
pub mod runtime_log;
pub mod settings;
pub mod workers;

use std::path::{Path, PathBuf};

use tauri::Manager;

/// Resolve a user-supplied or stored directory path to an absolute directory
/// path. Expands a leading `~/` and recovers Unix paths missing their leading
/// `/` (e.g. `Users/alice/proj` accepted when a macOS `.app` launches with
/// `cwd = /`). Existing absolute paths are returned unchanged so symlinks and
/// test temp dirs keep their spelling.
pub fn normalize_dir_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = if trimmed == "~" {
        std::env::var_os("HOME").map(PathBuf::from)?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_absolute() {
        return expanded.is_dir().then_some(expanded);
    }
    if expanded.is_dir() {
        if let Ok(cwd) = std::env::current_dir() {
            let joined = cwd.join(&expanded);
            if joined.is_dir() {
                return Some(joined);
            }
        }
        return std::fs::canonicalize(&expanded).ok();
    }
    #[cfg(unix)]
    {
        let rooted = Path::new("/").join(&expanded);
        if rooted.is_dir() {
            return Some(rooted);
        }
    }
    None
}

/// Database location: `$KANTOKU_DB_PATH`, else `<app data dir>/kantoku.db`.
fn database_path(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(p) = std::env::var_os("KANTOKU_DB_PATH") {
        return Ok(PathBuf::from(p));
    }
    Ok(app.path().app_data_dir()?.join("kantoku.db"))
}

pub fn run() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let db = database_path(app)?;
            let state_dir = db
                .parent()
                .map(|p| p.join("state"))
                .unwrap_or_else(|| PathBuf::from("state"));
            let store = memory::MemoryStore::open(&db)?;
            let state = commands::AppState::new(store, state_dir.clone()).with_db_path(&db);
            let logs = state.runtime_logs.clone();
            let local_agents = state.active_agents.clone();
            let daemon_agents = state.daemon_active_agents.clone();
            {
                let app_handle = app.handle().clone();
                let da = daemon_agents.clone();
                local_agents.add_listener(std::sync::Arc::new(move |local| {
                    use tauri::Emitter;
                    let mut merged = local.to_vec();
                    if let Ok(d) = da.lock() {
                        merged.extend(d.iter().cloned());
                    }
                    let event_name = commands::ORCHESTRATOR_EVENT;
                    let _ = app_handle.emit(
                        event_name,
                        &orchestrator::OrchestratorEvent::ActiveAgentsChanged { agents: merged },
                    );
                }));
            }
            app.manage(state);
            {
                let db_for_refresh = db.clone();
                let state_dir_for_refresh = state_dir.clone();
                std::thread::spawn(move || {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = daemon::restart_if_stale_and_idle(
                            &exe,
                            &db_for_refresh,
                            &state_dir_for_refresh,
                            settings::ExecutionMode::Daemon,
                        );
                    }
                });
            }
            commands::spawn_daemon_event_bridge(app.handle().clone(), state_dir, logs, local_agents, daemon_agents);
            commands::spawn_ntfy_reply_poller(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // projects
            commands::list_projects,
            commands::create_project,
            commands::select_project,
            // sessions & chat
            commands::list_sessions,
            commands::create_session,
            commands::get_messages,
            commands::send_message,
            commands::save_attachment,
            commands::read_attachment_data_url,
            commands::paste_clipboard_attachments,
            // plans & autonomous execution
            commands::get_active_plan,
            commands::list_plans,
            commands::approve_plan,
            commands::run_plan_autonomous,
            commands::get_plan_run_state,
            commands::get_worker_runs,
            commands::get_overseer_context,
            commands::update_plan_options,
            commands::update_plan_capabilities,
            commands::mark_manual_capability,
            commands::generate_manual_guide,
            commands::approve_part,
            commands::request_part_revision,
            commands::get_part_diff,
            commands::list_pending_questions,
            commands::answer_clarification,
            commands::send_test_notification,
            // memory & Q&A
            commands::search_memory,
            commands::record_decision,
            commands::record_term,
            commands::list_decisions,
            commands::list_terms,
            // Daihon & context graph
            commands::get_daihon_snapshot,
            commands::run_daihon_watch,
            commands::ensure_daihon_watch,
            commands::mark_daihon_check,
            commands::get_context_graph,
            // behind-the-scenes runtime log & active agents
            commands::get_runtime_logs,
            commands::clear_runtime_logs,
            commands::get_active_agents,
            // settings & daemon
            commands::get_settings,
            commands::update_settings,
            commands::list_available_models,
            commands::get_daemon_status,
            commands::install_daemon,
            commands::uninstall_daemon,
            commands::start_daemon,
            commands::stop_daemon,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Kantoku");
    app.run(|_handle, event| {
        if let tauri::RunEvent::Exit = event {
            // In-app worker CLIs are cleaned up cleanly on exit; any detached /
            // launchd background daemon runs in its own process and keeps going.
            process::kill_all_active_children();
        }
    });
}
