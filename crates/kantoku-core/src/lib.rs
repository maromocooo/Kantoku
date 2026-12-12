//! Kantoku core — everything that runs without a window.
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
//! * [`app_state`] — the behaviour behind every IPC command, usable without
//!   a window; [`daemon`] — the background service and `launchd`;
//!   [`headless`] — CLI smoke entry.
//! * [`watch`] — the headless watcher framework (once / periodic, locks,
//!   skip-if-unchanged, status) around the swappable [`watch::WatchRunner`].
//!
//! The Tauri desktop app (`src-tauri`) and the headless `kantoku` CLI
//! (`crates/kantoku-cli`) are thin front-ends over this crate.

pub mod active_agents;
pub mod agent_runs;
pub mod app_state;
pub mod attachments;
pub mod auto_fix;
pub mod auto_merge;
pub mod confine;
pub mod daemon;
pub mod daihon;
pub mod graph;
pub mod headless;
pub mod investigate;
pub mod llm;
pub mod memory;
pub mod models;
pub mod notice;
pub mod notify;
pub mod orchestrator;
pub mod process;
pub mod prompt_input;
pub mod redact;
pub mod runtime_log;
pub mod sakka_writing;
pub mod settings;
pub mod watch;
pub mod workers;

use std::path::{Path, PathBuf};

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
