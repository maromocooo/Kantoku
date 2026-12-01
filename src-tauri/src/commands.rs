//! Tauri IPC commands. Each command is a thin wrapper over [`AppState`],
//! whose methods hold the behaviour so it is testable without a window.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::active_agents::{ActiveAgent, ActiveAgentRegistry};
use crate::daemon::{self, DaemonClient, DaemonStatus};
use crate::daihon::{DaihonClient, DaihonSnapshot, WatchOptions, WatchOutcome};
use crate::graph::{self, ContextGraph, GraphFilter};
use crate::llm::{build_brain_with_logger, OverseerBrain};
use crate::memory::{
    Decision, GlossaryTerm, MemoryStore, Message, NewDecision, NewTerm, Plan, Project, SearchHit, Session,
    WorkerRun,
};
use crate::models::{self, ModelCatalog};
use crate::notify::{parse_ntfy_reply, NtfyClient, NtfyMessage, NtfyReplyCommand};
use crate::orchestrator::{
    clarify, CapabilityItem, ChatResponse, ClarificationAnswerInput, ExecutionStrategy, Intent, InvestigationRequest,
    NullSink, Orchestrator, OrchestratorConfig, OrchestratorEvent, OverseerContext, PartDecisionSignal, PartStatus,
    PendingQuestion, PlanDetails, ProgressSink, RunOutcome,
};
use crate::runtime_log::{RuntimeLogBuffer, RuntimeLogEntry, RuntimeLogger};
use crate::settings::{system_env, ExecutionMode, KantokuSettings, SettingsView, DAIHON_NTFY_TOPIC_ENV};
use crate::workers::WorkerSet;

/// Event name the UI listens to for orchestration progress.
pub const ORCHESTRATOR_EVENT: &str = "kantoku://orchestrator";

pub struct AppState {
    pub memory: Arc<Mutex<MemoryStore>>,
    /// Path of the SQLite file when file-backed (used to launch `--daemon`).
    pub db_path: Option<PathBuf>,
    /// Directory for context dumps, daemon socket and other orchestrator state.
    pub state_dir: PathBuf,
    running: Arc<Mutex<HashSet<String>>>,
    /// Latest behind-the-scenes process activity (see [`crate::runtime_log`]).
    pub runtime_logs: Arc<RuntimeLogBuffer>,
    /// Live registry of agents/sub-processes running inside this process.
    pub active_agents: Arc<ActiveAgentRegistry>,
    /// Latest live active agents reported by `kantoku --daemon`.
    pub daemon_active_agents: Arc<Mutex<Vec<ActiveAgent>>>,
    /// Project roots currently running an automatic background `daihon watch`.
    watching_roots: Arc<Mutex<HashSet<String>>>,
    /// Shared wakeup signal for parallel-parts human checkpoints.
    pub part_signal: Arc<PartDecisionSignal>,
    brain_override: Option<Arc<dyn OverseerBrain>>,
    workers_override: Option<WorkerSet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStarted {
    pub plan_id: String,
    pub started: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRunState {
    pub plan_id: String,
    pub status: String,
    pub running: bool,
    /// `"in_app"`, `"daemon"` or `"idle"`.
    pub runner_mode: String,
    pub can_resume: bool,
    pub completed_steps: usize,
    pub total_steps: usize,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl AppState {
    pub fn new(memory: MemoryStore, state_dir: impl Into<PathBuf>) -> Self {
        Self::new_with_mode(memory, state_dir, "in_app")
    }

    pub fn new_with_mode(
        memory: MemoryStore,
        state_dir: impl Into<PathBuf>,
        runner_mode: impl Into<String>,
    ) -> Self {
        Self {
            memory: Arc::new(Mutex::new(memory)),
            db_path: None,
            state_dir: state_dir.into(),
            running: Arc::new(Mutex::new(HashSet::new())),
            runtime_logs: Arc::new(RuntimeLogBuffer::default()),
            active_agents: Arc::new(ActiveAgentRegistry::new(runner_mode)),
            daemon_active_agents: Arc::new(Mutex::new(Vec::new())),
            watching_roots: Arc::new(Mutex::new(HashSet::new())),
            part_signal: Arc::new(PartDecisionSignal::new()),
            brain_override: None,
            workers_override: None,
        }
    }

    pub fn with_db_path(mut self, db_path: impl Into<PathBuf>) -> Self {
        self.db_path = Some(db_path.into());
        self
    }

    /// Replace the brain / workers built from settings (tests, demos).
    pub fn with_overrides(mut self, brain: Option<Arc<dyn OverseerBrain>>, workers: Option<WorkerSet>) -> Self {
        self.brain_override = brain;
        self.workers_override = workers;
        self
    }

    pub fn with_store<T>(&self, f: impl FnOnce(&MemoryStore) -> Result<T, String>) -> Result<T, String> {
        let guard = self.memory.lock().map_err(|_| "memory store lock poisoned".to_string())?;
        f(&guard)
    }

    pub fn settings(&self) -> Result<KantokuSettings, String> {
        self.with_store(|s| KantokuSettings::load(s).map_err(err))
    }

    /// Logger that stores entries in [`Self::runtime_logs`] and forwards each
    /// one to `sink` as [`OrchestratorEvent::RuntimeLog`].
    pub fn runtime_logger(&self, sink: Arc<dyn ProgressSink>) -> RuntimeLogger {
        RuntimeLogger::new(self.runtime_logs.clone()).with_listener(Arc::new(move |entry: &RuntimeLogEntry| {
            sink.emit(&OrchestratorEvent::RuntimeLog { entry: entry.clone() })
        }))
    }

    pub fn get_runtime_logs(&self) -> Vec<RuntimeLogEntry> {
        self.runtime_logs.list()
    }

    pub fn clear_runtime_logs(&self) {
        self.runtime_logs.clear();
    }

    /// Snapshot of all live agents running under Kantoku (in-app + background daemon).
    pub fn all_active_agents(&self) -> Vec<ActiveAgent> {
        let mut out = self.active_agents.list();
        let daemon_list = if daemon::socket_path(&self.state_dir).exists() {
            match DaemonClient::new(&self.state_dir).list_active_agents() {
                Ok(list) => {
                    if let Ok(mut g) = self.daemon_active_agents.lock() {
                        *g = list.clone();
                    }
                    list
                }
                Err(_) => self
                    .daemon_active_agents
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default(),
            }
        } else {
            if let Ok(mut g) = self.daemon_active_agents.lock() {
                g.clear();
            }
            Vec::new()
        };
        out.extend(daemon_list);
        out
    }

    pub fn orchestrator(&self, sink: Arc<dyn ProgressSink>) -> Result<Orchestrator, String> {
        let settings = self.settings()?;
        let logger = self.runtime_logger(sink.clone());
        let brain = match &self.brain_override {
            Some(b) => b.clone(),
            None => build_brain_with_logger(&settings, &system_env, logger.clone()).map_err(|e| {
                logger.error("overseer", format!("俯瞰エージェントを準備できません: {e}"));
                err(e)
            })?,
        };
        let workers = self
            .workers_override
            .clone()
            .unwrap_or_else(|| WorkerSet::from_settings(&settings.workers));
        let extra_agents = self
            .daemon_active_agents
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        Ok(Orchestrator::new(
            self.memory.clone(),
            brain,
            workers,
            OrchestratorConfig::from_settings(&settings, &self.state_dir),
        )
        .with_sink(sink)
        .with_runtime_logger(logger)
        .with_active_agents(self.active_agents.clone())
        .with_extra_active_agents(extra_agents)
        .with_part_signal(self.part_signal.clone()))
    }

    // -- projects -------------------------------------------------------

    pub fn create_project(
        &self,
        name: &str,
        root_path: Option<&str>,
        description: Option<&str>,
    ) -> Result<Project, String> {
        let normalized = match root_path {
            Some(raw) if !raw.trim().is_empty() => {
                let p = crate::normalize_dir_path(raw)
                    .ok_or_else(|| format!("作業ディレクトリが存在しません: {raw}"))?;
                Some(p.to_string_lossy().into_owned())
            }
            _ => None,
        };
        self.with_store(|s| s.upsert_project(name, normalized.as_deref(), description).map_err(err))
    }

    pub fn select_project(&self, project_id: &str) -> Result<Project, String> {
        self.with_store(|s| {
            let p = s.get_project(project_id).map_err(err)?;
            let mut settings = KantokuSettings::load(s).map_err(err)?;
            settings.current_project_id = Some(p.id.clone());
            settings.save(s).map_err(err)?;
            Ok(p)
        })
    }

    // -- chat -----------------------------------------------------------

    /// Send a chat message to the overseer. An approval message also starts
    /// the autonomous run in the background.
    pub fn send_message(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        content: &str,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<ChatResponse, String> {
        let orch = self.orchestrator(sink.clone())?;
        let resp = orch.handle_message(project_id, session_id, content).map_err(|e| {
            self.runtime_logger(sink.clone())
                .error("orchestrator", format!("メッセージの処理に失敗しました: {e}"));
            err(e)
        })?;
        if resp.intent == Intent::ApprovePlan {
            if let Some(plan) = &resp.plan {
                self.spawn_run(&plan.id, sink.clone())?;
            }
        }
        if let Some(inv) = resp.investigation.clone() {
            self.spawn_investigation(inv, sink)?;
        }
        Ok(resp)
    }

    /// Spawn a background single-shot investigation subagent inside this process.
    pub fn spawn_investigation_local(
        &self,
        req: InvestigationRequest,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(), String> {
        let orch = self.orchestrator(sink.clone())?;
        let logger = self.runtime_logger(sink.clone());
        let store = self.memory.clone();
        std::thread::spawn(move || {
            if let Err(e) = orch.run_investigation(&req) {
                let msg = format!("⚠️ 裏調査サブエージェントの実行に失敗しました: {e}");
                logger.error(&format!("subagent:{}", req.worker), &msg);
                if let Ok(guard) = store.lock() {
                    if let Ok(m) = guard.append_message_kind(&req.session_id, "assistant", "chat", &msg) {
                        sink.emit(&OrchestratorEvent::MessageAdded { message: m });
                    }
                }
            }
        });
        Ok(())
    }

    /// Launch a background investigation subagent in the daemon (when in daemon
    /// mode and available) or in-app.
    pub fn spawn_investigation(
        &self,
        req: InvestigationRequest,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<(), String> {
        let mode = self.settings()?.execution_mode;
        if mode == ExecutionMode::Daemon && self.workers_override.is_none() {
            let client = DaemonClient::new(&self.state_dir);
            if client.ping().is_err() {
                let bin = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
                let db = self.db_path.clone().unwrap_or_else(daemon::default_db_path);
                daemon::start_daemon(&bin, &db, &self.state_dir, mode)?;
            }
            return client.start_investigation(req);
        }
        self.spawn_investigation_local(req, sink)
    }

    pub fn approve_plan(&self, plan_id: &str, auto_run: bool, sink: Arc<dyn ProgressSink>) -> Result<Plan, String> {
        let plan = self.orchestrator(sink.clone())?.approve_plan(plan_id).map_err(err)?;
        if auto_run {
            self.spawn_run(plan_id, sink)?;
        }
        Ok(plan)
    }

    pub fn update_plan_options(
        &self,
        plan_id: &str,
        execution_strategy: Option<ExecutionStrategy>,
        max_parallel_workers: Option<usize>,
        require_part_approval: Option<bool>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        self.orchestrator(sink)?
            .update_plan_options(plan_id, execution_strategy, max_parallel_workers, require_part_approval)
            .map_err(err)
    }

    pub fn approve_part(
        &self,
        plan_id: &str,
        part_key: &str,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        let plan = self.orchestrator(sink)?.approve_part(plan_id, part_key).map_err(err)?;
        // Also nudge a running background daemon so it wakes immediately.
        if daemon::socket_path(&self.state_dir).exists() {
            let _ = DaemonClient::new(&self.state_dir).notify_part_decision(plan_id, part_key);
        }
        Ok(plan)
    }

    pub fn request_part_revision(
        &self,
        plan_id: &str,
        part_key: &str,
        feedback: &str,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        let plan = self
            .orchestrator(sink)?
            .request_part_revision(plan_id, part_key, feedback)
            .map_err(err)?;
        if daemon::socket_path(&self.state_dir).exists() {
            let _ = DaemonClient::new(&self.state_dir).notify_part_decision(plan_id, part_key);
        }
        Ok(plan)
    }

    pub fn get_part_diff(&self, plan_id: &str, part_key: &str) -> Result<String, String> {
        self.orchestrator(Arc::new(NullSink))?
            .get_part_diff(plan_id, part_key)
            .map_err(err)
    }

    pub fn mark_manual_capability(
        &self,
        plan_id: &str,
        daihon_check_id: &str,
        passed: bool,
        reason: Option<&str>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        self.orchestrator(sink)?
            .mark_manual_capability(plan_id, daihon_check_id, passed, reason)
            .map_err(err)
    }

    pub fn mark_daihon_check(
        &self,
        project_id: &str,
        scenario_id: &str,
        check_id: &str,
        passed: bool,
        reason: Option<&str>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<DaihonSnapshot, String> {
        self.orchestrator(sink)?
            .mark_daihon_check(project_id, scenario_id, check_id, passed, reason)
            .map_err(err)
    }

    pub fn generate_manual_guide(
        &self,
        plan_id: &str,
        daihon_check_id: &str,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        self.orchestrator(sink)?
            .generate_manual_guide(plan_id, daihon_check_id)
            .map_err(err)
    }

    pub fn list_pending_questions(&self, project_id: Option<&str>) -> Result<Vec<PendingQuestion>, String> {
        self.with_store(|s| clarify::list_open_questions(s, project_id).map_err(err))
    }

    pub fn answer_clarification(
        &self,
        question_id: &str,
        answers: &[ClarificationAnswerInput],
        skip: bool,
        answered_via: &str,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Option<Plan>, String> {
        let (plan, _) = self
            .orchestrator(sink)?
            .resolve_pending_question(question_id, answers, skip, answered_via)
            .map_err(err)?;
        if daemon::socket_path(&self.state_dir).exists() {
            let _ = DaemonClient::new(&self.state_dir).notify_part_decision("", question_id);
        }
        Ok(plan)
    }

    pub fn send_test_notification(&self) -> Result<String, String> {
        let settings = self.settings()?;
        let client = NtfyClient::configured_with_env(&settings.notify, &system_env).ok_or_else(|| {
            "ntfy のトピックが未設定です。設定画面でトピック名を入力するか、環境変数 DAIHON_NTFY_TOPIC を設定してください。".to_string()
        })?;
        client.send_test()
    }

    /// True when any open clarification/blocker question OR any `review_pending`
    /// part exists across projects (so the `ntfy` poller stays idle with zero
    /// network traffic otherwise).
    pub fn has_pending_human_action(&self) -> bool {
        let Ok(open_q) = self.list_pending_questions(None) else {
            return false;
        };
        if !open_q.is_empty() {
            return true;
        }
        self.with_store(|s| {
            let projects = s.list_projects().map_err(err)?;
            for p in projects {
                for plan in s.list_plans(&p.id).map_err(err)? {
                    if plan.status == "executing"
                        && PlanDetails::from_plan(&plan)
                            .parts
                            .iter()
                            .any(|pt| pt.status == PartStatus::ReviewPending)
                    {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })
        .unwrap_or(false)
    }

    /// Apply one inbound `ntfy` phone reply to open questions or `review_pending` parts.
    pub fn apply_ntfy_reply(&self, msg: &NtfyMessage, sink: Arc<dyn ProgressSink>) -> Result<bool, String> {
        let Some(cmd) = parse_ntfy_reply(&msg.message) else {
            return Ok(false);
        };
        let logger = self.runtime_logger(sink.clone());
        match cmd {
            NtfyReplyCommand::QuestionRecommended { question_id } => {
                let open = self.list_pending_questions(None)?;
                let target = question_id
                    .as_deref()
                    .and_then(|id| open.iter().find(|q| q.id == id))
                    .or_else(|| open.last());
                if let Some(q) = target {
                    let ans = clarify::recommended_answers(q);
                    logger.info("notify", format!("ntfy からおすすめ回答を受信（{}）", q.id));
                    let _ = self.answer_clarification(&q.id, &ans, false, "ntfy", sink)?;
                    return Ok(true);
                }
            }
            NtfyReplyCommand::QuestionSkip { question_id } => {
                let open = self.list_pending_questions(None)?;
                let target = question_id
                    .as_deref()
                    .and_then(|id| open.iter().find(|q| q.id == id))
                    .or_else(|| open.last());
                if let Some(q) = target {
                    logger.info("notify", format!("ntfy から質問スキップを受信（{}）", q.id));
                    let _ = self.answer_clarification(&q.id, &[], true, "ntfy", sink)?;
                    return Ok(true);
                }
            }
            NtfyReplyCommand::QuestionAnswer { question_id, answer } => {
                let open = self.list_pending_questions(None)?;
                let target = question_id
                    .as_deref()
                    .and_then(|id| open.iter().find(|q| q.id == id))
                    .or_else(|| open.last());
                if let Some(q) = target {
                    let parsed = clarify::parse_freeform_answers(q, &answer);
                    logger.info("notify", format!("ntfy から質問への回答を受信（{}）: {}", q.id, answer));
                    let _ = self.answer_clarification(&q.id, &parsed, false, "ntfy", sink)?;
                    return Ok(true);
                }
            }
            NtfyReplyCommand::PartApprove { plan_prefix, part_key } => {
                let target = self.find_review_pending_part(plan_prefix.as_deref(), part_key.as_deref())?;
                if let Some((plan_id, key)) = target {
                    logger.info("notify", format!("ntfy からパーツ承認を受信（{key}）"));
                    let _ = self.approve_part(&plan_id, &key, sink)?;
                    return Ok(true);
                }
            }
            NtfyReplyCommand::PartRevise {
                plan_prefix,
                part_key,
                feedback,
            } => {
                let target = self.find_review_pending_part(Some(&plan_prefix), Some(&part_key))?;
                if let Some((plan_id, key)) = target {
                    logger.info("notify", format!("ntfy からパーツ修正指示を受信（{key}）: {feedback}"));
                    let _ = self.request_part_revision(&plan_id, &key, &feedback, sink)?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn find_review_pending_part(
        &self,
        plan_prefix: Option<&str>,
        part_key: Option<&str>,
    ) -> Result<Option<(String, String)>, String> {
        self.with_store(|s| {
            let mut matches = Vec::new();
            for p in s.list_projects().map_err(err)? {
                for plan in s.list_plans(&p.id).map_err(err)? {
                    if plan.status != "executing" {
                        continue;
                    }
                    if let Some(pre) = plan_prefix {
                        if !plan.id.starts_with(pre) {
                            continue;
                        }
                    }
                    for pt in PlanDetails::from_plan(&plan).parts {
                        if pt.status == PartStatus::ReviewPending
                            && part_key.map_or(true, |k| pt.part_key == k)
                        {
                            matches.push((plan.id.clone(), pt.part_key));
                        }
                    }
                }
            }
            Ok(matches.pop())
        })
    }

    /// Single poll tick of `ntfy` replies (returns count of applied replies).
    pub fn poll_ntfy_replies_once(
        &self,
        since_unix: i64,
        seen_ids: &mut HashSet<String>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<usize, String> {
        let settings = self.settings()?;
        let Some(client) = NtfyClient::from_settings(&settings.notify) else {
            return Ok(0);
        };
        if !self.has_pending_human_action() {
            return Ok(0);
        }
        let replies = client.poll_replies(since_unix, seen_ids)?;
        let mut applied = 0usize;
        for msg in replies {
            if self.apply_ntfy_reply(&msg, sink.clone())? {
                applied += 1;
            }
        }
        Ok(applied)
    }

    /// Run synchronously (used by tests and the headless CLI).
    pub fn run_plan_blocking(&self, plan_id: &str, sink: Arc<dyn ProgressSink>) -> Result<RunOutcome, String> {
        self.orchestrator(sink)?.run_plan(plan_id).map_err(err)
    }

    /// Start the autonomous run inside this process on a background thread.
    pub fn spawn_run_local(&self, plan_id: &str, sink: Arc<dyn ProgressSink>) -> Result<RunStarted, String> {
        {
            let mut running = self.running.lock().map_err(|_| "lock poisoned".to_string())?;
            if !running.insert(plan_id.to_string()) {
                return Ok(RunStarted {
                    plan_id: plan_id.into(),
                    started: false,
                    message: "このプランは既に実行中です".into(),
                });
            }
        }
        let orch = match self.orchestrator(sink.clone()) {
            Ok(o) => o,
            Err(e) => {
                self.running.lock().map_err(|_| "lock poisoned".to_string())?.remove(plan_id);
                return Err(e);
            }
        };
        let running = self.running.clone();
        let logger = self.runtime_logger(sink.clone());
        let id = plan_id.to_string();
        std::thread::spawn(move || {
            if let Err(e) = orch.run_plan(&id) {
                logger.error("orchestrator", format!("自律実行が停止しました: {e}"));
                sink.emit(&OrchestratorEvent::PlanFailed {
                    plan_id: id.clone(),
                    reason: e.to_string(),
                });
            }
            if let Ok(mut r) = running.lock() {
                r.remove(&id);
            }
        });
        Ok(RunStarted {
            plan_id: plan_id.into(),
            started: true,
            message: "自律実行を開始しました".into(),
        })
    }

    /// Start the autonomous run according to `execution_mode`: in-app thread
    /// (default) or the background `kantoku --daemon` service.
    pub fn spawn_run(&self, plan_id: &str, sink: Arc<dyn ProgressSink>) -> Result<RunStarted, String> {
        let mode = self.settings()?.execution_mode;
        if mode == ExecutionMode::Daemon {
            let client = DaemonClient::new(&self.state_dir);
            if client.ping().is_err() {
                // Auto-start the background daemon when daemon mode is selected.
                let bin = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
                let db = self.db_path.clone().unwrap_or_else(daemon::default_db_path);
                daemon::start_daemon(&bin, &db, &self.state_dir, mode)?;
            }
            let mut started = client.start_plan(plan_id)?;
            if started.started {
                started.message = "バックグラウンドデーモンで自律実行を開始しました".into();
            }
            return Ok(started);
        }
        self.spawn_run_local(plan_id, sink)
    }

    pub fn is_running(&self, plan_id: &str) -> bool {
        self.running.lock().map(|r| r.contains(plan_id)).unwrap_or(false)
    }

    pub fn running_plans(&self) -> Vec<String> {
        self.running
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn plan_run_state(&self, plan_id: &str) -> Result<PlanRunState, String> {
        let plan = self.with_store(|s| s.get_plan(plan_id).map_err(err))?;
        let completed_steps = plan.steps.iter().filter(|s| s.status == "completed").count();
        let total_steps = plan.steps.len();
        let (running, runner_mode) = if self.is_running(plan_id) {
            (true, "in_app".to_string())
        } else if DaemonClient::new(&self.state_dir)
            .ping()
            .map(|(_, plans)| plans.iter().any(|id| id == plan_id))
            .unwrap_or(false)
        {
            (true, "daemon".to_string())
        } else {
            (false, "idle".to_string())
        };
        let resumable_status = matches!(
            plan.status.as_str(),
            "approved" | "executing" | "verifying" | "failed" | "needs_attention"
        );
        Ok(PlanRunState {
            plan_id: plan.id,
            status: plan.status,
            running,
            runner_mode,
            can_resume: !running && resumable_status,
            completed_steps,
            total_steps,
        })
    }

    pub fn daemon_status(&self) -> Result<DaemonStatus, String> {
        let mode = self.settings()?.execution_mode;
        Ok(daemon::inspect_status(&self.state_dir, mode))
    }

    fn daemon_paths(&self) -> Result<(PathBuf, PathBuf, ExecutionMode), String> {
        let bin = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let db = self.db_path.clone().unwrap_or_else(daemon::default_db_path);
        let mode = self.settings()?.execution_mode;
        Ok((bin, db, mode))
    }

    pub fn install_daemon(&self) -> Result<DaemonStatus, String> {
        let (bin, db, mode) = self.daemon_paths()?;
        daemon::install_daemon(&bin, &db, &self.state_dir, mode)
    }

    pub fn uninstall_daemon(&self) -> Result<DaemonStatus, String> {
        let mode = self.settings()?.execution_mode;
        daemon::uninstall_daemon(&self.state_dir, mode)
    }

    pub fn start_daemon(&self) -> Result<DaemonStatus, String> {
        let (bin, db, mode) = self.daemon_paths()?;
        daemon::start_daemon(&bin, &db, &self.state_dir, mode)
    }

    pub fn stop_daemon(&self) -> Result<DaemonStatus, String> {
        let mode = self.settings()?.execution_mode;
        daemon::stop_daemon(&self.state_dir, mode)
    }

    /// If the project has any stale or unchecked (`pending` / edited) Daihon
    /// scenarios, automatically trigger a single deduplicated background
    /// `daihon watch` so scenarios stay synced without manual button clicks.
    pub fn ensure_daihon_watch(&self, project_id: &str, sink: Arc<dyn ProgressSink>) -> Result<bool, String> {
        let project = self.with_store(|s| s.get_project(project_id).map_err(err))?;
        let Some(raw_root) = project.root_path.as_deref() else {
            return Ok(false);
        };
        let Some(root) = crate::normalize_dir_path(raw_root) else {
            return Ok(false);
        };
        let settings = self.settings()?;
        let snap = match DaihonClient::new(&root)
            .with_binary(&settings.daihon_binary)
            .with_mode(crate::daihon::SnapshotMode::FilesOnly)
            .snapshot()
        {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        if snap.stale_scenarios.is_empty() {
            return Ok(false);
        }
        let root_key = root.to_string_lossy().into_owned();
        {
            let mut watching = self.watching_roots.lock().map_err(|_| "lock poisoned".to_string())?;
            if !watching.insert(root_key.clone()) {
                return Ok(false);
            }
        }
        let target_scenario = (snap.stale_scenarios.len() == 1).then(|| snap.stale_scenarios[0].clone());
        let watching_roots = self.watching_roots.clone();
        let active_agents = self.active_agents.clone();
        let logger = self.runtime_logger(sink.clone());
        let binary = settings.daihon_binary;
        let timeout = std::time::Duration::from_secs(settings.workers.timeout_secs.max(60));
        let notify_on = settings.notify.enabled && settings.notify.on_daihon_pass;
        let mut watch_env = Vec::new();
        if notify_on {
            if let Some(topic) = settings.notify.resolve_topic(&system_env) {
                watch_env.push((crate::settings::DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
            }
        }
        let proj_id = project.id.clone();
        let proj_name = project.name.clone();
        let memory_for_bg = self.memory.clone();
        std::thread::spawn(move || {
            let _guard = active_agents.register(crate::active_agents::ActiveAgentSpec {
                role: crate::active_agents::AgentRole::Daihon,
                agent: "daihon".into(),
                log_source: "daihon".into(),
                project_id: Some(proj_id.clone()),
                project_name: Some(proj_name),
                task: format!(
                    "更新済みシナリオを自動見張り中{}",
                    target_scenario.as_deref().map(|s| format!("（{s}）")).unwrap_or_default()
                ),
            });
            logger.info(
                "daihon",
                format!(
                    "未検証・更新済みシナリオを検知したため自動で daihon watch を実行します{}",
                    target_scenario.as_deref().map(|s| format!("（対象: {s}）")).unwrap_or_default()
                ),
            );
            let client = DaihonClient::new(&root)
                .with_binary(&binary)
                .with_timeouts(std::time::Duration::from_secs(20), timeout);
            let watch_started_at = chrono::Utc::now().to_rfc3339();
            let started = std::time::Instant::now();
            let logger_cb = logger.clone();
            let outcome = client.watch_with_progress(
                &WatchOptions {
                    scenario: target_scenario,
                    dry_run_notify: !notify_on,
                    env: watch_env,
                },
                &mut |p| match p {
                    crate::process::ProcessProgress::Heartbeat { elapsed } => {
                        logger_cb.log(
                            crate::runtime_log::LogLevel::Info,
                            "daihon",
                            format!("自動 daihon watch 実行中…（{} 経過）", crate::runtime_log::secs(elapsed)),
                            Some(elapsed),
                        );
                    }
                    crate::process::ProcessProgress::Stdout { line, elapsed } => {
                        if !line.trim().is_empty() {
                            logger_cb.log(
                                crate::runtime_log::LogLevel::Info,
                                "daihon",
                                line.trim(),
                                Some(elapsed),
                            );
                        }
                    }
                    crate::process::ProcessProgress::Stderr { line, elapsed } => {
                        if !line.trim().is_empty() {
                            logger_cb.log(
                                crate::runtime_log::LogLevel::Info,
                                "daihon",
                                format!("stderr: {}", line.trim()),
                                Some(elapsed),
                            );
                        }
                    }
                },
            );
            let watch_ok = outcome.is_ok();
            let took = started.elapsed();
            match outcome {
                Ok(o) => logger.log(
                    if o.exit_code == Some(0) {
                        crate::runtime_log::LogLevel::Info
                    } else {
                        crate::runtime_log::LogLevel::Warn
                    },
                    "daihon",
                    format!(
                        "自動 daihon watch 完了: exit {:?}（{}）",
                        o.exit_code,
                        crate::runtime_log::secs(took)
                    ),
                    Some(took),
                ),
                Err(e) => logger.log(
                    crate::runtime_log::LogLevel::Error,
                    "daihon",
                    format!("自動 daihon watch エラー: {e}"),
                    Some(took),
                ),
            };
            if let Ok(fresh) = client.snapshot() {
                let brief = crate::orchestrator::brief_from_snapshot(&fresh);
                sink.emit(&OrchestratorEvent::DaihonChecked {
                    plan_id: String::new(),
                    headline: brief.headline(),
                    drift_warnings: fresh.drift_warnings.len(),
                });
                // Reconcile the project's active plan capabilities against the fresh Daihon snapshot.
                let now = chrono::Utc::now().to_rfc3339();
                let updated_plan = memory_for_bg.lock().ok().and_then(|s| {
                    let p = s
                        .list_plans(&proj_id)
                        .ok()?
                        .into_iter()
                        .rev()
                        .find(|p| p.status != "superseded")?;
                    let mut d = PlanDetails::from_plan(&p);
                    if d.capabilities.is_empty() {
                        return None;
                    }
                    let target_sid = d.daihon_scenario_id.clone().or_else(|| d.target_scenario_id.clone());
                    crate::orchestrator::capabilities::recompute_capability_statuses(
                        &mut d.capabilities,
                        &d.parts,
                        Some(&fresh),
                        target_sid.as_deref(),
                        &now,
                        watch_ok.then_some(watch_started_at.as_str()),
                    );
                    s.set_plan_details(&p.id, &d.to_json()).ok()?;
                    s.get_plan(&p.id).ok()
                });
                if let Some(p) = updated_plan {
                    sink.emit(&OrchestratorEvent::PlanUpdated { plan: p });
                }
            }
            if let Ok(mut w) = watching_roots.lock() {
                w.remove(&root_key);
            }
        });
        Ok(true)
    }

    pub fn update_plan_capabilities(
        &self,
        plan_id: &str,
        capabilities: Vec<CapabilityItem>,
        sink: Arc<dyn ProgressSink>,
    ) -> Result<Plan, String> {
        self.orchestrator(sink)?
            .update_plan_capabilities(plan_id, capabilities)
            .map_err(err)
    }

    pub fn get_active_plan(&self, project_id: &str) -> Result<Option<Plan>, String> {
        self.orchestrator(Arc::new(NullSink))?.active_plan(project_id).map_err(err)
    }

    pub fn list_plans(&self, project_id: &str) -> Result<Vec<Plan>, String> {
        self.with_store(|s| s.list_plans(project_id).map_err(err))
    }

    pub fn get_overseer_context(&self, plan_id: &str) -> Result<OverseerContext, String> {
        self.orchestrator(Arc::new(NullSink))?.overseer_context(plan_id).map_err(err)
    }

    // -- settings -------------------------------------------------------

    pub fn update_settings(&self, patch: &serde_json::Value) -> Result<SettingsView, String> {
        self.with_store(|s| {
            let next = KantokuSettings::load(s).map_err(err)?.apply_patch(patch).map_err(err)?;
            next.save(s).map_err(err)?;
            Ok(next.view())
        })
    }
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
                if let Some(norm) = crate::normalize_dir_path(raw) {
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
    attachments: Option<Vec<crate::attachments::AttachmentRef>>,
) -> Result<ChatResponse, String> {
    use tauri::Manager;
    let app2 = app.clone();
    let combined = match attachments {
        Some(atts) if !atts.is_empty() => crate::attachments::append_attachments_to_message(&content, &atts),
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
) -> Result<crate::attachments::AttachmentRef, String> {
    use tauri::Manager;
    let state_dir = app.state::<AppState>().state_dir.clone();
    blocking(move || {
        if let Some(src) = source_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            crate::attachments::import_attachment_from_path(&state_dir, &project_id, std::path::Path::new(src))
        } else if let Some(b64) = data_base64.as_deref() {
            crate::attachments::save_attachment_base64(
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
    blocking(move || crate::attachments::read_attachment_data_url(&state_dir, std::path::Path::new(&path))).await
}

#[tauri::command]
pub async fn paste_clipboard_attachments(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<crate::attachments::AttachmentRef>, String> {
    use tauri::Manager;
    let state_dir = app.state::<AppState>().state_dir.clone();
    blocking(move || crate::attachments::paste_clipboard_attachments(&state_dir, &project_id)).await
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
                                let scope = entry.agent_id.as_ref().map(|id| crate::runtime_log::LogScope {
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
    let root = crate::normalize_dir_path(&project_root).unwrap_or_else(|| PathBuf::from(&project_root));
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
    let root = crate::normalize_dir_path(&project_root).unwrap_or_else(|| PathBuf::from(&project_root));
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
                            .and_then(crate::normalize_dir_path)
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
                                crate::orchestrator::capabilities::recompute_capability_statuses(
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
            graph::load_project_snapshots(s, crate::daihon::SnapshotMode::FilesOnly).map_err(err)?;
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
