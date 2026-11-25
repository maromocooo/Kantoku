//! Tauri commands exposed to the React UI. Each command is a thin wrapper
//! over the library API so that behaviour stays testable without a window.

use std::sync::Mutex;

use tauri::State;

use crate::daihon::{DaihonClient, DaihonSnapshot};
use crate::graph::{self, ContextGraph, GraphFilter};
use crate::memory::{
    Decision, GlossaryTerm, MemoryStore, NewDecision, NewTerm, Project, SearchHit,
};

pub struct AppState {
    pub memory: Mutex<MemoryStore>,
}

impl AppState {
    pub fn new(memory: MemoryStore) -> Self {
        Self {
            memory: Mutex::new(memory),
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn with_store<T>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&MemoryStore) -> Result<T, String>,
) -> Result<T, String> {
    let guard = state.memory.lock().map_err(|_| "memory store lock poisoned".to_string())?;
    f(&guard)
}

#[tauri::command]
pub fn list_projects(state: State<'_, AppState>) -> Result<Vec<Project>, String> {
    with_store(&state, |s| s.list_projects().map_err(err))
}

#[tauri::command]
pub fn upsert_project(
    state: State<'_, AppState>,
    name: String,
    root_path: Option<String>,
    description: Option<String>,
) -> Result<Project, String> {
    with_store(&state, |s| {
        s.upsert_project(&name, root_path.as_deref(), description.as_deref())
            .map_err(err)
    })
}

#[tauri::command]
pub fn record_decision(state: State<'_, AppState>, input: NewDecision) -> Result<Decision, String> {
    with_store(&state, |s| s.record_decision(input).map_err(err))
}

#[tauri::command]
pub fn upsert_term(state: State<'_, AppState>, input: NewTerm) -> Result<GlossaryTerm, String> {
    with_store(&state, |s| s.upsert_term(input).map_err(err))
}

#[tauri::command]
pub fn search_memory(
    state: State<'_, AppState>,
    query: String,
    project_hint: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>, String> {
    with_store(&state, |s| {
        s.search_cross_project(&query, project_hint.as_deref(), limit.unwrap_or(20))
            .map_err(err)
    })
}

#[tauri::command]
pub async fn daihon_snapshot(project_root: String) -> Result<DaihonSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || DaihonClient::new(project_root).snapshot())
        .await
        .map_err(err)?
        .map_err(err)
}

#[tauri::command]
pub fn context_graph(
    state: State<'_, AppState>,
    filter: Option<GraphFilter>,
) -> Result<ContextGraph, String> {
    with_store(&state, |s| {
        let (snapshots, _failed) =
            graph::load_project_snapshots(s, crate::daihon::SnapshotMode::FilesOnly).map_err(err)?;
        let g = graph::build_context_graph(s, &snapshots).map_err(err)?;
        Ok(match filter {
            Some(f) => g.apply(&f),
            None => g,
        })
    })
}
