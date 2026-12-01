//! Tauri IPC commands. Each command is a thin wrapper over
//! [`kantoku_core::app_state::AppState`], whose methods hold the behaviour so
//! it is testable without a window.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter, State};

use kantoku_core::active_agents::{ActiveAgent, ActiveAgentRegistry};
use kantoku_core::app_state::{AppState, PlanRunState, RunStarted};
use kantoku_core::daemon::{self, DaemonClient, DaemonStatus};
use kantoku_core::daihon::{DaihonClient, DaihonSnapshot, WatchOptions, WatchOutcome};
use kantoku_core::graph::{self, ContextGraph, GraphFilter};
use kantoku_core::memory::{Decision, GlossaryTerm, Message, NewDecision, NewTerm, Plan, Project, SearchHit, Session, WorkerRun};
use kantoku_core::models::{self, ModelCatalog};
use kantoku_core::orchestrator::{
    CapabilityItem, ChatResponse, ClarificationAnswerInput, ExecutionStrategy, OrchestratorEvent, OverseerContext,
    PendingQuestion, PlanDetails, ProgressSink,
};
use kantoku_core::runtime_log::{RuntimeLogBuffer, RuntimeLogEntry};
use kantoku_core::settings::{system_env, SettingsView, DAIHON_NTFY_TOPIC_ENV};

/// Event name the UI listens to for orchestration progress.
pub const ORCHESTRATOR_EVENT: &str = "kantoku://orchestrator";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Forwards orchestrator events to the webview.
pub struct TauriSink(pub AppHandle);

impl ProgressSink for TauriSink {
    fn emit(&self, event: &OrchestratorEvent) {
        let _ = self.0.emit(ORCHESTRATOR_EVENT, event);
    }
}

fn sink(app: &AppHandle) -> Arc<dyn ProgressSink> {
    Arc::new(TauriSink(app.clone()))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_projects(state: State<'_, AppState>) -> Result<Vec<Project>, String> {
    state.with_store(|s| {
        let mut projects = s.list_projects().map_err(err)?;
        for p in &mut projects {
            if let Some(raw) = p.root_path.as_deref() {
                if let Some(norm) = kantoku_core::normalize_dir_path(raw) {
                    let norm_str = norm.to_string_lossy();
                    if norm_str != raw {
                        if let Ok(healed) = s.upsert_project(&p.name, Some(norm_str.as_ref()), p.description.as_deref()) {
                            *p = healed;
                        }
                    }
                }
            }
        }
        Ok(projects)
    })
}

#[tauri::command]
pub fn create_project(
    state: State<'_, AppState>,
    name: String,
    root_path: Option<String>,
    description: Option<String>,
) -> Result<Project, String> {
    state.create_project(&name, root_path.as_deref(), description.as_deref())
}

#[tauri::command]
pub fn select_project(state: State<'_, AppState>, project_id: String) -> Result<Project, String> {
    state.select_project(&project_id)
}

// ---------------------------------------------------------------------------
// Sessions & chat
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_sessions(state: State<'_, AppState>, project_id: String) -> Result<Vec<Session>, String> {
    state.with_store(|s| s.list_sessions(&project_id).map_err(err))
}

#[tauri::command]
pub fn create_session(state: State<'_, AppState>, project_id: String, title: Option<String>) -> Result<Session, String> {
    state.with_store(|s| s.start_session(&project_id, title.as_deref()).map_err(err))
}

#[tauri::command]
pub fn get_messages(state: State<'_, AppState>, session_id: String) -> Result<Vec<Message>, String> {
    state.with_store(|s| s.list_messages(&session_id).map_err(err))
}

#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    project_id: String,
    session_id: Option<String>,
    content: String,
    attachments: Option<Vec<kantoku_core::attachments::AttachmentRef>>,
) -> Result<ChatResponse, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let combined = match attachments {
        Some(atts) if !atts.is_empty() => kantoku_core::attachments::append_attachments_to_message(&content, &atts),
        _ => content,
    };
    blocking(move || {
        let state = app2.state::<AppState>();
        state.send_message(&project_id, session_id.as_deref(), &combined, sink(&app2))
    })
    .await
}

#[tauri::command]
pub async fn save_attachment(
    app: AppHandle,
    project_id: String,
    name: String,
    mime_type: Option<String>,
    data_base64: Option<String>,
    source_path: Option<String>,
) -> Result<kantoku_core::attachments::AttachmentRef, String> {
    use tauri::Manager;
    let state_dir = app.state::<AppState>().state_dir.clone();
    blocking(move || {
        if let Some(src) = source_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            kantoku_core::attachments::import_attachment_from_path(&state_dir, &project_id, std::path::Path::new(src))
        } else if let Some(b64) = data_base64.as_deref() {
            kantoku_core::attachments::save_attachment_base64(
                &state_dir,
                &project_id,
                &name,
                mime_type.as_deref(),
                b64,
            )
        } else {
            Err("添付データまたはファイルパスを指定してください".into())
        }
    })
    .await
}

#[tauri::command]
pub async fn read_attachment_data_url(app: AppHandle, path: String) -> Result<String, String> {
    use tauri::Manager;
    let state_dir = app.state::<AppState>().state_dir.clone();
    blocking(move || kantoku_core::attachments::read_attachment_data_url(&state_dir, std::path::Path::new(&path))).await
}

#[tauri::command]
pub async fn paste_clipboard_attachments(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<kantoku_core::attachments::AttachmentRef>, String> {
    use tauri::Manager;
    let state_dir = app.state::<AppState>().state_dir.clone();
    blocking(move || kantoku_core::attachments::paste_clipboard_attachments(&state_dir, &project_id)).await
}

// ---------------------------------------------------------------------------
// Plans & autonomous execution
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_active_plan(state: State<'_, AppState>, project_id: String) -> Result<Option<Plan>, String> {
    state.get_active_plan(&project_id)
}

/// Every plan of a project, oldest first (plan history, final reports).
#[tauri::command]
pub fn list_plans(state: State<'_, AppState>, project_id: String) -> Result<Vec<Plan>, String> {
    state.list_plans(&project_id)
}

#[tauri::command]
pub fn approve_plan(
    app: AppHandle,
    state: State<'_, AppState>,
    plan_id: String,
    auto_run: Option<bool>,
) -> Result<Plan, String> {
    state.approve_plan(&plan_id, auto_run.unwrap_or(false), sink(&app))
}

/// Background bridge that polls `kantokud.sock` (when present) and forwards
/// live [`OrchestratorEvent`]s and active daemon agents to the webview.
pub fn spawn_daemon_event_bridge(
    app: AppHandle,
    state_dir: PathBuf,
    runtime_logs: Arc<RuntimeLogBuffer>,
    local_agents: Arc<ActiveAgentRegistry>,
    daemon_agents: Arc<Mutex<Vec<ActiveAgent>>>,
) {
    std::thread::spawn(move || {
        let client = DaemonClient::new(&state_dir);
        let sock = daemon::socket_path(&state_dir);
        let mut last_pid: Option<u32> = None;
        let mut cursor: u64 = 0;
        let mut last_daemon_agents: Vec<ActiveAgent> = Vec::new();
        loop {
            if sock.exists() {
                match client.poll_events_with_agents(cursor) {
                    Ok(polled) => {
                        let (pid, events, active) = (polled.pid, polled.events, polled.active_agents);
                        if last_pid != Some(pid) {
                            last_pid = Some(pid);
                            if cursor > 0 {
                                cursor = 0;
                                continue;
                            }
                        }
                        if active != last_daemon_agents {
                            last_daemon_agents = active.clone();
                            if let Ok(mut g) = daemon_agents.lock() {
                                *g = active.clone();
                            }
                            let mut merged = local_agents.list();
                            merged.extend(active);
                            let _ = app.emit(
                                ORCHESTRATOR_EVENT,
                                &OrchestratorEvent::ActiveAgentsChanged { agents: merged },
                            );
                        }
                        for ev in events {
                            cursor = cursor.max(ev.id);
                            if let OrchestratorEvent::RuntimeLog { entry } = &ev.event {
                                let scope = entry.agent_id.as_ref().map(|id| kantoku_core::runtime_log::LogScope {
                                    agent_id: id.clone(),
                                    agent_role: entry.agent_role.clone().unwrap_or_default(),
                                    agent_label: entry.agent_label.clone().unwrap_or_default(),
                                });
                                runtime_logs.push_with_scope(
                                    entry.level,
                                    &entry.source,
                                    &entry.message,
                                    entry.elapsed_secs.map(std::time::Duration::from_secs_f64),
                                    scope,
                                );
                            }
                            let _ = app.emit(ORCHESTRATOR_EVENT, &ev.event);
                        }
                    }
                    Err(_) => {
                        last_pid = None;
                        if !last_daemon_agents.is_empty() {
                            last_daemon_agents.clear();
                            if let Ok(mut g) = daemon_agents.lock() {
                                g.clear();
                            }
                            let _ = app.emit(
                                ORCHESTRATOR_EVENT,
                                &OrchestratorEvent::ActiveAgentsChanged {
                                    agents: local_agents.list(),
                                },
                            );
                        }
                    }
                }
            } else {
                last_pid = None;
                cursor = 0;
                if !last_daemon_agents.is_empty() {
                    last_daemon_agents.clear();
                    if let Ok(mut g) = daemon_agents.lock() {
                        g.clear();
                    }
                    let _ = app.emit(
                        ORCHESTRATOR_EVENT,
                        &OrchestratorEvent::ActiveAgentsChanged {
                            agents: local_agents.list(),
                        },
                    );
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
    });
}

#[tauri::command]
pub fn run_plan_autonomous(app: AppHandle, state: State<'_, AppState>, plan_id: String) -> Result<RunStarted, String> {
    state.spawn_run(&plan_id, sink(&app))
}

#[tauri::command]
pub fn get_plan_run_state(state: State<'_, AppState>, plan_id: String) -> Result<PlanRunState, String> {
    state.plan_run_state(&plan_id)
}

#[tauri::command]
pub fn get_worker_runs(
    state: State<'_, AppState>,
    project_id: String,
    plan_id: Option<String>,
) -> Result<Vec<WorkerRun>, String> {
    state.with_store(|s| s.list_worker_runs(&project_id, plan_id.as_deref()).map_err(err))
}

#[tauri::command]
pub fn get_overseer_context(state: State<'_, AppState>, plan_id: String) -> Result<OverseerContext, String> {
    state.get_overseer_context(&plan_id)
}

#[tauri::command]
pub fn update_plan_options(
    app: AppHandle,
    state: State<'_, AppState>,
    plan_id: String,
    execution_strategy: Option<ExecutionStrategy>,
    max_parallel_workers: Option<usize>,
    require_part_approval: Option<bool>,
) -> Result<Plan, String> {
    state.update_plan_options(
        &plan_id,
        execution_strategy,
        max_parallel_workers,
        require_part_approval,
        sink(&app),
    )
}

#[tauri::command]
pub fn update_plan_capabilities(
    app: AppHandle,
    state: State<'_, AppState>,
    plan_id: String,
    capabilities: Vec<CapabilityItem>,
) -> Result<Plan, String> {
    state.update_plan_capabilities(&plan_id, capabilities, sink(&app))
}

#[tauri::command]
pub async fn mark_manual_capability(
    app: AppHandle,
    plan_id: String,
    daihon_check_id: String,
    passed: bool,
    reason: Option<String>,
) -> Result<Plan, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let event_sink = sink(&app);
    blocking(move || {
        app2.state::<AppState>().mark_manual_capability(
            &plan_id,
            &daihon_check_id,
            passed,
            reason.as_deref(),
            event_sink,
        )
    })
    .await
}

#[tauri::command]
pub async fn generate_manual_guide(
    app: AppHandle,
    plan_id: String,
    daihon_check_id: String,
) -> Result<Plan, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let event_sink = sink(&app);
    blocking(move || {
        app2.state::<AppState>()
            .generate_manual_guide(&plan_id, &daihon_check_id, event_sink)
    })
    .await
}

#[tauri::command]
pub async fn mark_daihon_check(
    app: AppHandle,
    project_id: String,
    scenario_id: String,
    check_id: String,
    passed: bool,
    reason: Option<String>,
) -> Result<DaihonSnapshot, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let event_sink = sink(&app);
    blocking(move || {
        app2.state::<AppState>().mark_daihon_check(
            &project_id,
            &scenario_id,
            &check_id,
            passed,
            reason.as_deref(),
            event_sink,
        )
    })
    .await
}

#[tauri::command]
pub fn approve_part(
    app: AppHandle,
    state: State<'_, AppState>,
    plan_id: String,
    part_key: String,
) -> Result<Plan, String> {
    state.approve_part(&plan_id, &part_key, sink(&app))
}

#[tauri::command]
pub fn request_part_revision(
    app: AppHandle,
    state: State<'_, AppState>,
    plan_id: String,
    part_key: String,
    feedback: String,
) -> Result<Plan, String> {
    state.request_part_revision(&plan_id, &part_key, &feedback, sink(&app))
}

#[tauri::command]
pub async fn get_part_diff(app: AppHandle, plan_id: String, part_key: String) -> Result<String, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().get_part_diff(&plan_id, &part_key)).await
}

#[tauri::command]
pub fn list_pending_questions(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<Vec<PendingQuestion>, String> {
    state.list_pending_questions(project_id.as_deref())
}

#[tauri::command]
pub async fn answer_clarification(
    app: AppHandle,
    question_id: String,
    answers: Vec<ClarificationAnswerInput>,
    skip: bool,
) -> Result<Option<Plan>, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let event_sink = sink(&app);
    blocking(move || {
        app2.state::<AppState>()
            .answer_clarification(&question_id, &answers, skip, "ui", event_sink)
    })
    .await
}

#[tauri::command]
pub async fn send_test_notification(app: AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().send_test_notification()).await
}

/// Background poller that checks `ntfy` for phone replies whenever `notify.enabled`
/// is on AND there is an open question or `review_pending` part.
pub fn spawn_ntfy_reply_poller(app: AppHandle) {
    use tauri::Manager;
    std::thread::spawn(move || {
        let mut seen = HashSet::new();
        let mut since_unix = chrono::Utc::now().timestamp().saturating_sub(5);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(4));
            let state = app.state::<AppState>();
            let event_sink = sink(&app);
            if let Ok(applied) = state.poll_ntfy_replies_once(since_unix, &mut seen, event_sink) {
                if applied > 0 {
                    since_unix = chrono::Utc::now().timestamp().saturating_sub(2);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Memory & Q&A
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn search_memory(
    state: State<'_, AppState>,
    query: String,
    project_hint: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>, String> {
    state.with_store(|s| {
        s.search_cross_project(&query, project_hint.as_deref(), limit.unwrap_or(20))
            .map_err(err)
    })
}

#[tauri::command]
pub fn record_decision(state: State<'_, AppState>, input: NewDecision) -> Result<Decision, String> {
    state.with_store(|s| s.record_decision(input).map_err(err))
}

#[tauri::command]
pub fn record_term(state: State<'_, AppState>, input: NewTerm) -> Result<GlossaryTerm, String> {
    state.with_store(|s| s.upsert_term(input).map_err(err))
}

#[tauri::command]
pub fn list_decisions(state: State<'_, AppState>, project_id: Option<String>) -> Result<Vec<Decision>, String> {
    state.with_store(|s| match project_id {
        Some(p) => s.list_decisions(&p).map_err(err),
        None => s.list_all_decisions().map_err(err),
    })
}

#[tauri::command]
pub fn list_terms(state: State<'_, AppState>, project_id: Option<String>) -> Result<Vec<GlossaryTerm>, String> {
    state.with_store(|s| match project_id {
        Some(p) => s.list_terms(&p).map_err(err),
        None => s.list_all_terms().map_err(err),
    })
}

// ---------------------------------------------------------------------------
// Daihon & context graph
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_daihon_snapshot(app: AppHandle, project_root: String) -> Result<DaihonSnapshot, String> {
    use tauri::Manager;
    let binary = app.state::<AppState>().settings()?.daihon_binary;
    let root = kantoku_core::normalize_dir_path(&project_root).unwrap_or_else(|| PathBuf::from(&project_root));
    blocking(move || DaihonClient::new(root).with_binary(binary).snapshot().map_err(err)).await
}

#[tauri::command]
pub async fn run_daihon_watch(
    app: AppHandle,
    project_root: String,
    scenario: Option<String>,
) -> Result<WatchOutcome, String> {
    use tauri::Manager;
    let state = app.state::<AppState>();
    let settings = state.settings()?;
    let memory = state.memory.clone();
    let binary = settings.daihon_binary;
    let mut watch_env = Vec::new();
    let notify_on = settings.notify.enabled && settings.notify.on_daihon_pass;
    if notify_on {
        if let Some(topic) = settings.notify.resolve_topic(&system_env) {
            watch_env.push((DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
        }
    }
    let root = kantoku_core::normalize_dir_path(&project_root).unwrap_or_else(|| PathBuf::from(&project_root));
    let root_for_reconcile = root.clone();
    let binary_for_snap = binary.clone();
    let watch_started_at = chrono::Utc::now().to_rfc3339();
    let outcome = blocking(move || {
        DaihonClient::new(root)
            .with_binary(binary)
            .watch(&WatchOptions {
                scenario,
                dry_run_notify: !notify_on,
                env: watch_env,
            })
            .map_err(err)
    })
    .await?;

    // Reconcile active plan capabilities for any project matching `project_root`.
    let event_sink = sink(&app);
    let root_norm = root_for_reconcile.clone();
    let snap = blocking(move || {
        Ok(DaihonClient::new(root_for_reconcile)
            .with_binary(binary_for_snap)
            .snapshot()
            .ok())
    })
    .await;
    if let Ok(Some(fresh)) = snap {
        let now = chrono::Utc::now().to_rfc3339();
        let updated_plans: Vec<Plan> = memory
            .lock()
            .ok()
            .map(|s| {
                let mut changed = Vec::new();
                if let Ok(projects) = s.list_projects() {
                    for proj in projects {
                        let matches_root = proj
                            .root_path
                            .as_deref()
                            .and_then(kantoku_core::normalize_dir_path)
                            .map(|p| p == root_norm)
                            .unwrap_or(false);
                        if !matches_root {
                            continue;
                        }
                        if let Ok(plans) = s.list_plans(&proj.id) {
                            if let Some(p) = plans.into_iter().rev().find(|p| p.status != "superseded") {
                                let mut d = PlanDetails::from_plan(&p);
                                if d.capabilities.is_empty() {
                                    continue;
                                }
                                let target_sid =
                                    d.daihon_scenario_id.clone().or_else(|| d.target_scenario_id.clone());
                                kantoku_core::orchestrator::capabilities::recompute_capability_statuses(
                                    &mut d.capabilities,
                                    &d.parts,
                                    Some(&fresh),
                                    target_sid.as_deref(),
                                    &now,
                                    Some(watch_started_at.as_str()),
                                );
                                if s.set_plan_details(&p.id, &d.to_json()).is_ok() {
                                    if let Ok(fresh_plan) = s.get_plan(&p.id) {
                                        changed.push(fresh_plan);
                                    }
                                }
                            }
                        }
                    }
                }
                changed
            })
            .unwrap_or_default();
        for p in updated_plans {
            event_sink.emit(&OrchestratorEvent::PlanUpdated { plan: p });
        }
    }
    Ok(outcome)
}

#[tauri::command]
pub fn ensure_daihon_watch(app: AppHandle, state: State<'_, AppState>, project_id: String) -> Result<bool, String> {
    state.ensure_daihon_watch(&project_id, sink(&app))
}

#[tauri::command]
pub fn get_context_graph(state: State<'_, AppState>, filter: Option<GraphFilter>) -> Result<ContextGraph, String> {
    state.with_store(|s| {
        let (snapshots, _failed) =
            graph::load_project_snapshots(s, kantoku_core::daihon::SnapshotMode::FilesOnly).map_err(err)?;
        let g = graph::build_context_graph(s, &snapshots).map_err(err)?;
        Ok(match filter {
            Some(f) => g.apply(&f),
            None => g,
        })
    })
}

// ---------------------------------------------------------------------------
// Behind-the-scenes runtime log
// ---------------------------------------------------------------------------

/// Latest runtime log entries (oldest first, at most 200).
#[tauri::command]
pub fn get_runtime_logs(state: State<'_, AppState>) -> Vec<RuntimeLogEntry> {
    state.get_runtime_logs()
}

#[tauri::command]
pub fn clear_runtime_logs(state: State<'_, AppState>) {
    state.clear_runtime_logs()
}

#[tauri::command]
pub fn get_active_agents(state: State<'_, AppState>) -> Vec<ActiveAgent> {
    state.all_active_agents()
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<SettingsView, String> {
    Ok(state.settings()?.view())
}

#[tauri::command]
pub fn update_settings(state: State<'_, AppState>, patch: serde_json::Value) -> Result<SettingsView, String> {
    state.update_settings(&patch)
}

#[tauri::command]
pub async fn list_available_models(app: AppHandle) -> Result<ModelCatalog, String> {
    use tauri::Manager;
    let settings = app.state::<AppState>().settings()?;
    blocking(move || Ok(models::discover_catalog(&settings))).await
}

#[tauri::command]
pub fn get_daemon_status(state: State<'_, AppState>) -> Result<DaemonStatus, String> {
    state.daemon_status()
}

#[tauri::command]
pub async fn install_daemon(app: AppHandle) -> Result<DaemonStatus, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().install_daemon()).await
}

#[tauri::command]
pub async fn uninstall_daemon(app: AppHandle) -> Result<DaemonStatus, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().uninstall_daemon()).await
}

#[tauri::command]
pub async fn start_daemon(app: AppHandle) -> Result<DaemonStatus, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().start_daemon()).await
}

#[tauri::command]
pub async fn stop_daemon(app: AppHandle) -> Result<DaemonStatus, String> {
    use tauri::Manager;
    let app2 = app.clone();
    blocking(move || app2.state::<AppState>().stop_daemon()).await
}
