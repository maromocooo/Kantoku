//! Kantoku's heart: the single overseer that talks to the user, plans,
//! delegates to workers, keeps the work on track with Daihon and reports.
//!
//! Flow:
//! 1. [`Orchestrator::handle_message`] — store the message (with memory
//!    extraction), then route by intent: cross-project memory Q&A (never
//!    touches the work context), a development request (→ a `planning` plan,
//!    no implementation yet), plan refinement, approval, or chat.
//! 2. [`Orchestrator::approve_plan`] → [`Orchestrator::run_plan`] — execute
//!    every step without human relay: route → run worker → collect result →
//!    detect deviations (Daihon drift, off-track changes, failures) → review
//!    by the brain → course-correct and retry, or summarise and continue.
//! 3. Verify the deliverable with real commands and publish a
//!    [`FinalReport`] that only lists commands that actually passed.

pub mod capabilities;
pub mod clarify;
pub mod context;
pub mod drift;
pub mod intent;
pub mod parallel;
pub mod parts;
pub mod script_guard;
pub mod verify;

pub use capabilities::{CapabilityItem, CapabilityOrigin, CapabilityStatus, TaskProgressReport};
pub use clarify::{ClarificationAnswerInput, PendingQuestion, PendingQuestionKind};
pub use context::{build_worker_prompt, render_plan_message, FinalReport, OverseerContext, PlanDetails};
pub use drift::{brief_from_snapshot, detect_drift_or_deviation, CourseCorrection, DriftInput};
pub use intent::{classify_intent, requested_worker_hint, Intent};
pub use parts::{ExecutionStrategy, PartDecisionSignal, PartState, PartStatus};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::active_agents::{ActiveAgent, ActiveAgentRegistry, ActiveAgentSpec, AgentRole};
use crate::daihon::{infer_target_scenario, DaihonClient, DaihonSnapshot, DaihonSyncResult, SnapshotMode, WatchOptions};
use crate::llm::{
    BrainError, ChatRequest, DaihonBrief, DeterministicBrain, Deviation, DeviationKind, ManualGuideRequest,
    MemorySnippet, OverseerBrain, PlanRequest, QaProjectGroup, QaRequest, ReportRequest, ReviewRequest,
    ReviewVerdict, StepBrief, StepOutcome, VerificationResult, WorkerResultBrief,
};
use crate::memory::{
    group_by_project, normalize_text, parse_query, Decision, GlossaryTerm, HitKind, MemoryError,
    MemoryStore, Message, NewDecision, NewEvent, NewPlan, NewPlanStep, NewWorkerRun, Plan, Session, StepUpdate,
    WorkerRun, WorkerRunCompletion,
};
use crate::notify::NtfyClient;
use crate::process::tail_lines;
use crate::runtime_log::{secs, LogLevel, RuntimeLogEntry, RuntimeLogger};
use crate::settings::{system_env, KantokuSettings, NotifySettings, DAIHON_NTFY_TOPIC_ENV};
use crate::workers::{
    run_worker_with_logger, PreviousAttempt, RoutingInput, TaskKind, WorkerKind, WorkerRouter, WorkerRunResult,
    WorkerSet, WorkerTask,
};
use context::{ApprovedPlanView, CorrectionBrief, StepState, StepSummaryEntry};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Waiting for the user's approval; nothing is implemented yet.
    Planning,
    Approved,
    Executing,
    Verifying,
    Completed,
    NeedsAttention,
    Failed,
    Superseded,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanStatus::Planning => "planning",
            PlanStatus::Approved => "approved",
            PlanStatus::Executing => "executing",
            PlanStatus::Verifying => "verifying",
            PlanStatus::Completed => "completed",
            PlanStatus::NeedsAttention => "needs_attention",
            PlanStatus::Failed => "failed",
            PlanStatus::Superseded => "superseded",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Brain(#[from] BrainError),
    #[error("{0}")]
    InvalidState(String),
    #[error("{0}")]
    Config(String),
}

pub type Result<T> = std::result::Result<T, OrchestratorError>;

#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    /// Where context dumps are written (`<state_dir>/contexts/<plan>.json`).
    pub state_dir: PathBuf,
    pub daihon_binary: String,
    pub daihon_mode: SnapshotMode,
    pub daihon_watch_after_plan: bool,
    /// On approval, initialise Daihon if needed and register the plan as a
    /// scenario / togaki. Off by default here (tests build configs directly);
    /// the app turns it on through [`Self::from_settings`].
    pub daihon_auto_sync: bool,
    pub max_course_corrections: u32,
    pub max_fix_rounds: u32,
    /// Autonomous `daihon watch` → fix stopped `[auto]` check → re-watch rounds.
    pub max_daihon_fix_rounds: u32,
    pub worker_timeout: Duration,
    pub verify_timeout: Duration,
    pub usage_timeout: Duration,
    pub enabled_workers: Vec<WorkerKind>,
    /// Optional preferred worker for implementation tasks (from `settings.workers.default_implementer`,
    /// which defaults to `agy` = Gemini).
    pub default_implementer: Option<WorkerKind>,
    /// Experimental: decompose scenarios into parts and execute independent
    /// parts concurrently inside isolated git worktrees.
    pub parallel_parts_mode: bool,
    /// Maximum worker agents running concurrently in parallel-parts mode.
    pub max_parallel_workers: usize,
    /// Pause each part in `review_pending` after unit tests pass for user review.
    pub require_part_approval: bool,
    /// Ask pre-plan clarification questions when high-impact requirements are
    /// ambiguous (no cap on count).
    pub clarify_before_plan: bool,
    /// Unified Daihon & Kantoku `ntfy` smartphone notification settings.
    pub notify: NotifySettings,
}

impl OrchestratorConfig {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            daihon_binary: "daihon".into(),
            daihon_mode: SnapshotMode::Auto,
            daihon_watch_after_plan: false,
            daihon_auto_sync: false,
            max_course_corrections: 2,
            max_fix_rounds: 1,
            max_daihon_fix_rounds: 2,
            worker_timeout: Duration::from_secs(1800),
            verify_timeout: Duration::from_secs(600),
            usage_timeout: Duration::from_secs(60),
            enabled_workers: WorkerKind::ALL.to_vec(),
            default_implementer: None,
            parallel_parts_mode: false,
            max_parallel_workers: 3,
            require_part_approval: false,
            clarify_before_plan: false,
            notify: NotifySettings::default(),
        }
    }

    pub fn from_settings(s: &KantokuSettings, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            daihon_binary: s.daihon_binary.clone(),
            daihon_watch_after_plan: s.daihon_watch_after_plan,
            daihon_auto_sync: s.daihon_auto_sync,
            max_course_corrections: s.max_course_corrections,
            worker_timeout: Duration::from_secs(s.workers.timeout_secs),
            verify_timeout: Duration::from_secs(s.verify_timeout_secs.max(1)),
            enabled_workers: s.workers.enabled.clone(),
            default_implementer: Some(s.workers.default_implementer),
            parallel_parts_mode: s.parallel_parts_mode,
            max_parallel_workers: s.max_parallel_workers.clamp(1, 16),
            require_part_approval: s.require_part_approval,
            clarify_before_plan: s.clarify_before_plan,
            notify: s.notify.clone(),
            ..Self::new(state_dir)
        }
    }
}

/// Real-time progress notifications (Tauri events in the app).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrchestratorEvent {
    MessageAdded { message: Message },
    PlanUpdated { plan: Plan },
    StepStarted {
        plan_id: String,
        step_id: String,
        position: i64,
        title: String,
        worker: WorkerKind,
        routing_reason: String,
        attempt: u32,
    },
    StepFinished {
        plan_id: String,
        step_id: String,
        position: i64,
        summary: String,
    },
    DaihonChecked {
        plan_id: String,
        headline: String,
        drift_warnings: usize,
    },
    /// The approved plan was registered in (or linked to) the Daihon scenarios.
    DaihonSynced {
        plan_id: String,
        scenario_id: String,
        scenario_path: String,
        is_togaki: bool,
        initialized: bool,
        created: bool,
    },
    /// Automatic Daihon registration failed; the approval itself stands.
    DaihonSyncFailed { plan_id: String, reason: String },
    CourseCorrectionIssued { correction: CourseCorrection },
    VerificationCommandStarted {
        plan_id: String,
        index: usize,
        total: usize,
        command: String,
        purpose: String,
    },
    VerificationCommandFinished {
        plan_id: String,
        index: usize,
        total: usize,
        result: VerificationResult,
    },
    VerificationFinished {
        plan_id: String,
        results: Vec<VerificationResult>,
    },
    PlanCompleted { plan_id: String, report: FinalReport },
    PlanFailed { plan_id: String, reason: String },
    /// One line of the behind-the-scenes runtime log (process launches,
    /// heartbeats, stderr, exits) — shown in the chat's runtime-log drawer.
    RuntimeLog { entry: RuntimeLogEntry },
    /// Ground-truth list of currently active agents across app & daemon.
    ActiveAgentsChanged { agents: Vec<ActiveAgent> },
    /// Live state transition of one decomposed part in parallel-parts mode.
    PartUpdated { plan_id: String, part: PartState },
    /// Pre-plan clarification or non-blocking execution blocker question opened.
    QuestionOpened { question: PendingQuestion },
    /// Pending question resolved (from desktop UI, chat, or `ntfy` phone reply).
    QuestionResolved {
        question_id: String,
        project_id: String,
        answered_via: String,
    },
    /// Short per-task progress report emitted whenever a part finishes and merges.
    ProgressReportAdded {
        plan_id: String,
        report: TaskProgressReport,
    },
    /// Immediate Daihon verification requested when capabilities reach `VerifyPending`.
    CapabilityVerifyRequested {
        plan_id: String,
        scenario_id: Option<String>,
        capability_ids: Vec<String>,
    },
    /// Live incremental text chunk (or status phase update) streamed from the
    /// overseer while answering a chat turn.
    ChatStreamDelta {
        session_id: String,
        delta: String,
        #[serde(default)]
        reset: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
}

pub trait ProgressSink: Send + Sync {
    fn emit(&self, event: &OrchestratorEvent);
}

pub struct NullSink;

impl ProgressSink for NullSink {
    fn emit(&self, _event: &OrchestratorEvent) {}
}

/// Collects events in memory (tests, headless runs).
#[derive(Default)]
pub struct CollectingSink {
    events: Mutex<Vec<OrchestratorEvent>>,
}

impl CollectingSink {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn events(&self) -> Vec<OrchestratorEvent> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }
}

impl ProgressSink for CollectingSink {
    fn emit(&self, event: &OrchestratorEvent) {
        if let Ok(mut e) = self.events.lock() {
            e.push(event.clone());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub record_id: String,
    pub kind: HitKind,
    pub project_id: String,
    pub project_name: String,
    pub session_id: Option<String>,
    pub title: String,
    pub source_ref: String,
    pub recorded_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QaAnswer {
    pub found: bool,
    pub answer: String,
    pub citations: Vec<Citation>,
    /// Source projects of the cited records.
    pub projects: Vec<String>,
    /// Project named in the question that does not exist in memory.
    pub unknown_project: Option<String>,
}

/// Background read-only investigation job spawned directly from chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvestigationRequest {
    pub project_id: String,
    pub session_id: String,
    pub topic: String,
    pub worker: WorkerKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub session_id: String,
    pub intent: Intent,
    pub user_message: Message,
    pub reply: Message,
    pub plan: Option<Plan>,
    pub qa: Option<QaAnswer>,
    pub extracted_decisions: Vec<Decision>,
    pub extracted_terms: Vec<GlossaryTerm>,
    pub notices: Vec<String>,
    /// Populated when `intent == Intent::Investigate` and a background
    /// investigation subagent should be launched in a separate process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<InvestigationRequest>,
    /// Populated when the overseer asks pre-plan clarification questions before
    /// drafting a plan (no cap on question count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<PendingQuestion>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunOutcome {
    pub plan: Plan,
    pub report: Option<FinalReport>,
    pub corrections: Vec<CourseCorrection>,
    pub worker_runs: Vec<WorkerRun>,
    pub failure: Option<String>,
}

enum StepExit {
    Completed,
    Failed(String),
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Daihon brief for prompts (None when the project has no scenarios yet).
fn brief_of(snap: &DaihonSnapshot) -> Option<DaihonBrief> {
    if snap.scenarios.is_empty() && snap.drift_warnings.is_empty() {
        return None;
    }
    Some(brief_from_snapshot(snap))
}

pub struct Orchestrator {
    store: Arc<Mutex<MemoryStore>>,
    brain: Arc<dyn OverseerBrain>,
    workers: WorkerSet,
    config: OrchestratorConfig,
    sink: Arc<dyn ProgressSink>,
    logger: RuntimeLogger,
    active_agents: Arc<ActiveAgentRegistry>,
    extra_active_agents: Vec<ActiveAgent>,
    part_signal: Arc<PartDecisionSignal>,
    /// Serializes immediate background `daihon watch` verification requests per orchestrator.
    verify_watch_lock: Arc<Mutex<()>>,
}

const RECALL_LIMIT: usize = 6;
const QA_LIMIT: usize = 12;

impl Orchestrator {
    pub fn new(
        store: Arc<Mutex<MemoryStore>>,
        brain: Arc<dyn OverseerBrain>,
        workers: WorkerSet,
        config: OrchestratorConfig,
    ) -> Self {
        Self {
            store,
            brain,
            workers,
            config,
            sink: Arc::new(NullSink),
            logger: RuntimeLogger::disabled(),
            active_agents: Arc::new(ActiveAgentRegistry::new("in_app")),
            extra_active_agents: Vec::new(),
            part_signal: Arc::new(PartDecisionSignal::new()),
            verify_watch_lock: Arc::new(Mutex::new(())),
        }
    }

    pub(super) fn worker_router(&self) -> WorkerRouter {
        let mut r = WorkerRouter::new(self.config.enabled_workers.clone());
        if let Some(def_impl) = self.config.default_implementer {
            r = r.with_default_implementer(def_impl);
        }
        r
    }

    /// Share a wakeup signal with `AppState` / daemon so approving or revising
    /// a `review_pending` part wakes the coordinator immediately.
    pub fn with_part_signal(mut self, signal: Arc<PartDecisionSignal>) -> Self {
        self.part_signal = signal;
        self
    }

    pub fn with_sink(mut self, sink: Arc<dyn ProgressSink>) -> Self {
        self.sink = sink;
        self
    }

    /// Report worker / `daihon` / verification activity to the runtime log.
    pub fn with_runtime_logger(mut self, logger: RuntimeLogger) -> Self {
        self.logger = logger;
        self
    }

    /// Attach the shared live active-agent registry so running steps,
    /// verification, Daihon watch and overseer turns appear in real time.
    pub fn with_active_agents(mut self, registry: Arc<ActiveAgentRegistry>) -> Self {
        self.active_agents = registry;
        self
    }

    /// Additional active agents running in another process (e.g. `kantoku --daemon`),
    /// passed so overseer chat replies always reflect ground truth.
    pub fn with_extra_active_agents(mut self, agents: Vec<ActiveAgent>) -> Self {
        self.extra_active_agents = agents;
        self
    }

    pub fn config(&self) -> &OrchestratorConfig {
        &self.config
    }

    pub fn brain_name(&self) -> String {
        self.brain.name()
    }

    fn db<T>(&self, f: impl FnOnce(&MemoryStore) -> std::result::Result<T, MemoryError>) -> Result<T> {
        let guard = self
            .store
            .lock()
            .map_err(|_| OrchestratorError::InvalidState("memory store lock poisoned".into()))?;
        Ok(f(&guard)?)
    }

    fn emit(&self, e: OrchestratorEvent) {
        self.sink.emit(&e);
    }

    fn log_event(
        &self,
        project_id: &str,
        plan_id: Option<&str>,
        step_id: Option<&str>,
        kind: &str,
        summary: &str,
        payload: Option<serde_json::Value>,
    ) -> Result<()> {
        self.db(|s| {
            s.append_event(NewEvent {
                project_id: project_id.to_string(),
                plan_id: plan_id.map(str::to_string),
                step_id: step_id.map(str::to_string),
                kind: kind.to_string(),
                summary: summary.to_string(),
                payload: payload.map(|p| p.to_string()),
            })
        })?;
        Ok(())
    }

    /// Post an overseer message to the chat.
    fn post(&self, session_id: &str, kind: &str, content: &str) -> Result<Message> {
        let m = self.db(|s| s.append_message_kind(session_id, "assistant", kind, content))?;
        self.emit(OrchestratorEvent::MessageAdded { message: m.clone() });
        Ok(m)
    }

    /// Post a user-side message to the chat (e.g. clarification card / ntfy reply).
    fn post_user(&self, session_id: &str, content: &str) -> Result<Message> {
        let m = self.db(|s| s.append_message_kind(session_id, "user", "chat", content))?;
        self.emit(OrchestratorEvent::MessageAdded { message: m.clone() });
        Ok(m)
    }

    /// Use `session_id`, or the latest open session of the project, or a new one.
    pub fn ensure_session(&self, project_id: &str, session_id: Option<&str>) -> Result<Session> {
        self.db(|s| {
            s.get_project(project_id)?;
            if let Some(id) = session_id {
                let session = s.get_session(id)?;
                if session.project_id != project_id {
                    return Err(MemoryError::ProjectMismatch {
                        session_id: id.to_string(),
                        expected: project_id.to_string(),
                        actual: session.project_id,
                    });
                }
                return Ok(session);
            }
            match s.list_sessions(project_id)?.into_iter().rev().find(|x| x.ended_at.is_none()) {
                Some(open) => Ok(open),
                None => s.start_session(project_id, Some("俯瞰エージェントとの対話")),
            }
        })
    }

    /// Latest plan of the project that has not been superseded.
    pub fn active_plan(&self, project_id: &str) -> Result<Option<Plan>> {
        self.db(|s| {
            Ok(s.list_plans(project_id)?
                .into_iter()
                .rev()
                .find(|p| p.status != PlanStatus::Superseded.as_str()))
        })
    }

    fn pending_plan(&self, project_id: &str) -> Result<Option<Plan>> {
        Ok(self
            .active_plan(project_id)?
            .filter(|p| p.status == PlanStatus::Planning.as_str()))
    }

    // -- Daihon -------------------------------------------------------------

    /// Resolve a project's `root_path` to an absolute directory, healing any
    /// stored relative path (such as a missing leading `/`) back into SQLite.
    fn resolve_project_root(&self, project: &crate::memory::Project) -> Option<PathBuf> {
        let raw = project.root_path.as_deref()?;
        let resolved = crate::normalize_dir_path(raw)?;
        let resolved_str = resolved.to_string_lossy();
        if resolved_str != raw {
            let _ = self.db(|s| {
                s.upsert_project(&project.name, Some(resolved_str.as_ref()), project.description.as_deref())
            });
        }
        Some(resolved)
    }

    fn daihon_client(&self, root: &Path) -> DaihonClient {
        DaihonClient::new(root)
            .with_binary(&self.config.daihon_binary)
            .with_mode(self.config.daihon_mode)
            .with_timeouts(Duration::from_secs(20), self.config.worker_timeout)
    }

    /// Daihon snapshot of a project root (None if it cannot be read).
    pub fn daihon_snapshot(&self, root: &Path) -> Option<DaihonSnapshot> {
        let root = root
            .to_str()
            .and_then(crate::normalize_dir_path)
            .unwrap_or_else(|| root.to_path_buf());
        if !root.is_dir() {
            return None;
        }
        let started = std::time::Instant::now();
        self.logger.info("daihon", format!("daihon: シナリオ状態を取得中（{}）", root.display()));
        match self.daihon_client(&root).snapshot() {
            Ok(snap) => {
                let took = started.elapsed();
                self.logger.log(
                    LogLevel::Info,
                    "daihon",
                    format!("daihon: 状態取得完了（シナリオ {} 件・{}）", snap.scenarios.len(), secs(took)),
                    Some(took),
                );
                Some(snap)
            }
            Err(e) => {
                self.logger.log(
                    LogLevel::Warn,
                    "daihon",
                    format!("daihon: 状態を取得できませんでした: {e}"),
                    Some(started.elapsed()),
                );
                None
            }
        }
    }

    fn daihon_brief_for(&self, root: Option<&str>) -> Option<DaihonBrief> {
        brief_of(&self.daihon_snapshot(Path::new(root?))?)
    }

    /// Register an approved plan in Daihon (see [`DaihonClient::sync_approved_plan`])
    /// and remember the scenario id in the plan details.
    fn sync_plan_to_daihon(&self, plan: &Plan, root: &Path) -> std::result::Result<(Plan, DaihonSyncResult), String> {
        let mut details = PlanDetails::from_plan(plan);
        let started = std::time::Instant::now();
        self.logger.info("daihon", "daihon: 承認済みプランを台本へ登録中…");
        let result = match self.daihon_client(root).sync_approved_plan(plan, &details) {
            Ok(r) => {
                let took = started.elapsed();
                self.logger.log(
                    LogLevel::Info,
                    "daihon",
                    format!("daihon: 台本登録完了 `{}`（{}）", r.scenario_id, secs(took)),
                    Some(took),
                );
                r
            }
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    "daihon",
                    format!("daihon: 台本登録に失敗: {e}"),
                    Some(started.elapsed()),
                );
                return Err(e.to_string());
            }
        };
        details.daihon_scenario_id = Some(result.scenario_id.clone());
        for cap in &mut details.capabilities {
            if cap.daihon_scenario_id.is_none() {
                cap.daihon_scenario_id = Some(result.scenario_id.clone());
            }
            if cap.origin == CapabilityOrigin::Proposed {
                cap.origin = CapabilityOrigin::Daihon;
            }
        }
        let plan = self
            .db(|s| {
                s.set_plan_details(&plan.id, &details.to_json())?;
                s.get_plan(&plan.id)
            })
            .map_err(|e| e.to_string())?;
        Ok((plan, result))
    }

    /// Approval hook: auto-register in Daihon when enabled. Failures are
    /// logged and reported in the chat but never block the approval.
    fn auto_sync_daihon(&self, plan: Plan) -> Result<Plan> {
        if !self.config.daihon_auto_sync {
            return Ok(plan);
        }
        let project = self.db(|s| s.get_project(&plan.project_id))?;
        let Some(root) = self.resolve_project_root(&project) else {
            return Ok(plan);
        };
        let session_id = match &plan.session_id {
            Some(s) => s.clone(),
            None => self.ensure_session(&project.id, None)?.id,
        };
        match self.sync_plan_to_daihon(&plan, &root) {
            Ok((plan, r)) => {
                let what = if r.is_togaki {
                    format!("ト書き（親: `{}`）", r.parent_id.as_deref().unwrap_or("?"))
                } else {
                    "本筋シナリオ".to_string()
                };
                let line = match r.outcome {
                    crate::daihon::SyncOutcome::Created => format!(
                        "Daihon 台本へ自動登録しました: `{}`（{what}, {}, `{}`）{}",
                        r.relative_path,
                        r.priority,
                        r.scenario_id,
                        if r.initialized { " — Daihon を自動初期化しました" } else { "" }
                    ),
                    crate::daihon::SyncOutcome::AlreadySynced => {
                        format!("Daihon 台本には登録済みです: `{}`（`{}`）", r.relative_path, r.scenario_id)
                    }
                    crate::daihon::SyncOutcome::ReusedExisting => format!(
                        "既存の未通過シナリオ `{}` の続きとして Daihon 台本に紐づけました（新規登録なし）",
                        r.scenario_id
                    ),
                };
                self.log_event(
                    &plan.project_id,
                    Some(&plan.id),
                    None,
                    "daihon_synced",
                    &line,
                    serde_json::to_value(&r).ok(),
                )?;
                self.post(&session_id, "progress", &line)?;
                self.emit(OrchestratorEvent::DaihonSynced {
                    plan_id: plan.id.clone(),
                    scenario_id: r.scenario_id.clone(),
                    scenario_path: r.scenario_path.clone(),
                    is_togaki: r.is_togaki,
                    initialized: r.initialized,
                    created: r.created(),
                });
                Ok(plan)
            }
            Err(reason) => {
                eprintln!("[kantoku] daihon auto-sync failed for plan {}: {reason}", plan.id);
                let line = format!("⚠️ Daihon 台本への自動登録に失敗しました（プランの承認はそのまま有効です）: {reason}");
                self.log_event(&plan.project_id, Some(&plan.id), None, "daihon_sync_failed", &line, None)?;
                self.post(&session_id, "progress", &line)?;
                self.emit(OrchestratorEvent::DaihonSyncFailed {
                    plan_id: plan.id.clone(),
                    reason,
                });
                Ok(plan)
            }
        }
    }

    // -- chat ---------------------------------------------------------------

    /// The single entry point for user messages.
    pub fn handle_message(&self, project_id: &str, session_id: Option<&str>, text: &str) -> Result<ChatResponse> {
        let text = text.trim();
        if text.is_empty() {
            return Err(OrchestratorError::InvalidState("メッセージが空です".into()));
        }
        let session = self.ensure_session(project_id, session_id)?;
        let project_name = self.db(|s| s.get_project(project_id)).ok().map(|p| p.name);
        let pending = self.pending_plan(project_id)?;
        let session_msgs_before = self.db(|s| s.list_messages(&session.id))?;
        let last_assistant_chat: Option<String> = session_msgs_before
            .iter()
            .rev()
            .find(|m| m.role == "assistant" && m.kind != "qa" && m.kind != "progress")
            .filter(|m| m.kind == "chat")
            .map(|m| m.content.clone());
        let last_user_chat: Option<String> = session_msgs_before
            .iter()
            .rev()
            .find(|m| m.role == "user" && m.kind != "qa")
            .map(|m| m.content.clone());
        let mut intent = classify_intent(text, pending.is_some());
        let promoted_from_chat_proposal = pending.is_none()
            && intent == Intent::Chat
            && intent::is_proposal_confirmation(text, last_assistant_chat.as_deref());
        let received = std::time::Instant::now();
        let _overseer_guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Overseer,
            agent: overseer_agent_label(&self.brain.name()),
            log_source: "overseer".into(),
            project_id: Some(project_id.to_string()),
            project_name: project_name.clone(),
            task: format!(
                "{}を処理中",
                if promoted_from_chat_proposal {
                    "修正プランの作成・承認"
                } else {
                    intent_label(&intent)
                }
            ),
        });
        self.logger.info(
            "orchestrator",
            format!(
                "メッセージ受信: {} として処理を開始（俯瞰エージェント: {}）",
                if promoted_from_chat_proposal {
                    "チャット提案の承認（プラン作成→自動着手）"
                } else {
                    intent_label(&intent)
                },
                self.brain.name()
            ),
        );

        let mut extracted_decisions = Vec::new();
        let mut extracted_terms = Vec::new();
        let mut plan = None;
        let mut qa = None;
        let mut investigation: Option<InvestigationRequest> = None;
        let mut pending_question: Option<PendingQuestion> = None;

        // If this session has an open clarification / execution-blocker question
        // and the user typed a direct reply in chat (not a memory lookup or
        // investigation), treat the message as the answer to that question!
        let open_in_session = self
            .db(|s| clarify::list_open_questions(s, Some(project_id)))?
            .into_iter()
            .rev()
            .find(|q| q.session_id == session.id);
        if let Some(open_q) = open_in_session {
            if !matches!(intent, Intent::MemoryQuestion | Intent::Investigate | Intent::ApprovePlan) {
                let out = self.db(|s| s.ingest_message(&session.id, "user", text))?;
                extracted_decisions = out.decisions;
                extracted_terms = out.terms;
                let lower = text.trim().to_ascii_lowercase();
                let skip = matches!(lower.as_str(), "スキップ" | "お任せ" | "おまかせ" | "skip" | "質問スキップ");
                let use_rec = matches!(lower.as_str(), "おすすめ" | "おすすめで" | "おすすめで進めて" | "recommended");
                let answers = if skip {
                    vec![]
                } else if use_rec {
                    clarify::recommended_answers(&open_q)
                } else {
                    clarify::parse_freeform_answers(&open_q, text)
                };
                let (resolved_plan, reply) = self.resolve_pending_question(&open_q.id, &answers, skip, "chat")?;
                return Ok(ChatResponse {
                    session_id: session.id,
                    intent: Intent::DevRequest,
                    user_message: out.message,
                    reply,
                    plan: resolved_plan,
                    qa: None,
                    extracted_decisions,
                    extracted_terms,
                    notices: self.brain.take_notices(),
                    investigation: None,
                    pending_question: None,
                });
            }
        }

        let (user_message, reply_kind, mut reply_text) = if promoted_from_chat_proposal {
            let out = self.db(|s| s.ingest_message(&session.id, "user", text))?;
            extracted_decisions = out.decisions;
            extracted_terms = out.terms;
            let request = compose_request_with_chat_context(
                text,
                last_user_chat.as_deref(),
                last_assistant_chat.as_deref(),
            );
            let created = self.create_plan_from_request(project_id, Some(&session.id), &request)?;
            let approved = self.approve_plan(&created.id)?;
            let body = format!(
                "{}\n\n---\n✅ 直前の修正・開発方針をプラン化して承認しました。ここから作業エージェントを起動して実装と検証を自動で進めます。",
                render_plan_message(&approved, &PlanDetails::from_plan(&approved))
            );
            intent = Intent::ApprovePlan;
            plan = Some(approved);
            (out.message, "plan", body)
        } else {
            match intent {
            Intent::MemoryQuestion => {
                // Q&A is kept out of the work context: stored as `qa`, no
                // extraction, no plan / context changes.
                let um = self.db(|s| s.append_message_kind(&session.id, "user", "qa", text))?;
                let answer = self.answer_question(project_id, text)?;
                let body = answer.answer.clone();
                qa = Some(answer);
                (um, "qa", body)
            }
            Intent::ApprovePlan => {
                let um = self.db(|s| s.append_message(&session.id, "user", text))?;
                let p = self.approve_plan(&pending.as_ref().expect("pending plan").id)?;
                plan = Some(p);
                (
                    um,
                    "plan",
                    "✅ プランを承認しました。ここからは作業エージェントへの委譲・結果の確認・次ステップへの継続を自動で進めます。進捗と軌道修正はこのチャットに簡潔にお知らせします。".to_string(),
                )
            }
            Intent::DevRequest | Intent::RefinePlan => {
                let out = self.db(|s| s.ingest_message(&session.id, "user", text))?;
                extracted_decisions = out.decisions;
                extracted_terms = out.terms;
                let has_recent_proposal = last_assistant_chat
                    .as_deref()
                    .is_some_and(intent::assistant_proposed_actionable_plan);
                let request = match (&intent, &pending) {
                    (Intent::RefinePlan, Some(p)) => format!(
                        "{}\n\n追加の要望・修正: {text}",
                        p.request.as_deref().unwrap_or(&p.goal)
                    ),
                    _ if has_recent_proposal => compose_request_with_chat_context(
                        text,
                        None,
                        last_assistant_chat.as_deref(),
                    ),
                    _ => text.to_string(),
                };
                let maybe_q = if intent == Intent::DevRequest
                    && self.config.clarify_before_plan
                    && !is_short_continuation_request(text)
                    && !has_recent_proposal
                {
                    self.maybe_open_pre_plan_clarification(project_id, &session.id, &request)?
                } else {
                    None
                };
                if let Some(q) = maybe_q {
                    let body = clarify::render_question_markdown(&q);
                    pending_question = Some(q);
                    (out.message, "clarification", body)
                } else {
                    let p = self.create_plan_from_request(project_id, Some(&session.id), &request)?;
                    let body = render_plan_message(&p, &PlanDetails::from_plan(&p));
                    plan = Some(p);
                    (out.message, "plan", body)
                }
            }
            Intent::Investigate => {
                let out = self.db(|s| s.ingest_message(&session.id, "user", text))?;
                extracted_decisions = out.decisions;
                extracted_terms = out.terms;
                let project = self.db(|s| s.get_project(project_id))?;
                let root = self.resolve_project_root(&project);
                if root.is_none() {
                    (
                        out.message,
                        "chat",
                        format!(
                            "プロジェクト「{}」の作業ディレクトリ（`root_path`）が未設定か存在しないため、裏調査サブエージェントを起動できませんでした。ディレクトリを設定してから再度お知らせください。",
                            project.name
                        ),
                    )
                } else {
                    let worker = self.pick_investigation_worker(text);
                    if let Some(w) = worker {
                        let short = clip_one_line(text, 80);
                        investigation = Some(InvestigationRequest {
                            project_id: project.id.clone(),
                            session_id: session.id.clone(),
                            topic: text.to_string(),
                            worker: w,
                        });
                        (
                            out.message,
                            "chat",
                            format!(
                                "🔎 裏調査サブエージェント（**{w}**）を別プロセスで起動します。\n\n\
                                 - 調査内容: {short}\n\
                                 - 完了したらこのチャットに結果を報告します（画面右上の「稼働中」から進捗と実行ログを確認できます）。"
                            ),
                        )
                    } else {
                        (
                            out.message,
                            "chat",
                            "有効な作業エージェントが設定されていないため、裏調査サブエージェントを起動できませんでした。設定画面で claude / codex / agy のいずれかを有効にしてください。".to_string(),
                        )
                    }
                }
            }
            Intent::Chat => {
                let out = self.db(|s| s.ingest_message(&session.id, "user", text))?;
                extracted_decisions = out.decisions;
                extracted_terms = out.terms;
                let project = self.db(|s| s.get_project(project_id))?;
                let bundle = self.db(|s| s.recall_for_project(project_id, text, RECALL_LIMIT))?;
                let memories = snippets_from_bundle(&bundle, project_id);
                let active = self.active_plan(project_id)?.map(|p| {
                    format!("{}（状態: {}）", p.goal, p.status)
                });
                let active_agents: Vec<String> = self
                    .active_agents
                    .list()
                    .into_iter()
                    .chain(self.extra_active_agents.iter().cloned())
                    .filter(|a| a.id != _overseer_guard.id())
                    .map(|a| a.prompt_line())
                    .collect();
                let resolved_root = self.resolve_project_root(&project);
                let req = ChatRequest {
                    project_name: project.name.clone(),
                    project_root: resolved_root
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| project.root_path.clone()),
                    message: text.to_string(),
                    conversation: self.recent_conversation(&session.id, 10)?,
                    memories,
                    active_plan: active,
                    daihon: self.daihon_brief_for(project.root_path.as_deref()),
                    active_agents,
                };
                let mut stream_filter = ChatStreamFilter::new();
                let sid_stream = session.id.clone();
                let mut on_delta = |chunk: &str| {
                    if let Some(safe) = stream_filter.push(chunk) {
                        self.emit(OrchestratorEvent::ChatStreamDelta {
                            session_id: sid_stream.clone(),
                            delta: safe,
                            reset: false,
                            phase: None,
                        });
                    }
                };
                let reply = self
                    .brain
                    .chat_streaming(&req, &mut on_delta)
                    .or_else(|_| DeterministicBrain::new().chat(&req))?;
                if let Some(rest) = stream_filter.finish() {
                    self.emit(OrchestratorEvent::ChatStreamDelta {
                        session_id: session.id.clone(),
                        delta: rest,
                        reset: false,
                        phase: None,
                    });
                }
                if let Some((auto_start, summary, cleaned_prose)) = extract_chat_plan_directive(&reply) {
                    self.emit(OrchestratorEvent::ChatStreamDelta {
                        session_id: session.id.clone(),
                        delta: String::new(),
                        reset: false,
                        phase: Some(if auto_start {
                            "方針を確認 — 修正プランを作成・着手しています…".into()
                        } else {
                            "診断完了 — 修正プランを作成しています…".into()
                        }),
                    });
                    let mut composed = compose_request_with_chat_context(
                        if summary.is_empty() { text } else { &summary },
                        if summary.is_empty() { last_user_chat.as_deref() } else { Some(text) },
                        if cleaned_prose.is_empty() {
                            last_assistant_chat.as_deref()
                        } else {
                            Some(&cleaned_prose)
                        },
                    );
                    if !cleaned_prose.is_empty() {
                        if let Some(prev) = last_assistant_chat.as_deref() {
                            composed.push_str("\n\n## その前の会話での診断・提案\n");
                            composed.push_str(&clip_chars(prev, 2000));
                        }
                    }
                    match self.create_plan_from_request(project_id, Some(&session.id), &composed) {
                        Ok(created) if auto_start => {
                            let approved = self.approve_plan(&created.id)?;
                            let rendered = render_plan_message(&approved, &PlanDetails::from_plan(&approved));
                            let body = if cleaned_prose.is_empty() {
                                format!(
                                    "{rendered}\n\n---\n✅ プランを作成・承認して作業エージェントを起動しました。"
                                )
                            } else {
                                format!(
                                    "{cleaned_prose}\n\n---\n{rendered}\n\n---\n✅ プランを作成・承認して作業エージェントを起動しました。"
                                )
                            };
                            intent = Intent::ApprovePlan;
                            plan = Some(approved);
                            (out.message, "plan", body)
                        }
                        Ok(created) => {
                            let rendered = render_plan_message(&created, &PlanDetails::from_plan(&created));
                            let body = if cleaned_prose.is_empty() {
                                rendered
                            } else {
                                format!("{cleaned_prose}\n\n---\n{rendered}")
                            };
                            intent = Intent::DevRequest;
                            plan = Some(created);
                            (out.message, "plan", body)
                        }
                        Err(e) => {
                            self.logger.warn(
                                "orchestrator",
                                format!("チャット提案からの自動プラン作成に失敗: {e}"),
                            );
                            (
                                out.message,
                                "chat",
                                if cleaned_prose.is_empty() { reply } else { cleaned_prose },
                            )
                        }
                    }
                } else {
                    (out.message, "chat", reply)
                }
            }
            }
        };

        let notices = self.brain.take_notices();
        for n in &notices {
            reply_text.push_str(&format!("\n\n> ℹ️ {n}"));
        }
        let reply = self.post(&session.id, reply_kind, &reply_text)?;
        let took = received.elapsed();
        self.logger.log(
            LogLevel::Info,
            "orchestrator",
            format!("応答完了（{}）", secs(took)),
            Some(took),
        );
        Ok(ChatResponse {
            session_id: session.id,
            intent,
            user_message,
            reply,
            plan,
            qa,
            extracted_decisions,
            extracted_terms,
            notices,
            investigation,
            pending_question,
        })
    }

    /// Ask the brain whether pre-plan clarification questions are warranted.
    /// Returns `Some(PendingQuestion)` (persisted + pushed via `ntfy` if enabled)
    /// when important design decisions are undecided; `None` otherwise.
    fn maybe_open_pre_plan_clarification(
        &self,
        project_id: &str,
        session_id: &str,
        request: &str,
    ) -> Result<Option<PendingQuestion>> {
        let project = self.db(|s| s.get_project(project_id))?;
        let resolved_root = self.resolve_project_root(&project);
        let bundle = self.db(|s| s.recall_for_project(project_id, request, RECALL_LIMIT))?;
        let memories = snippets_from_bundle(&bundle, project_id);
        let snapshot = resolved_root.as_deref().and_then(|r| self.daihon_snapshot(r));
        let daihon = snapshot.as_ref().and_then(brief_of);
        let conversation = self.recent_conversation(session_id, 10)?;
        let req = PlanRequest {
            project_name: project.name.clone(),
            project_root: resolved_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| project.root_path.clone()),
            request: request.to_string(),
            conversation,
            memories,
            daihon,
            parallel_parts_mode: self.config.parallel_parts_mode,
            existing_capabilities: Vec::new(),
        };
        let draft = match self.brain.clarify(&req) {
            Ok(d) => d,
            Err(e) => {
                self.logger.warn("overseer", format!("設計前質問の確認に失敗したためそのままプラン作成へ進みます: {e}"));
                return Ok(None);
            }
        };
        if !draft.needs_clarification || draft.questions.is_empty() {
            return Ok(None);
        }
        let q = PendingQuestion::new_pre_plan(
            project_id,
            session_id,
            request,
            draft.intro,
            draft.questions,
        );
        self.db(|s| clarify::upsert_question(s, q.clone()))?;
        self.emit(OrchestratorEvent::QuestionOpened { question: q.clone() });
        self.notify_question_async(&q, &project.name);
        Ok(Some(q))
    }

    /// Resolve a pending pre-plan clarification or execution-blocker question
    /// (from desktop UI, chat text, or two-way `ntfy` phone reply).
    pub fn resolve_pending_question(
        &self,
        question_id: &str,
        answers: &[ClarificationAnswerInput],
        skip: bool,
        answered_via: &str,
    ) -> Result<(Option<Plan>, Message)> {
        let started = std::time::Instant::now();
        let mut q = self
            .db(|s| clarify::get_question(s, question_id))?
            .ok_or_else(|| OrchestratorError::InvalidState(format!("質問 `{question_id}` が見つかりません")))?;
        if !q.is_open() {
            return Err(OrchestratorError::InvalidState(format!(
                "質問 `{question_id}` はすでに回答済みです（{}）",
                q.status
            )));
        }
        let project_name = self.db(|s| s.get_project(&q.project_id)).ok().map(|p| p.name);
        let _overseer_guard = (answered_via != "chat").then(|| {
            let task = match q.kind {
                PendingQuestionKind::PrePlan => {
                    if skip {
                        "お任せでプランを作成中".to_string()
                    } else {
                        "確認回答をもとにプランを作成中".to_string()
                    }
                }
                PendingQuestionKind::ExecutionBlocker => "確認回答をパーツへ反映して再開中".to_string(),
            };
            self.active_agents.register(ActiveAgentSpec {
                role: AgentRole::Overseer,
                agent: overseer_agent_label(&self.brain.name()),
                log_source: "overseer".into(),
                project_id: Some(q.project_id.clone()),
                project_name: project_name.clone(),
                task,
            })
        });

        let (summary, decision_pairs) = if skip {
            ("（質問をスキップしてお任せで進行）".to_string(), vec![])
        } else {
            clarify::format_answers_and_decisions(&q, answers)
        };
        self.logger.info(
            "orchestrator",
            format!(
                "確認質問への回答を受領（{} / 経由: {}）。{}を開始します",
                q.id,
                answered_via,
                if q.kind == PendingQuestionKind::PrePlan {
                    "回答を設計判断へ保存してプラン作成"
                } else {
                    "保留パーツの再開"
                }
            ),
        );

        // Persist user choices as first-class Decisions in memory so future
        // sessions and the Context Graph remember every design agreement.
        if !skip {
            let source_ref = format!("clarification:{}", q.id);
            let _ = self.db(|s| {
                for (title, conclusion) in &decision_pairs {
                    let _ = s.record_decision(NewDecision {
                        project_id: q.project_id.clone(),
                        session_id: Some(q.session_id.clone()),
                        title: clip_one_line(title, 80),
                        conclusion: conclusion.clone(),
                        rationale: Some(format!("設計・開発時の確認質問への回答（経由: {answered_via}）")),
                        tradeoffs: None,
                        source_ref: Some(source_ref.clone()),
                    });
                }
                Ok(())
            });
        }

        // Show the submitted answers immediately in the chat timeline so the
        // user sees confirmation right away while the overseer drafts the plan.
        if answered_via != "chat" {
            let user_body = if answered_via == "ntfy" {
                format!("📱 スマホ通知（ntfy）からの回答:\n{summary}")
            } else {
                format!("確認質問への回答:\n{summary}")
            };
            let _ = self.post_user(&q.session_id, &user_body);
        }

        q.status = if skip { "skipped" } else { "answered" }.into();
        q.answers_summary = Some(summary.clone());
        q.answered_via = Some(answered_via.to_string());
        self.db(|s| clarify::upsert_question(s, q.clone()))?;
        self.emit(OrchestratorEvent::QuestionResolved {
            question_id: q.id.clone(),
            project_id: q.project_id.clone(),
            answered_via: answered_via.to_string(),
        });

        let via_note = if answered_via == "ntfy" {
            "📱 スマホ通知（ntfy）から回答を受信しました。\n\n"
        } else {
            ""
        };

        match q.kind {
            PendingQuestionKind::PrePlan => {
                let combined_request = if skip || summary.trim().is_empty() {
                    q.original_request.clone()
                } else {
                    format!(
                        "{}\n\n## 設計前の確認質問へのユーザー回答（必ず反映すること）\n{summary}",
                        q.original_request
                    )
                };
                let p = match self.create_plan_from_request(&q.project_id, Some(&q.session_id), &combined_request) {
                    Ok(p) => p,
                    Err(e) => {
                        // Roll back question status so the user can retry if plan generation fails.
                        q.status = "open".into();
                        q.answers_summary = None;
                        q.answered_via = None;
                        let _ = self.db(|s| clarify::upsert_question(s, q.clone()));
                        self.emit(OrchestratorEvent::QuestionOpened { question: q.clone() });
                        self.logger.log(
                            LogLevel::Error,
                            "orchestrator",
                            format!("回答後のプラン作成に失敗しました: {e}"),
                            Some(started.elapsed()),
                        );
                        return Err(e);
                    }
                };
                let mut body = render_plan_message(&p, &PlanDetails::from_plan(&p));
                for n in self.brain.take_notices() {
                    body.push_str(&format!("\n\n> ℹ️ {n}"));
                }
                let msg = self.post(&q.session_id, "plan", &body)?;
                self.logger.log(
                    LogLevel::Info,
                    "orchestrator",
                    format!("確認回答をもとにプランを作成しました（{}）", secs(started.elapsed())),
                    Some(started.elapsed()),
                );
                Ok((Some(p), msg))
            }
            PendingQuestionKind::ExecutionBlocker => {
                let answer_text = if summary.trim().is_empty() {
                    "デフォルトの方針で進めてください".to_string()
                } else {
                    summary.clone()
                };
                let mut updated_plan = None;
                if let (Some(plan_id), Some(part_key)) = (&q.plan_id, &q.part_key) {
                    if let Ok((p, _)) = self.mutate_part(plan_id, part_key, |pt| {
                        pt.status = PartStatus::Revising;
                        pt.review_feedback = Some(format!("ユーザーからの回答: {answer_text}"));
                        pt.pending_question_id = None;
                        pt.blocker_question = None;
                        pt.error = None;
                    }) {
                        updated_plan = Some(p);
                        self.part_signal.notify();
                    }
                }
                let msg = self.post(
                    &q.session_id,
                    "progress",
                    &format!("{via_note}💬 質問への回答を受け取り、保留していたパーツを再開します:\n{answer_text}"),
                )?;
                Ok((updated_plan, msg))
            }
        }
    }

    pub(crate) fn notify_question_async(&self, q: &PendingQuestion, project_name: &str) {
        if !self.config.notify.enabled || !self.config.notify.on_question {
            return;
        }
        let Some(client) = NtfyClient::from_settings(&self.config.notify) else {
            return;
        };
        let q = q.clone();
        let pname = project_name.to_string();
        let logger = self.logger.clone();
        std::thread::spawn(move || {
            match clarify::send_question_ntfy(&client, &q, &pname) {
                Ok(()) => logger.info("notify", format!("ntfy へ質問通知を送信しました（{}）", q.id)),
                Err(e) => logger.warn("notify", format!("ntfy 質問通知の送信に失敗: {e}")),
            }
        });
    }

    pub(crate) fn notify_part_review_async(&self, plan_id: &str, project_name: &str, part: &PartState) {
        if !self.config.notify.enabled || !self.config.notify.on_part_review {
            return;
        }
        let Some(client) = NtfyClient::from_settings(&self.config.notify) else {
            return;
        };
        let plan_id = plan_id.to_string();
        let pname = project_name.to_string();
        let part = part.clone();
        let logger = self.logger.clone();
        std::thread::spawn(move || {
            match clarify::send_part_review_ntfy(&client, &plan_id, &pname, &part) {
                Ok(()) => logger.info(
                    "notify",
                    format!("ntfy へパーツ確認待ち通知を送信しました（{}）", part.part_key),
                ),
                Err(e) => logger.warn("notify", format!("ntfy パーツ確認通知の送信に失敗: {e}")),
            }
        });
    }

    fn pick_investigation_worker(&self, text: &str) -> Option<WorkerKind> {
        if let Some(hint) = requested_worker_hint(text) {
            if self.config.enabled_workers.contains(&hint) && self.workers.get(hint).is_some() {
                return Some(hint);
            }
        }
        let router = WorkerRouter::new(self.config.enabled_workers.clone());
        let decision = router.route(&RoutingInput {
            title: "裏調査",
            instructions: text,
            kind: Some(TaskKind::Research),
            expected_paths: &[],
            previous: None,
        });
        if self.workers.get(decision.worker).is_some() {
            return Some(decision.worker);
        }
        WorkerKind::ALL
            .into_iter()
            .find(|w| self.workers.get(*w).is_some())
    }

    /// Execute a single-shot read-only background investigation subagent in a
    /// separate CLI process, track it in `active_agents`, persist a `WorkerRun`
    /// record and post the formatted report back into the originating chat.
    pub fn run_investigation(&self, req: &InvestigationRequest) -> Result<Message> {
        let project = self.db(|s| s.get_project(&req.project_id))?;
        let root = self.resolve_project_root(&project).ok_or_else(|| {
            OrchestratorError::Config(format!(
                "プロジェクト「{}」の作業ディレクトリ（root_path）が未設定か存在しません",
                project.name
            ))
        })?;
        let worker = req.worker;
        let runner = self
            .workers
            .get(worker)
            .ok_or_else(|| OrchestratorError::Config(format!("サブエージェント {worker} のランナーが設定されていません")))?;
        let short_topic = clip_one_line(&req.topic, 60);
        let source = format!("subagent:{worker}");
        let active_plan_line = self
            .active_plan(&project.id)?
            .map(|p| format!("{}（状態: {}）", p.goal, p.status))
            .unwrap_or_else(|| "なし".into());
        let daihon_line = self
            .daihon_brief_for(project.root_path.as_deref())
            .map(|d| d.headline())
            .unwrap_or_else(|| "情報なし".into());

        let prompt = format!(
            "# Kantoku 裏調査サブエージェントへの依頼\n\
             あなたは独立した別プロセスで動く調査サブエージェント（{worker}）です。\n\n\
             ## プロジェクト\n{} ({})\n\
             ## 現在のプラン（参考）\n{active_plan_line}\n\
             ## Daihon の現在地（参考）\n{daihon_line}\n\n\
             ## ユーザーからの調査依頼\n{}\n\n\
             ## 守るルール\n\
             - 原則としてリポジトリのファイルを編集・作成・削除しないこと（読み取り・検索・検証コマンド実行のみ）。\n\
             - 実際に確認した事実（ファイルパス・コマンド出力・終了コード）と推測を明確に分けること。\n\
             - 簡潔で読みやすい日本語 Markdown（結論 → 確認した根拠 → 必要なら次の提案）で報告すること。\n\
             - 最後に 1 行で `KANTOKU_SUMMARY: <調査の要点>` を出力すること。\n",
            project.name,
            root.display(),
            req.topic.trim(),
        );

        let run = self.db(|s| {
            s.start_worker_run_detailed(NewWorkerRun {
                project_id: project.id.clone(),
                plan_step_id: None,
                agent: worker.as_str().to_string(),
                prompt: prompt.clone(),
                workdir: Some(root.to_string_lossy().into_owned()),
                routing_reason: Some(format!("チャットからの裏調査サブエージェント: {short_topic}")),
                attempt: 1,
            })
        })?;

        let _guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Subagent,
            agent: worker.as_str().to_string(),
            log_source: source.clone(),
            project_id: Some(project.id.clone()),
            project_name: Some(project.name.clone()),
            task: format!("裏調査: {short_topic}"),
        });
        self.logger.info(
            &source,
            format!(
                "裏調査サブエージェント {worker} 起動: {short_topic}（タイムアウト {}s）",
                self.config.worker_timeout.as_secs()
            ),
        );

        let result = run_worker_with_logger(
            runner.as_ref(),
            &WorkerTask {
                worker,
                prompt,
                workdir: root,
                timeout: self.config.worker_timeout,
            },
            &self.logger,
            &source,
        );

        let took = Duration::from_millis(result.duration_ms);
        if result.success {
            self.logger.log(
                LogLevel::Info,
                &source,
                format!("裏調査サブエージェント {worker} 完了: exit {:?}（{}）", result.exit_code, secs(took)),
                Some(took),
            );
        } else {
            let tail = result
                .spawn_error
                .clone()
                .unwrap_or_else(|| tail_lines(&result.stderr, 3));
            self.logger.log(
                LogLevel::Error,
                &source,
                format!(
                    "裏調査サブエージェント {worker} {}: exit {:?}（{}）{}",
                    if result.timed_out { "タイムアウト" } else { "失敗" },
                    result.exit_code,
                    secs(took),
                    if tail.is_empty() { String::new() } else { format!(" — {tail}") }
                ),
                Some(took),
            );
        }
        drop(_guard);

        let summary = result
            .markers
            .summary
            .clone()
            .unwrap_or_else(|| tail_lines(&result.stdout, 3));
        self.db(|s| {
            s.complete_worker_run(
                &run.id,
                WorkerRunCompletion {
                    status: if result.success { "succeeded" } else { "failed" }.into(),
                    exit_code: result.exit_code.map(i64::from),
                    output_summary: Some(summary.clone()),
                    command: Some(result.command.clone()),
                    stdout: Some(result.stdout.clone()),
                    stderr: Some(result.stderr.clone()),
                    changed_files: result.changed_files.clone(),
                    duration_ms: Some(result.duration_ms as i64),
                },
            )
        })?;

        let report_body = format_investigation_report(worker, &short_topic, took, &result);
        self.log_event(
            &project.id,
            None,
            None,
            "subagent_investigation",
            &format!("裏調査（{worker}）: {short_topic} → {}", if result.success { "完了" } else { "失敗" }),
            Some(json!({"worker": worker, "run_id": run.id, "success": result.success, "duration_ms": result.duration_ms})),
        )?;
        self.post(&req.session_id, "chat", &report_body)
    }

    fn recent_conversation(&self, session_id: &str, n: usize) -> Result<Vec<(String, String)>> {
        let msgs = self.db(|s| s.list_messages(session_id))?;
        let msgs: Vec<_> = msgs.into_iter().filter(|m| m.kind != "qa").collect();
        let start = msgs.len().saturating_sub(n);
        Ok(msgs[start..]
            .iter()
            .map(|m| (m.role.clone(), m.content.clone()))
            .collect())
    }

    // -- cross-project Q&A --------------------------------------------------

    /// Answer a memory question from records only. With no matching record
    /// the brain is not consulted at all, so nothing can be fabricated.
    pub fn answer_question(&self, current_project_id: &str, question: &str) -> Result<QaAnswer> {
        let (current, projects, hits) = self.db(|s| {
            Ok((
                s.get_project(current_project_id)?,
                s.list_projects()?,
                s.search_cross_project(question, None, QA_LIMIT)?,
            ))
        })?;
        let unknown_project = parse_query(question).project_hint.filter(|hint| {
            let h = normalize_text(hint);
            !projects.iter().any(|p| {
                let n = normalize_text(&p.name);
                n == h || n.contains(&h) || h.contains(&n)
            })
        });
        if hits.is_empty() {
            return Ok(QaAnswer {
                found: false,
                answer: crate::llm::render_not_found_answer(question, unknown_project.as_deref()),
                citations: vec![],
                projects: vec![],
                unknown_project,
            });
        }
        let groups: Vec<QaProjectGroup> = group_by_project(&hits)
            .into_iter()
            .map(|g| QaProjectGroup {
                project_id: g.project_id.clone(),
                project_name: g.project_name.clone(),
                hits: g
                    .hits
                    .iter()
                    .map(|h| MemorySnippet::from_hit(h, Some(current_project_id)))
                    .collect(),
            })
            .collect();
        let req = QaRequest {
            question: question.to_string(),
            current_project_name: current.name.clone(),
            groups,
        };
        let draft = self
            .brain
            .answer_cross_project_qa(&req)
            .or_else(|_| DeterministicBrain::new().answer_cross_project_qa(&req))?;
        let mut cited: Vec<&crate::memory::SearchHit> = draft
            .cited_record_ids
            .iter()
            .filter_map(|id| hits.iter().find(|h| &h.id == id))
            .collect();
        cited.dedup_by(|a, b| a.id == b.id);
        let answer = if cited.is_empty() {
            // Ungrounded draft: replace with the grounded rendering.
            let (a, ids) = crate::llm::render_grounded_answer(question, &req.groups);
            cited = ids.iter().filter_map(|id| hits.iter().find(|h| &h.id == id)).collect();
            a
        } else {
            let mut a = draft.answer;
            if !cited.iter().all(|h| a.contains(&h.source_ref)) {
                a.push_str("\n\n---\n**参照した記録**\n");
                for h in &cited {
                    a.push_str(&format!(
                        "- プロジェクト「{}」の{}「{}」— 参照 `{}`\n",
                        h.project_name,
                        h.kind.label_ja(),
                        h.title,
                        h.source_ref
                    ));
                }
            }
            a
        };
        let citations: Vec<Citation> = cited
            .iter()
            .map(|h| Citation {
                record_id: h.id.clone(),
                kind: h.kind,
                project_id: h.project_id.clone(),
                project_name: h.project_name.clone(),
                session_id: h.session_id.clone(),
                title: h.title.clone(),
                source_ref: h.source_ref.clone(),
                recorded_at: h.recorded_at.clone(),
            })
            .collect();
        let mut projects_cited: Vec<String> = Vec::new();
        for c in &citations {
            if !projects_cited.contains(&c.project_name) {
                projects_cited.push(c.project_name.clone());
            }
        }
        Ok(QaAnswer {
            found: true,
            answer,
            citations,
            projects: projects_cited,
            unknown_project,
        })
    }

    // -- planning -----------------------------------------------------------

    /// Ask the brain for a plan grounded in recalled memories and Daihon
    /// state, route each step, and store it as `planning` (awaiting approval).
    pub fn create_plan_from_request(&self, project_id: &str, session_id: Option<&str>, request: &str) -> Result<Plan> {
        let project = self.db(|s| s.get_project(project_id))?;
        let resolved_root = self.resolve_project_root(&project);
        let bundle = self.db(|s| s.recall_for_project(project_id, request, RECALL_LIMIT))?;
        let memories = snippets_from_bundle(&bundle, project_id);
        let snapshot = resolved_root
            .as_deref()
            .and_then(|r| self.daihon_snapshot(r));
        let daihon = snapshot.as_ref().and_then(brief_of);
        let mut target_scenario_id = snapshot.as_ref().and_then(|s| {
            infer_target_scenario(request, &s.scenarios).or_else(|| {
                // Also match any existing Daihon scenario (even already-passed ones) when
                // its id or title is explicitly named in the user's request.
                s.scenarios
                    .iter()
                    .find(|sc| {
                        (!sc.id.trim().is_empty() && request.contains(sc.id.trim()))
                            || (!sc.title.trim().is_empty() && request.contains(sc.title.trim()))
                    })
                    .map(|sc| sc.id.clone())
            })
        });
        // Daihon is the source of truth: load check items from the targeted
        // existing Daihon scenario (if it has checks) instead of letting the
        // LLM invent or overwrite them.
        let daihon_source_caps: Vec<CapabilityItem> = snapshot
            .as_ref()
            .and_then(|snap| {
                target_scenario_id
                    .as_deref()
                    .and_then(|sid| snap.scenarios.iter().find(|sc| sc.id == sid))
            })
            .map(capabilities::capabilities_from_daihon_scenario)
            .filter(|caps| !caps.is_empty())
            .unwrap_or_default();
        let existing_capabilities: Vec<crate::llm::CapabilityDraft> = daihon_source_caps
            .iter()
            .map(|c| crate::llm::CapabilityDraft {
                daihon_check_id: c.daihon_check_id.clone(),
                title: c.title.clone(),
                mode: c.mode.clone(),
                manual_steps: c.manual_steps.clone(),
                manual_commands: c.manual_commands.clone(),
            })
            .collect();
        let conversation = match session_id {
            Some(sid) => self.recent_conversation(sid, 10)?,
            None => vec![],
        };
        let enriched_request = self.enrich_continuation_request(project_id, request, snapshot.as_ref());
        let req = PlanRequest {
            project_name: project.name.clone(),
            project_root: resolved_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| project.root_path.clone()),
            request: enriched_request,
            conversation,
            memories: memories.clone(),
            daihon: daihon.clone(),
            parallel_parts_mode: self.config.parallel_parts_mode,
            existing_capabilities,
        };
        let draft = self.brain.plan(&req)?;

        let router = self.worker_router();
        let steps: Vec<NewPlanStep> = draft
            .steps
            .iter()
            .map(|d| {
                let decision = router.route(&RoutingInput {
                    title: &d.title,
                    instructions: &d.instructions,
                    kind: d.kind,
                    expected_paths: &d.expected_paths,
                    previous: None,
                });
                let (worker, reason) = match d.recommended_worker {
                    Some(w) if w != decision.worker && self.config.enabled_workers.contains(&w) => (
                        w,
                        format!("俯瞰エージェントの推奨: {w}（{}）; ルーター評価: {}", w.strength_ja(), decision.reason),
                    ),
                    _ => (decision.worker, decision.reason),
                };
                eprintln!("[kantoku] routing 「{}」 → {worker}: {reason}", d.title);
                NewPlanStep {
                    title: d.title.clone(),
                    kind: Some(d.kind.unwrap_or(decision.task_kind).as_str().to_string()),
                    instructions: Some(d.instructions.clone()),
                    expected_paths: d.expected_paths.clone(),
                    assigned_agent: Some(worker.as_str().to_string()),
                    routing_reason: Some(reason),
                }
            })
            .collect();
        let has_decomposed_parts = self.config.parallel_parts_mode
            && draft
                .steps
                .iter()
                .any(|s| s.part_key.as_deref().is_some_and(|k| !k.trim().is_empty()));
        let execution_strategy = if has_decomposed_parts {
            ExecutionStrategy::ParallelParts
        } else {
            ExecutionStrategy::Sequential
        };
        let plan_capabilities = if !daihon_source_caps.is_empty() {
            // Preserve Daihon source-of-truth items untouched while attaching
            // any manual verification steps/commands the planner supplied for them.
            let mut merged = daihon_source_caps;
            for cap in &mut merged {
                if let Some(hint) = draft
                    .capabilities
                    .iter()
                    .find(|d| d.daihon_check_id == cap.daihon_check_id)
                {
                    if cap.manual_steps.is_empty() && !hint.manual_steps.is_empty() {
                        cap.manual_steps = hint.manual_steps.clone();
                    }
                    if cap.manual_commands.is_empty() && !hint.manual_commands.is_empty() {
                        cap.manual_commands = hint.manual_commands.clone();
                    }
                }
            }
            merged
        } else if draft.capabilities.is_empty() {
            // If the planner directly linked step capability_ids that belong to an
            // existing Daihon scenario, adopt that scenario as the authoritative source.
            let referenced_ids: Vec<&str> = draft
                .steps
                .iter()
                .flat_map(|st| st.capability_ids.iter().map(|s| s.as_str()))
                .filter(|s| !s.trim().is_empty())
                .collect();
            if !referenced_ids.is_empty() {
                if let Some(matched) = snapshot.as_ref().and_then(|snap| {
                    snap.scenarios.iter().find(|sc| {
                        let caps = capabilities::capabilities_from_daihon_scenario(sc);
                        !caps.is_empty()
                            && referenced_ids
                                .iter()
                                .all(|rid| caps.iter().any(|c| c.daihon_check_id == *rid))
                    })
                }) {
                    target_scenario_id = Some(matched.id.clone());
                    capabilities::capabilities_from_daihon_scenario(matched)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            capabilities::normalize_capabilities(
                draft
                    .capabilities
                    .iter()
                    .map(|c| {
                        let mut item = CapabilityItem::new(
                            c.daihon_check_id.clone(),
                            target_scenario_id.clone(),
                            c.title.clone(),
                            c.mode.clone(),
                            CapabilityOrigin::Proposed,
                        );
                        item.manual_steps = c.manual_steps.clone();
                        item.manual_commands = c.manual_commands.clone();
                        item
                    })
                    .collect(),
            )
        };
        let mut details = PlanDetails {
            verification_commands: draft.verification_commands.clone(),
            usage_commands: draft.usage_commands.clone(),
            command_purposes: draft.command_purposes.clone(),
            deliverable: draft.deliverable.clone(),
            memory_references: draft.memory_references.clone(),
            related_memories: memories,
            daihon_focus: daihon,
            brain: self.brain.name(),
            final_report: None,
            target_scenario_id,
            daihon_scenario_id: None,
            execution_strategy,
            max_parallel_workers: self.config.max_parallel_workers.clamp(1, 16),
            require_part_approval: self.config.require_part_approval,
            parts: Vec::new(),
            capabilities: plan_capabilities,
            progress_reports: Vec::new(),
            assumptions: draft.assumptions.clone(),
            effective_parallel_workers: None,
            parallel_fallback_reason: None,
        };
        let mut plan = self.db(|s| {
            for old in s.list_plans(project_id)? {
                if old.status == PlanStatus::Planning.as_str() {
                    s.set_plan_status(&old.id, PlanStatus::Superseded.as_str())?;
                }
            }
            s.create_detailed_plan(NewPlan {
                project_id: project_id.to_string(),
                session_id: session_id.map(str::to_string),
                goal: draft.goal.clone(),
                status: PlanStatus::Planning.as_str().to_string(),
                request: Some(request.to_string()),
                summary: Some(draft.summary.clone()),
                approach: Some(draft.approach.clone()),
                details_json: Some(details.to_json()),
                steps,
            })
        })?;
        if has_decomposed_parts {
            details.parts = parts::build_parts_from_drafts(&plan.steps, &draft.steps);
            plan = self.db(|s| {
                s.set_plan_details(&plan.id, &details.to_json())?;
                s.get_plan(&plan.id)
            })?;
        }
        self.log_event(
            project_id,
            Some(&plan.id),
            None,
            "plan_created",
            &format!("プラン作成（{} ステップ, brain={}）: {}", plan.steps.len(), self.brain.name(), plan.goal),
            Some(json!({"steps": plan.steps.iter().map(|s| json!({"title": s.title, "agent": s.assigned_agent, "routing_reason": s.routing_reason})).collect::<Vec<_>>()})),
        )?;
        self.persist_context(&plan.id)?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: plan.clone() });
        Ok(plan)
    }

    /// Edit proposed capability checklist items while a plan is awaiting
    /// user review (`planning`). Authoritative items loaded from an existing
    /// Daihon scenario (`origin == Daihon`) are preserved untouched so user
    /// scenarios are never overwritten.
    pub fn update_plan_capabilities(&self, plan_id: &str, capabilities: Vec<CapabilityItem>) -> Result<Plan> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        if plan.status != PlanStatus::Planning.as_str() {
            return Err(OrchestratorError::InvalidState(format!(
                "チェックリストを編集できるのは承認待ち（planning）のプランだけです（現在: {}）",
                plan.status
            )));
        }
        let updated = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            let existing_daihon: Vec<CapabilityItem> = d
                .capabilities
                .iter()
                .filter(|c| c.origin == CapabilityOrigin::Daihon)
                .cloned()
                .collect();
            let mut merged = existing_daihon;
            let existing_ids: std::collections::HashSet<String> =
                merged.iter().map(|c| c.daihon_check_id.clone()).collect();
            for mut item in capabilities {
                if item.origin == CapabilityOrigin::Daihon && existing_ids.contains(&item.daihon_check_id) {
                    continue;
                }
                item.origin = CapabilityOrigin::Proposed;
                merged.push(item);
            }
            d.capabilities = capabilities::normalize_capabilities(merged);
            s.set_plan_details(plan_id, &d.to_json())?;
            s.get_plan(plan_id)
        })?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: updated.clone() });
        Ok(updated)
    }

    /// Reconcile a plan's capability checklist against a Daihon snapshot.
    /// Only Daihon's watcher marking a check `Passed` (fresher than any linked
    /// part merge) promotes an item to `CapabilityStatus::Passed`.
    pub fn refresh_capabilities_from_daihon(
        &self,
        plan_id: &str,
        snapshot: &DaihonSnapshot,
        fresh_watch_started_at: Option<&str>,
    ) -> Result<Plan> {
        let now = Utc::now().to_rfc3339();
        let (updated, changed) = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            if d.capabilities.is_empty() {
                return Ok((p, false));
            }
            let before = d.capabilities.clone();
            let target_sid = d
                .daihon_scenario_id
                .clone()
                .or_else(|| d.target_scenario_id.clone());
            capabilities::recompute_capability_statuses(
                &mut d.capabilities,
                &d.parts,
                Some(snapshot),
                target_sid.as_deref(),
                &now,
                fresh_watch_started_at,
            );
            if d.capabilities == before {
                return Ok((p, false));
            }
            s.set_plan_details(plan_id, &d.to_json())?;
            Ok((s.get_plan(plan_id)?, true))
        })?;
        if changed {
            self.emit(OrchestratorEvent::PlanUpdated { plan: updated.clone() });
        }
        Ok(updated)
    }

    /// Record the user's manual verification result (`passed` / `failed` +
    /// optional reason) for a capability item. Updates Daihon via `daihon check`
    /// (keeping Daihon as the single source of truth), refreshes the plan's
    /// capability statuses, and emits `PlanUpdated`.
    pub fn mark_manual_capability(
        &self,
        plan_id: &str,
        daihon_check_id: &str,
        passed: bool,
        reason: Option<&str>,
    ) -> Result<Plan> {
        let (plan, project) = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let proj = s.get_project(&p.project_id)?;
            Ok((p, proj))
        })?;
        let root = self.resolve_project_root(&project).ok_or_else(|| {
            OrchestratorError::InvalidState(
                "プロジェクトのリポジトリパスが設定されていないため、Daihon チェックを更新できません".into(),
            )
        })?;
        let details = PlanDetails::from_plan(&plan);
        let cap = details
            .capabilities
            .iter()
            .find(|c| c.daihon_check_id == daihon_check_id)
            .ok_or_else(|| {
                OrchestratorError::InvalidState(format!(
                    "できること項目 `{daihon_check_id}` が見つかりません"
                ))
            })?;
        let mut scenario_id = cap
            .daihon_scenario_id
            .clone()
            .or_else(|| details.daihon_scenario_id.clone())
            .or_else(|| details.target_scenario_id.clone());
        if scenario_id.is_none() {
            if let Some(snap) = self.daihon_snapshot(&root) {
                scenario_id = snap
                    .scenarios
                    .iter()
                    .find(|sc| {
                        sc.steps
                            .iter()
                            .flat_map(|st| st.checks.iter())
                            .any(|ch| ch.id == daihon_check_id)
                    })
                    .map(|sc| sc.id.clone());
            }
        }
        let scenario_id = scenario_id.ok_or_else(|| {
            OrchestratorError::InvalidState(format!(
                "`{daihon_check_id}` が紐づく Daihon シナリオ ID が見つかりません"
            ))
        })?;

        let now = Utc::now().to_rfc3339();
        let mut env = Vec::new();
        let daihon_notify_active = self.config.notify.enabled && self.config.notify.on_daihon_pass;
        if daihon_notify_active {
            if let Some(topic) = self.config.notify.resolve_topic(&system_env) {
                env.push((DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
            }
        }
        self.daihon_client(&root)
            .mark_check(
                &scenario_id,
                daihon_check_id,
                passed,
                reason,
                !daihon_notify_active,
                &env,
            )
            .map_err(|e| OrchestratorError::InvalidState(format!("Daihon チェックの更新に失敗しました: {e}")))?;

        let snap = self.daihon_snapshot(&root);
        let updated = if let Some(s) = &snap {
            let _ = self.record_daihon(&plan, s);
            self.refresh_capabilities_from_daihon(plan_id, s, Some(&now))?
        } else {
            self.db(|s| s.get_plan(plan_id))?
        };
        let verdict_ja = if passed { "確認OK（通った）" } else { "NG（要修正）" };
        let reason_suffix = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| format!(" — {r}"))
            .unwrap_or_default();
        self.logger.info(
            "daihon",
            format!("手動確認を記録: `{scenario_id}` / `{daihon_check_id}` → {verdict_ja}{reason_suffix}"),
        );
        let _ = self.log_event(
            &plan.project_id,
            Some(plan_id),
            None,
            "manual_check_recorded",
            &format!("手動確認 `{daihon_check_id}`「{}」: {verdict_ja}{reason_suffix}", cap.title),
            Some(json!({
                "scenario_id": scenario_id,
                "check_id": daihon_check_id,
                "passed": passed,
                "reason": reason,
            })),
        );
        if let Some(sid) = &plan.session_id {
            let icon = if passed { "✅" } else { "❌" };
            let _ = self.post(
                sid,
                "progress",
                &format!("{icon} 手動確認 `{daihon_check_id}`「{}」を **{verdict_ja}** として Daihon に記録しました{reason_suffix}", cap.title),
            );
        }
        Ok(updated)
    }

    /// Update any Daihon check directly (used from the Daihon view) and sync
    /// matching plans' capability statuses.
    pub fn mark_daihon_check(
        &self,
        project_id: &str,
        scenario_id: &str,
        check_id: &str,
        passed: bool,
        reason: Option<&str>,
    ) -> Result<DaihonSnapshot> {
        let project = self.db(|s| s.get_project(project_id))?;
        let root = self.resolve_project_root(&project).ok_or_else(|| {
            OrchestratorError::InvalidState("このプロジェクトにはリポジトリのパスが設定されていません".into())
        })?;
        let now = Utc::now().to_rfc3339();
        let mut env = Vec::new();
        let daihon_notify_active = self.config.notify.enabled && self.config.notify.on_daihon_pass;
        if daihon_notify_active {
            if let Some(topic) = self.config.notify.resolve_topic(&system_env) {
                env.push((DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
            }
        }
        self.daihon_client(&root)
            .mark_check(scenario_id, check_id, passed, reason, !daihon_notify_active, &env)
            .map_err(|e| OrchestratorError::InvalidState(format!("Daihon チェックの更新に失敗しました: {e}")))?;

        let snap = self
            .daihon_client(&root)
            .snapshot()
            .map_err(|e| OrchestratorError::InvalidState(format!("Daihon 状態の再読込に失敗しました: {e}")))?;
        if let Ok(plans) = self.db(|s| s.list_plans(project_id)) {
            for p in plans {
                let d = PlanDetails::from_plan(&p);
                let matches_plan = d.daihon_scenario_id.as_deref() == Some(scenario_id)
                    || d.target_scenario_id.as_deref() == Some(scenario_id)
                    || d.capabilities.iter().any(|c| {
                        c.daihon_check_id == check_id
                            && (c.daihon_scenario_id.is_none()
                                || c.daihon_scenario_id.as_deref() == Some(scenario_id))
                    });
                if matches_plan {
                    let _ = self.refresh_capabilities_from_daihon(&p.id, &snap, Some(&now));
                }
            }
        }
        let verdict_ja = if passed { "確認OK（通った）" } else { "NG" };
        self.logger.info(
            "daihon",
            format!("手動確認を記録: `{scenario_id}` / `{check_id}` → {verdict_ja}"),
        );
        Ok(snap)
    }

    /// Generate concrete human verification steps and copyable commands for a
    /// `[manual]` capability on demand (useful for plans created before
    /// `manual_steps` was populated) and persist them onto the plan.
    pub fn generate_manual_guide(&self, plan_id: &str, daihon_check_id: &str) -> Result<Plan> {
        let (plan, project) = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let proj = s.get_project(&p.project_id)?;
            Ok((p, proj))
        })?;
        let details = PlanDetails::from_plan(&plan);
        let cap = details
            .capabilities
            .iter()
            .find(|c| c.daihon_check_id == daihon_check_id)
            .ok_or_else(|| {
                OrchestratorError::InvalidState(format!(
                    "できること項目 `{daihon_check_id}` が見つかりません"
                ))
            })?;
        let resolved_root = self.resolve_project_root(&project);
        let linked_parts: Vec<String> = details
            .parts
            .iter()
            .filter(|p| p.capability_ids.iter().any(|id| id == daihon_check_id))
            .map(|p| {
                let mut line = format!("- `{}`（{}）: 状態={}", p.part_key, p.title, p.status.as_str());
                if let Some(sum) = p.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    line.push_str(&format!(" / 要約: {sum}"));
                }
                if !p.acceptance_criteria.is_empty() {
                    line.push_str(&format!(" / 受け入れ基準: {}", p.acceptance_criteria.join("・")));
                }
                line
            })
            .collect();
        let mut changed_files: Vec<String> = Vec::new();
        for p in details
            .parts
            .iter()
            .filter(|p| p.capability_ids.iter().any(|id| id == daihon_check_id))
        {
            for cf in &p.changed_files {
                if !changed_files.contains(&cf.path) {
                    changed_files.push(cf.path.clone());
                }
            }
        }
        let _guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Overseer,
            agent: self.brain.name(),
            log_source: "overseer".into(),
            project_id: Some(project.id.clone()),
            project_name: Some(project.name.clone()),
            task: format!("手動確認手順の生成（{daihon_check_id}）"),
        });
        self.logger.info(
            "overseer",
            format!("手動確認 `{daihon_check_id}`「{}」の確認手順を生成します", cap.title),
        );
        let guide = self.brain.generate_manual_guide(&ManualGuideRequest {
            project_name: project.name.clone(),
            project_root: resolved_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| project.root_path.clone()),
            plan_goal: plan.goal.clone(),
            plan_approach: plan.approach.clone().unwrap_or_default(),
            check_id: cap.daihon_check_id.clone(),
            check_title: cap.title.clone(),
            linked_parts,
            usage_commands: details.usage_commands.clone(),
            changed_files,
        })?;
        let updated = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            if let Some(c) = d
                .capabilities
                .iter_mut()
                .find(|c| c.daihon_check_id == daihon_check_id)
            {
                c.manual_steps = guide.steps.clone();
                c.manual_commands = guide.commands.clone();
            }
            s.set_plan_details(plan_id, &d.to_json())?;
            s.get_plan(plan_id)
        })?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: updated.clone() });
        Ok(updated)
    }

    /// Immediately dispatch a non-blocking `daihon watch` request as soon as
    /// one or more capabilities enter `VerifyPending` (without waiting for the
    /// rest of the plan to finish).
    pub(super) fn request_immediate_daihon_verification(
        &self,
        plan_id: &str,
        root: &Path,
        scenario_id: Option<String>,
        capability_ids: Vec<String>,
    ) {
        if capability_ids.is_empty() {
            return;
        }
        let requested_at = Utc::now().to_rfc3339();
        let updated = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            for cap in &mut d.capabilities {
                if capability_ids.contains(&cap.daihon_check_id) {
                    cap.verify_requested_at = Some(requested_at.clone());
                    if cap.verify_pending_since.is_none() {
                        cap.verify_pending_since = Some(requested_at.clone());
                    }
                }
            }
            s.set_plan_details(plan_id, &d.to_json())?;
            s.get_plan(plan_id)
        });
        if let Ok(plan) = updated {
            self.emit(OrchestratorEvent::CapabilityVerifyRequested {
                plan_id: plan_id.to_string(),
                scenario_id: scenario_id.clone(),
                capability_ids: capability_ids.clone(),
            });
            self.emit(OrchestratorEvent::PlanUpdated { plan: plan.clone() });
            let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
            let _ = self.log_event(
                &plan.project_id,
                Some(plan_id),
                None,
                "capability_verify_requested",
                &format!(
                    "検証待ち項目（{}）の即時検証を Daihon へ依頼",
                    capability_ids.join(", ")
                ),
                Some(json!({ "scenario_id": scenario_id, "capability_ids": capability_ids })),
            );
            self.logger.info(
                "daihon",
                format!(
                    "できること項目（{}）が検証待ちになったため、Daihon へ即時検証を依頼します",
                    capability_ids.join(", ")
                ),
            );

            // Spawn background watcher immediately without blocking peer parts.
            let store = self.store.clone();
            let sink = self.sink.clone();
            let logger = self.logger.clone();
            let active_agents = self.active_agents.clone();
            let watch_lock = self.verify_watch_lock.clone();
            let config = self.config.clone();
            let root_buf = root.to_path_buf();
            let plan_id_owned = plan_id.to_string();
            let project_id = plan.project_id.clone();
            let cap_ids = capability_ids;

            std::thread::spawn(move || {
                let _lock = watch_lock.lock();
                let watch_started_at = Utc::now().to_rfc3339();
                let _guard = active_agents.register(ActiveAgentSpec {
                    role: AgentRole::Daihon,
                    agent: "daihon".into(),
                    log_source: "daihon".into(),
                    project_id: Some(project_id.clone()),
                    project_name,
                    task: format!("Daihon 即時検証（{}）", cap_ids.join(", ")),
                });
                let client = DaihonClient::new(&root_buf)
                    .with_binary(&config.daihon_binary)
                    .with_mode(config.daihon_mode)
                    .with_timeouts(Duration::from_secs(20), config.worker_timeout);
                let mut watch_env = Vec::new();
                let notify_active = config.notify.enabled && config.notify.on_daihon_pass;
                if notify_active {
                    if let Some(topic) = config.notify.resolve_topic(&system_env) {
                        watch_env.push((DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
                    }
                }
                let watch_res = client.watch_with_progress(
                    &WatchOptions {
                        scenario: scenario_id.clone(),
                        dry_run_notify: !notify_active,
                        env: watch_env,
                    },
                    &mut |p| match p {
                        crate::process::ProcessProgress::Heartbeat { elapsed } => {
                            logger.log(
                                LogLevel::Info,
                                "daihon",
                                format!("Daihon 即時検証中（{}・{} 経過）", cap_ids.join(", "), secs(elapsed)),
                                Some(elapsed),
                            );
                        }
                        crate::process::ProcessProgress::Stdout { line, elapsed } => {
                            if !line.trim().is_empty() {
                                logger.log(LogLevel::Info, "daihon", line.trim(), Some(elapsed));
                            }
                        }
                        crate::process::ProcessProgress::Stderr { line, elapsed } => {
                            if !line.trim().is_empty() {
                                logger.log(LogLevel::Info, "daihon", format!("stderr: {}", line.trim()), Some(elapsed));
                            }
                        }
                    },
                );
                match &watch_res {
                    Ok(o) => logger.info(
                        "daihon",
                        format!("Daihon 即時検証完了（{}）: exit {:?}", cap_ids.join(", "), o.exit_code),
                    ),
                    Err(e) => logger.warn(
                        "daihon",
                        format!("Daihon 即時検証を実行できませんでした（{}）: {e}", cap_ids.join(", ")),
                    ),
                }
                let Ok(snap) = client.snapshot() else {
                    return;
                };
                let now = Utc::now().to_rfc3339();
                let updated_plan = store.lock().ok().and_then(|s| {
                    let p = s.get_plan(&plan_id_owned).ok()?;
                    let mut d = PlanDetails::from_plan(&p);
                    if d.capabilities.is_empty() {
                        return None;
                    }
                    let target_sid = d
                        .daihon_scenario_id
                        .clone()
                        .or_else(|| d.target_scenario_id.clone())
                        .or_else(|| scenario_id.clone());
                    let watch_ts = watch_res.is_ok().then_some(watch_started_at.as_str());
                    capabilities::recompute_capability_statuses(
                        &mut d.capabilities,
                        &d.parts,
                        Some(&snap),
                        target_sid.as_deref(),
                        &now,
                        watch_ts,
                    );
                    s.set_plan_details(&plan_id_owned, &d.to_json()).ok()?;
                    s.get_plan(&plan_id_owned).ok()
                });
                if let Some(p) = updated_plan {
                    sink.emit(&OrchestratorEvent::PlanUpdated { plan: p });
                }
            });
        }
    }

    /// `planning` → `approved`. Nothing runs before this.
    pub fn approve_plan(&self, plan_id: &str) -> Result<Plan> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        if plan.status != PlanStatus::Planning.as_str() {
            return Err(OrchestratorError::InvalidState(format!(
                "承認できるのは承認待ち（planning）のプランだけです（現在: {}）",
                plan.status
            )));
        }
        let plan = self.db(|s| s.set_plan_status(plan_id, PlanStatus::Approved.as_str()))?;
        self.log_event(&plan.project_id, Some(plan_id), None, "plan_approved", "ユーザーがプランを承認", None)?;
        let plan = self.auto_sync_daihon(plan)?;
        self.persist_context(plan_id)?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: plan.clone() });
        Ok(plan)
    }

    pub fn approve_and_run_plan(&self, plan_id: &str) -> Result<RunOutcome> {
        self.approve_plan(plan_id)?;
        self.run_plan(plan_id)
    }

    // -- context ------------------------------------------------------------

    pub fn overseer_context(&self, plan_id: &str) -> Result<OverseerContext> {
        let (plan, project, runs, events) = self.db(|s| {
            let plan = s.get_plan(plan_id)?;
            let project = s.get_project(&plan.project_id)?;
            let runs = s.list_worker_runs(&plan.project_id, Some(plan_id))?;
            let events = s.list_events(plan_id)?;
            Ok((plan, project, runs, events))
        })?;
        let details = PlanDetails::from_plan(&plan);
        let step_summaries = plan
            .steps
            .iter()
            .filter(|s| s.status == "completed")
            .map(|s| {
                let changed = runs
                    .iter()
                    .filter(|r| r.plan_step_id.as_deref() == Some(s.id.as_str()))
                    .flat_map(|r| r.changed_files.iter().map(|c| c.path.clone()))
                    .fold(Vec::<String>::new(), |mut acc, p| {
                        if !acc.contains(&p) {
                            acc.push(p);
                        }
                        acc
                    });
                StepSummaryEntry {
                    position: s.position,
                    title: s.title.clone(),
                    worker: s.assigned_agent.clone(),
                    summary: s.result_summary.clone().unwrap_or_default(),
                    changed_files: changed,
                }
            })
            .collect();
        let course_corrections = events
            .iter()
            .filter(|e| e.kind == "course_correction")
            .filter_map(|e| e.payload.as_deref().and_then(|p| serde_json::from_str::<CourseCorrection>(p).ok()))
            .map(|c| CorrectionBrief {
                step_position: c.step_position,
                attempt: c.attempt,
                summary: c.chat_summary(None),
            })
            .collect();
        Ok(OverseerContext {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            project_root: project.root_path.clone(),
            plan_id: plan.id.clone(),
            plan_status: plan.status.clone(),
            original_request: plan.request.clone().unwrap_or_else(|| plan.goal.clone()),
            approved_plan: ApprovedPlanView {
                goal: plan.goal.clone(),
                summary: plan.summary.clone().unwrap_or_default(),
                approach: plan.approach.clone().unwrap_or_default(),
                steps: plan
                    .steps
                    .iter()
                    .map(|s| StepState {
                        position: s.position,
                        title: s.title.clone(),
                        kind: s.kind.clone(),
                        worker: s.assigned_agent.clone(),
                        status: s.status.clone(),
                        routing_reason: s.routing_reason.clone(),
                        attempts: s.attempts,
                    })
                    .collect(),
            },
            step_summaries,
            related_memories: details.related_memories,
            memory_references: details.memory_references,
            daihon_focus: details.daihon_focus,
            daihon_scenario_id: details.daihon_scenario_id,
            course_corrections,
        })
    }

    pub fn context_dump_path(&self, plan_id: &str) -> PathBuf {
        self.config.state_dir.join("contexts").join(format!("{plan_id}.json"))
    }

    /// Write the structured context dump (also readable after a restart).
    fn persist_context(&self, plan_id: &str) -> Result<OverseerContext> {
        let ctx = self.overseer_context(plan_id)?;
        let path = self.context_dump_path(plan_id);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| OrchestratorError::Config(format!("cannot create {}: {e}", dir.display())))?;
        }
        let json = serde_json::to_string_pretty(&ctx).map_err(|e| OrchestratorError::Config(e.to_string()))?;
        std::fs::write(&path, json)
            .map_err(|e| OrchestratorError::Config(format!("cannot write {}: {e}", path.display())))?;
        Ok(ctx)
    }

    // -- autonomous execution ----------------------------------------------

    /// Execute an approved plan to completion without human relay. Also
    /// supports resuming an interrupted `executing` / `verifying` / `failed` /
    /// `needs_attention` plan from its first non-completed step.
    pub fn run_plan(&self, plan_id: &str) -> Result<RunOutcome> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        let resuming = matches!(
            plan.status.as_str(),
            "executing" | "verifying" | "failed" | "needs_attention"
        );
        match plan.status.as_str() {
            "approved" | "executing" | "verifying" | "failed" | "needs_attention" => {}
            "planning" => {
                return Err(OrchestratorError::InvalidState(
                    "このプランはまだ承認されていません。承認するまで作業エージェントは起動しません。".into(),
                ))
            }
            other => {
                return Err(OrchestratorError::InvalidState(format!(
                    "このプランは実行できる状態ではありません（現在: {other}）"
                )))
            }
        }
        let project = self.db(|s| s.get_project(&plan.project_id))?;
        let root = self.resolve_project_root(&project).ok_or_else(|| {
            OrchestratorError::Config(format!(
                "プロジェクト「{}」の作業ディレクトリ（root_path）が未設定か存在しません",
                project.name
            ))
        })?;
        let session_id = match &plan.session_id {
            Some(s) => s.clone(),
            None => self.ensure_session(&project.id, None)?.id,
        };
        if resuming {
            // Reset interrupted `running` / `failed` steps to `pending` while
            // keeping already `completed` steps intact.
            let done = plan.steps.iter().filter(|s| s.status == "completed").count();
            let total = plan.steps.len();
            self.db(|s| {
                for step in &plan.steps {
                    if step.status == "running" || step.status == "failed" {
                        s.update_step(
                            &step.id,
                            StepUpdate {
                                status: Some("pending".into()),
                                ..Default::default()
                            },
                        )?;
                    }
                }
                Ok(())
            })?;
            let msg = format!("🔄 中断していた自律実行を再開します（完了済み {done}/{total} ステップ）");
            self.logger.info("orchestrator", &msg);
            self.log_event(&plan.project_id, Some(plan_id), None, "plan_resumed", &msg, None)?;
            self.post(&session_id, "progress", &msg)?;
        }
        let plan = self.set_status(&plan, PlanStatus::Executing)?;
        let details = PlanDetails::from_plan(&plan);
        let focus = details.daihon_focus.as_ref().and_then(|d| d.scenario_id.clone());

        let mut prev_snap = self.daihon_snapshot(&root);
        if let Some(s) = &prev_snap {
            self.record_daihon(&plan, s)?;
        }
        let mut corrections = Vec::new();
        let total = plan.steps.len();
        if details.execution_strategy == ExecutionStrategy::ParallelParts && !details.parts.is_empty() {
            if let Err(reason) = self.execute_parallel_parts(&plan, &root, &session_id, resuming)? {
                return self.fail_plan(&plan, &session_id, &reason, corrections);
            }
        } else {
            for step in plan.steps.iter().filter(|s| s.status != "completed") {
                if let StepExit::Failed(reason) = self.execute_step(
                    &plan,
                    &step.id,
                    total,
                    &root,
                    &mut prev_snap,
                    &session_id,
                    focus.as_deref(),
                    &mut corrections,
                )? {
                    return self.fail_plan(&plan, &session_id, &reason, corrections);
                }
            }
        }

        // Verification (+ one fix-up round when something fails).
        self.set_status(&plan, PlanStatus::Verifying)?;
        let (mut results, mut skipped, mut manual_usage) = self.verify(&plan, &root)?;
        let mut fix_rounds = 0;
        while results.iter().any(|r| !r.success) && fix_rounds < self.config.max_fix_rounds {
            fix_rounds += 1;
            let failing: Vec<String> = results
                .iter()
                .filter(|r| !r.success)
                .map(|r| format!("`{}` → exit {:?}: {}", r.command, r.exit_code, r.stderr_tail.replace('\n', " / ")))
                .collect();
            let fix = self.db(|s| {
                s.append_plan_step(
                    &plan.id,
                    NewPlanStep {
                        title: "検証失敗の修正".into(),
                        kind: Some(TaskKind::Fix.as_str().into()),
                        instructions: Some(format!(
                            "成果物の自動検証で次のコマンドが失敗しました。原因を特定して修正し、全て exit 0 で通るようにしてください。\n{}",
                            failing.join("\n")
                        )),
                        expected_paths: vec![],
                        assigned_agent: Some(WorkerKind::Codex.as_str().into()),
                        routing_reason: Some("検証失敗の差分修正 → codex（検証・テスト・差分修正に強い）".into()),
                    },
                )
            })?;
            let total = total + fix_rounds as usize;
            if let StepExit::Failed(reason) =
                self.execute_step(&plan, &fix.id, total, &root, &mut prev_snap, &session_id, focus.as_deref(), &mut corrections)?
            {
                return self.fail_plan(&plan, &session_id, &reason, corrections);
            }
            (results, skipped, manual_usage) = self.verify(&plan, &root)?;
        }

        let mut total_steps = total + fix_rounds as usize;
        let watch_note = if self.config.daihon_watch_after_plan {
            let (mut note, mut snap_after) = self.daihon_watch(&plan, &root, focus.as_deref())?;
            let mut daihon_rounds = 0;
            while daihon_rounds < self.config.max_daihon_fix_rounds {
                let Some(stop) = snap_after
                    .as_ref()
                    .and_then(|s| daihon_stopped_auto_check(s, focus.as_deref()))
                else {
                    break;
                };
                daihon_rounds += 1;
                let progress_msg = format!(
                    "🔁 Daihon 見張りが Step {}（`{}`）で停止したため、不足機能を自動で実装して再見張りします（ラウンド {}/{}）",
                    stop.step_number,
                    stop.check_id,
                    daihon_rounds,
                    self.config.max_daihon_fix_rounds
                );
                self.logger.info("orchestrator", &progress_msg);
                self.post(&session_id, "progress", &progress_msg)?;
                let reason_line = stop
                    .reason
                    .as_deref()
                    .map(|r| format!("\n停止理由: {r}"))
                    .unwrap_or_default();
                let fix = self.db(|s| {
                    s.append_plan_step(
                        &plan.id,
                        NewPlanStep {
                            title: format!("Daihon 停止箇所の解消: Step {} ({})", stop.step_number, stop.check_id),
                            kind: Some(TaskKind::Implement.as_str().into()),
                            instructions: Some(format!(
                                "Daihon のシナリオ `{}`（{}）の見張り結果、次の自動チェック項目で停止しました。\n\
                                 対象ステップ: Step {} ({})\n\
                                 未通過チェック: {} — {}{reason_line}\n\n\
                                 リポジトリの現状を確認し、未実装・未接続のコードや CLI・テストを実装・修正して、このチェック項目が自動で通る状態にしてください。",
                                stop.scenario_id,
                                stop.scenario_title,
                                stop.step_number,
                                stop.step_title,
                                stop.check_id,
                                stop.check_description,
                            )),
                            expected_paths: vec![],
                            assigned_agent: Some(WorkerKind::Claude.as_str().into()),
                            routing_reason: Some("Daihon 未達チェック項目の実装・解消 → claude（設計・複数ファイル実装に強い）".into()),
                        },
                    )
                })?;
                total_steps += 1;
                self.set_status(&plan, PlanStatus::Executing)?;
                if let StepExit::Failed(reason) = self.execute_step(
                    &plan,
                    &fix.id,
                    total_steps,
                    &root,
                    &mut prev_snap,
                    &session_id,
                    focus.as_deref(),
                    &mut corrections,
                )? {
                    return self.fail_plan(&plan, &session_id, &reason, corrections);
                }
                self.set_status(&plan, PlanStatus::Verifying)?;
                (results, skipped, manual_usage) = self.verify(&plan, &root)?;
                let (next_note, next_snap) = self.daihon_watch(&plan, &root, focus.as_deref())?;
                note = next_note;
                snap_after = next_snap;
            }
            Some(note)
        } else {
            None
        };

        let report = self.compose_report(plan_id, &results, &skipped, &manual_usage, &corrections, watch_note)?;
        let final_status = if report.status == "verified" || report.status == "unverified" {
            PlanStatus::Completed
        } else {
            PlanStatus::NeedsAttention
        };
        self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            d.final_report = Some(report.clone());
            s.set_plan_details(plan_id, &d.to_json())
        })?;
        let plan = self.set_status(&plan, final_status)?;
        self.log_event(
            &plan.project_id,
            Some(plan_id),
            None,
            "final_report",
            &format!("完了レポート（{}）", report.status),
            Some(serde_json::to_value(&report).unwrap_or_default()),
        )?;
        self.post(&session_id, "report", &report.markdown)?;
        self.persist_context(plan_id)?;
        self.emit(OrchestratorEvent::PlanCompleted {
            plan_id: plan_id.to_string(),
            report: report.clone(),
        });
        let worker_runs = self.db(|s| s.list_worker_runs(&plan.project_id, Some(plan_id)))?;
        Ok(RunOutcome {
            plan,
            report: Some(report),
            corrections,
            worker_runs,
            failure: None,
        })
    }

    fn set_status(&self, plan: &Plan, status: PlanStatus) -> Result<Plan> {
        let p = self.db(|s| s.set_plan_status(&plan.id, status.as_str()))?;
        self.log_event(&plan.project_id, Some(&plan.id), None, "plan_status", status.as_str(), None)?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: p.clone() });
        Ok(p)
    }

    fn fail_plan(
        &self,
        plan: &Plan,
        session_id: &str,
        reason: &str,
        corrections: Vec<CourseCorrection>,
    ) -> Result<RunOutcome> {
        let p = self.set_status(plan, PlanStatus::Failed)?;
        self.post(
            session_id,
            "progress",
            &format!("⛔ 自律実行を停止しました: {reason}\n軌道修正の上限に達したため、状況を確認のうえ指示をください。"),
        )?;
        self.persist_context(&plan.id)?;
        self.emit(OrchestratorEvent::PlanFailed {
            plan_id: plan.id.clone(),
            reason: reason.to_string(),
        });
        let worker_runs = self.db(|s| s.list_worker_runs(&plan.project_id, Some(&plan.id)))?;
        Ok(RunOutcome {
            plan: p,
            report: None,
            corrections,
            worker_runs,
            failure: Some(reason.to_string()),
        })
    }

    fn record_daihon(&self, plan: &Plan, snap: &DaihonSnapshot) -> Result<DaihonBrief> {
        let brief = brief_from_snapshot(snap);
        let headline = brief.headline();
        self.log_event(
            &plan.project_id,
            Some(&plan.id),
            None,
            "daihon_snapshot",
            &format!(
                "Daihon（{}）: {}{}",
                brief.source,
                headline,
                if brief.drift_warnings.is_empty() {
                    String::new()
                } else {
                    format!(" / {}", brief.drift_warnings.join(" / "))
                }
            ),
            Some(serde_json::to_value(&brief).unwrap_or_default()),
        )?;
        self.emit(OrchestratorEvent::DaihonChecked {
            plan_id: plan.id.clone(),
            headline,
            drift_warnings: snap.drift_warnings.len(),
        });
        Ok(brief)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_step(
        &self,
        plan: &Plan,
        step_id: &str,
        total: usize,
        root: &Path,
        prev_snap: &mut Option<DaihonSnapshot>,
        session_id: &str,
        focus: Option<&str>,
        corrections: &mut Vec<CourseCorrection>,
    ) -> Result<StepExit> {
        let router = WorkerRouter::new(self.config.enabled_workers.clone());
        let max = self.config.max_course_corrections;
        let mut attempt: u32 = 0;
        let mut previous: Option<PreviousAttempt> = None;
        let mut correction: Option<CourseCorrection> = None;
        loop {
            let step = self.db(|s| s.get_plan_step(step_id))?;
            let kind = step.kind.as_deref().and_then(TaskKind::parse);
            let planned = step.assigned_agent.as_deref().and_then(WorkerKind::parse);
            let (worker, reason) = match (attempt, planned) {
                (0, Some(w)) if self.workers.get(w).is_some() => (
                    w,
                    step.routing_reason.clone().unwrap_or_else(|| "承認済みプランの割り当て".into()),
                ),
                _ => {
                    let d = router.route(&RoutingInput {
                        title: &step.title,
                        instructions: step.instructions.as_deref().unwrap_or(""),
                        kind,
                        expected_paths: &step.expected_paths,
                        previous: previous.clone(),
                    });
                    (d.worker, d.reason)
                }
            };
            let runner = self
                .workers
                .get(worker)
                .ok_or_else(|| OrchestratorError::Config(format!("作業エージェント {worker} のランナーが設定されていません")))?;
            let ctx = self.overseer_context(&plan.id)?;
            let prompt = build_worker_prompt(&ctx, &step, total, worker, correction.as_ref());
            let step = self.db(|s| {
                s.update_step(
                    step_id,
                    StepUpdate {
                        status: Some("running".into()),
                        assigned_agent: Some(worker.as_str().into()),
                        routing_reason: Some(reason.clone()),
                        attempts: Some(attempt as i64 + 1),
                        ..Default::default()
                    },
                )
            })?;
            let run = self.db(|s| {
                s.start_worker_run_detailed(NewWorkerRun {
                    project_id: plan.project_id.clone(),
                    plan_step_id: Some(step_id.to_string()),
                    agent: worker.as_str().to_string(),
                    prompt: prompt.clone(),
                    workdir: Some(root.to_string_lossy().into_owned()),
                    routing_reason: Some(reason.clone()),
                    attempt: attempt as i64 + 1,
                })
            })?;
            eprintln!(
                "[kantoku] Step {}/{} 「{}」 attempt {} → {worker}: {reason}",
                step.position,
                total,
                step.title,
                attempt + 1
            );
            self.log_event(
                &plan.project_id,
                Some(&plan.id),
                Some(step_id),
                "step_started",
                &format!("Step {}/{}「{}」を {worker} に委譲（試行 {}）", step.position, total, step.title, attempt + 1),
                Some(json!({"worker": worker, "routing_reason": reason, "attempt": attempt + 1, "run_id": run.id})),
            )?;
            self.emit(OrchestratorEvent::StepStarted {
                plan_id: plan.id.clone(),
                step_id: step_id.to_string(),
                position: step.position,
                title: step.title.clone(),
                worker,
                routing_reason: reason.clone(),
                attempt: attempt + 1,
            });

            let worker_source = format!("worker:{worker}");
            let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
            let _worker_guard = self.active_agents.register(ActiveAgentSpec {
                role: AgentRole::Worker,
                agent: worker.as_str().to_string(),
                log_source: worker_source.clone(),
                project_id: Some(plan.project_id.clone()),
                project_name,
                task: format!(
                    "Step {}/{total}「{}」（試行 {}）",
                    step.position,
                    step.title,
                    attempt + 1
                ),
            });
            self.logger.info(
                &worker_source,
                format!(
                    "作業エージェント {worker} 起動: Step {}/{}「{}」（試行 {} / タイムアウト {}s）",
                    step.position,
                    total,
                    step.title,
                    attempt + 1,
                    self.config.worker_timeout.as_secs()
                ),
            );
            let result = run_worker_with_logger(
                runner.as_ref(),
                &WorkerTask {
                    worker,
                    prompt,
                    workdir: root.to_path_buf(),
                    timeout: self.config.worker_timeout,
                },
                &self.logger,
                &worker_source,
            );
            let took = Duration::from_millis(result.duration_ms);
            if result.success {
                self.logger.log(
                    LogLevel::Info,
                    &worker_source,
                    format!(
                        "作業エージェント {worker} 完了: exit {:?}（{}・変更 {} ファイル）",
                        result.exit_code,
                        secs(took),
                        result.changed_files.len()
                    ),
                    Some(took),
                );
            } else {
                let tail = result
                    .spawn_error
                    .clone()
                    .unwrap_or_else(|| tail_lines(&result.stderr, 3));
                self.logger.log(
                    LogLevel::Error,
                    &worker_source,
                    format!(
                        "作業エージェント {worker} {}: exit {:?}（{}）{}",
                        if result.timed_out { "タイムアウト" } else { "失敗" },
                        result.exit_code,
                        secs(took),
                        if tail.is_empty() { String::new() } else { format!(" — {tail}") }
                    ),
                    Some(took),
                );
            }
            drop(_worker_guard);
            self.db(|s| {
                s.complete_worker_run(
                    &run.id,
                    WorkerRunCompletion {
                        status: if result.success { "succeeded" } else { "failed" }.into(),
                        exit_code: result.exit_code.map(i64::from),
                        output_summary: Some(
                            result
                                .markers
                                .summary
                                .clone()
                                .unwrap_or_else(|| tail_lines(&result.stdout, 3)),
                        ),
                        command: Some(result.command.clone()),
                        stdout: Some(result.stdout.clone()),
                        stderr: Some(result.stderr.clone()),
                        changed_files: result.changed_files.clone(),
                        duration_ms: Some(result.duration_ms as i64),
                    },
                )
            })?;

            let after = self.daihon_snapshot(root);
            let after_brief = match &after {
                Some(s) => Some(self.record_daihon(plan, s)?),
                None => None,
            };
            let mut deviations = detect_drift_or_deviation(&DriftInput {
                step: &step,
                result: &result,
                before: prev_snap.as_ref(),
                after: after.as_ref(),
                focus_scenario: focus,
                previous_correction: correction.as_ref(),
                workdir: root,
            });
            let review_req = ReviewRequest {
                context_prompt: ctx.render_prompt(),
                step: StepBrief {
                    position: step.position,
                    total,
                    title: step.title.clone(),
                    kind,
                    instructions: step.instructions.clone().unwrap_or_default(),
                    expected_paths: step.expected_paths.clone(),
                },
                result: result_brief(&result),
                deviations: deviations.clone(),
                attempt,
                max_attempts: max,
                daihon: after_brief,
            };
            let review = self
                .brain
                .review_and_decide_next(&review_req)
                .or_else(|_| DeterministicBrain::new().review_and_decide_next(&review_req))?;
            if review.verdict == ReviewVerdict::Retry && deviations.is_empty() {
                deviations.push(Deviation {
                    kind: DeviationKind::OverseerJudgement,
                    detail: review
                        .correction_instruction
                        .clone()
                        .unwrap_or_else(|| "結果が本筋から外れていると判断".into()),
                    files: vec![],
                    scenario_id: None,
                });
            }
            if let Some(a) = after {
                *prev_snap = Some(a);
            }

            if !deviations.is_empty() && attempt < max {
                let req_for_text = ReviewRequest {
                    deviations: deviations.clone(),
                    ..review_req
                };
                let instruction = review
                    .correction_instruction
                    .clone()
                    .unwrap_or_else(|| crate::llm::deterministic_correction(&req_for_text));
                let offending = deviations
                    .iter()
                    .filter(|d| d.kind == DeviationKind::OffTrackChanges)
                    .flat_map(|d| d.files.clone())
                    .collect();
                let cc = CourseCorrection {
                    id: Uuid::new_v4().to_string(),
                    plan_id: plan.id.clone(),
                    step_id: step_id.to_string(),
                    step_position: step.position,
                    attempt: attempt + 1,
                    deviations: deviations.clone(),
                    instruction,
                    offending_files: offending,
                    previous_worker: worker,
                    created_at: Utc::now().to_rfc3339(),
                };
                let next = PreviousAttempt {
                    worker,
                    failed: !result.success,
                };
                let next_worker = router
                    .route(&RoutingInput {
                        title: &step.title,
                        instructions: step.instructions.as_deref().unwrap_or(""),
                        kind,
                        expected_paths: &step.expected_paths,
                        previous: Some(next.clone()),
                    })
                    .worker;
                self.db(|s| {
                    s.update_step(
                        step_id,
                        StepUpdate {
                            status: Some("retrying".into()),
                            ..Default::default()
                        },
                    )
                })?;
                self.log_event(
                    &plan.project_id,
                    Some(&plan.id),
                    Some(step_id),
                    "course_correction",
                    &cc.chat_summary(Some(next_worker)),
                    Some(serde_json::to_value(&cc).unwrap_or_default()),
                )?;
                self.post(session_id, "course_correction", &cc.chat_summary(Some(next_worker)))?;
                self.emit(OrchestratorEvent::CourseCorrectionIssued { correction: cc.clone() });
                corrections.push(cc.clone());
                correction = Some(cc);
                previous = Some(next);
                attempt += 1;
                continue;
            }

            if review.verdict == ReviewVerdict::Abort || !result.success {
                let reason = format!(
                    "Step {}「{}」を完了できませんでした（{}）",
                    step.position,
                    step.title,
                    deviations
                        .iter()
                        .map(|d| d.detail.clone())
                        .collect::<Vec<_>>()
                        .join(" / ")
                );
                self.db(|s| {
                    s.update_step(
                        step_id,
                        StepUpdate {
                            status: Some("failed".into()),
                            result_summary: Some(review.step_summary.clone()),
                            ..Default::default()
                        },
                    )
                })?;
                self.log_event(&plan.project_id, Some(&plan.id), Some(step_id), "step_failed", &reason, None)?;
                return Ok(StepExit::Failed(reason));
            }

            let step = self.db(|s| {
                s.update_step(
                    step_id,
                    StepUpdate {
                        status: Some("completed".into()),
                        result_summary: Some(review.step_summary.clone()),
                        ..Default::default()
                    },
                )
            })?;
            self.log_event(
                &plan.project_id,
                Some(&plan.id),
                Some(step_id),
                "step_completed",
                &review.step_summary,
                Some(json!({"worker": worker, "changed_files": result.changed_files})),
            )?;
            self.post(
                session_id,
                "progress",
                &format!("✔️ Step {}/{}「{}」完了（{worker}）: {}", step.position, total, step.title, review.step_summary),
            )?;
            self.persist_context(&plan.id)?;
            self.emit(OrchestratorEvent::StepFinished {
                plan_id: plan.id.clone(),
                step_id: step_id.to_string(),
                position: step.position,
                summary: review.step_summary,
            });
            return Ok(StepExit::Completed);
        }
    }

    fn plan_marker_commands(&self, plan: &Plan) -> Result<(Vec<String>, Vec<String>)> {
        let runs = self.db(|s| s.list_worker_runs(&plan.project_id, Some(&plan.id)))?;
        let mut verify = Vec::new();
        let mut usage = Vec::new();
        for r in runs.iter().filter(|r| r.status == "succeeded") {
            let m = crate::workers::parse_markers(r.stdout.as_deref().unwrap_or(""));
            verify.extend(m.verify_commands);
            usage.extend(m.usage_commands);
        }
        Ok((verify, usage))
    }

    /// Run the validated verification commands one by one, streaming start and
    /// completion events in real time so the UI shows live verification
    /// progress. Interactive / long-running usage commands are separated into
    /// `manual_usage` instead of timing out during unattended verification.
    fn verify(&self, plan: &Plan, root: &Path) -> Result<(Vec<VerificationResult>, Vec<String>, Vec<String>)> {
        let plan = self.db(|s| s.get_plan(&plan.id))?;
        let details = PlanDetails::from_plan(&plan);
        let (wv, wu) = self.plan_marker_commands(&plan)?;
        let collected =
            verify::collect_commands_detailed(&details.verification_commands, &wv, &details.usage_commands, &wu, root);
        let total = collected.commands.len();
        let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
        let verify_guard = (total > 0).then(|| {
            self.active_agents.register(ActiveAgentSpec {
                role: AgentRole::Verify,
                agent: "verify".into(),
                log_source: "verify".into(),
                project_id: Some(plan.project_id.clone()),
                project_name: project_name.clone(),
                task: format!("成果物の自動検証（{total} 件）"),
            })
        });
        self.logger.info("verify", format!("検証コマンドを {total} 件実行します"));
        for r in &collected.rejected {
            self.logger.warn("verify", format!("安全確認で未実行: `{}` — {}", r.command, r.reason));
        }
        for m in &collected.manual_usage {
            self.logger.info("verify", format!("手動確認用（自動実行対象外）: `{}` — {}", m.command, m.reason));
        }
        let mut results = Vec::with_capacity(total);
        for (idx, cmd) in collected.commands.iter().enumerate() {
            let index = idx + 1;
            if let Some(g) = &verify_guard {
                g.update_task(format!("検証 ({index}/{total}): {}", cmd.command));
            }
            self.logger.info(
                "verify",
                format!("検証中 ({index}/{total}): `{}`（{}）", cmd.command, cmd.purpose),
            );
            self.emit(OrchestratorEvent::VerificationCommandStarted {
                plan_id: plan.id.clone(),
                index,
                total,
                command: cmd.command.clone(),
                purpose: cmd.purpose.clone(),
            });
            let r = verify::run_command(cmd, root, self.config.verify_timeout, self.config.usage_timeout);
            let took = Duration::from_millis(r.duration_ms);
            let err_hint = if r.success {
                String::new()
            } else {
                r.stderr_tail
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .or_else(|| r.stdout_tail.lines().rev().find(|l| !l.trim().is_empty()))
                    .map(|l| format!(" — {}", l.trim()))
                    .unwrap_or_default()
            };
            self.logger.log(
                if r.success { LogLevel::Info } else { LogLevel::Error },
                "verify",
                format!(
                    "({index}/{total}) `{}` → exit {:?}（{}）{err_hint}",
                    r.command,
                    r.exit_code,
                    secs(took)
                ),
                Some(took),
            );
            self.emit(OrchestratorEvent::VerificationCommandFinished {
                plan_id: plan.id.clone(),
                index,
                total,
                result: r.clone(),
            });
            results.push(r);
        }
        drop(verify_guard);
        let mut skipped: Vec<String> = collected
            .rejected
            .iter()
            .map(|r| format!("`{}` — {}", r.command, r.reason))
            .collect();
        skipped.extend(
            collected
                .manual_usage
                .iter()
                .map(|m| format!("`{}` — 手動確認用: {}", m.command, m.reason)),
        );
        let manual_usage: Vec<String> = collected.manual_usage.into_iter().map(|m| m.command).collect();
        let ok = results.iter().filter(|r| r.success).count();
        self.log_event(
            &plan.project_id,
            Some(&plan.id),
            None,
            "verification",
            &format!(
                "成果物の自動検証: {ok}/{} 成功{}",
                results.len(),
                if skipped.is_empty() { String::new() } else { format!("（未実行 {} 件）", skipped.len()) }
            ),
            Some(json!({"results": results, "skipped": skipped})),
        )?;
        self.emit(OrchestratorEvent::VerificationFinished {
            plan_id: plan.id.clone(),
            results: results.clone(),
        });
        Ok((results, skipped, manual_usage))
    }

    fn daihon_watch(&self, plan: &Plan, root: &Path, focus: Option<&str>) -> Result<(String, Option<DaihonSnapshot>)> {
        let watch_started_at = Utc::now().to_rfc3339();
        let started = std::time::Instant::now();
        let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
        let _daihon_guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Daihon,
            agent: "daihon".into(),
            log_source: "daihon".into(),
            project_id: Some(plan.project_id.clone()),
            project_name,
            task: format!(
                "Daihon 見張り{}",
                focus.map(|f| format!("（{f}）")).unwrap_or_default()
            ),
        });
        self.logger.info(
            "daihon",
            format!(
                "daihon watch 実行中…{}（タイムアウト {}s）",
                focus.map(|f| format!("（対象: {f}）")).unwrap_or_default(),
                self.config.worker_timeout.as_secs()
            ),
        );
        let logger = self.logger.clone();
        let mut watch_env = Vec::new();
        let daihon_notify_active = self.config.notify.enabled && self.config.notify.on_daihon_pass;
        if daihon_notify_active {
            if let Some(topic) = self.config.notify.resolve_topic(&system_env) {
                watch_env.push((DAIHON_NTFY_TOPIC_ENV.to_string(), topic));
            }
        }
        let outcome = self.daihon_client(root).watch_with_progress(
            &WatchOptions {
                scenario: focus.map(str::to_string),
                dry_run_notify: !daihon_notify_active,
                env: watch_env,
            },
            &mut |p| match p {
                crate::process::ProcessProgress::Heartbeat { elapsed } => {
                    logger.log(
                        LogLevel::Info,
                        "daihon",
                        format!("daihon watch 実行中…（{} 経過）", secs(elapsed)),
                        Some(elapsed),
                    );
                }
                crate::process::ProcessProgress::Stdout { line, elapsed } => {
                    if !line.trim().is_empty() {
                        logger.log(LogLevel::Info, "daihon", line.trim(), Some(elapsed));
                    }
                }
                crate::process::ProcessProgress::Stderr { line, elapsed } => {
                    if !line.trim().is_empty() {
                        logger.log(LogLevel::Info, "daihon", format!("stderr: {}", line.trim()), Some(elapsed));
                    }
                }
            },
        );
        let took = started.elapsed();
        match &outcome {
            Ok(o) => self.logger.log(
                if o.exit_code == Some(0) { LogLevel::Info } else { LogLevel::Warn },
                "daihon",
                format!("daihon watch 完了: exit {:?}（{}）", o.exit_code, secs(took)),
                Some(took),
            ),
            Err(e) => self.logger.log(LogLevel::Error, "daihon", format!("daihon watch エラー: {e}"), Some(took)),
        };
        let watch_ok = outcome.is_ok();
        let note = match outcome {
            Ok(o) => {
                let runs: Vec<String> = o
                    .new_runs
                    .iter()
                    .map(|r| {
                        format!(
                            "{}: {} → {}{}",
                            r.scenario_id,
                            r.previous_status.as_deref().unwrap_or("?"),
                            r.new_status.as_deref().unwrap_or("?"),
                            r.stopped_check.as_deref().map(|c| format!("（停止 {c}）")).unwrap_or_default()
                        )
                    })
                    .collect();
                format!(
                    "`daihon watch` exit {:?}{}",
                    o.exit_code,
                    if runs.is_empty() { String::new() } else { format!(" — {}", runs.join(" / ")) }
                )
            }
            Err(e) => format!("`daihon watch` を実行できませんでした: {e}"),
        };
        let snap = self.daihon_snapshot(root);
        if let Some(s) = &snap {
            let _ = self.record_daihon(plan, s);
            let _ = self.refresh_capabilities_from_daihon(
                &plan.id,
                s,
                watch_ok.then_some(watch_started_at.as_str()),
            );
        }
        self.log_event(&plan.project_id, Some(&plan.id), None, "daihon_watch", &note, None)?;
        Ok((note, if watch_ok { snap } else { None }))
    }

    /// When a user gives a short continuation request (e.g. "続きを進めて",
    /// "不足分を仕上げて"), attach ground-truth remaining gaps from the latest
    /// finished plan and open Daihon `[auto]` checks so the overseer can plan
    /// autonomously without the user reading code or naming files.
    fn enrich_continuation_request(
        &self,
        project_id: &str,
        request: &str,
        snapshot: Option<&DaihonSnapshot>,
    ) -> String {
        let mut extras: Vec<String> = Vec::new();
        if let Ok(Some(prev)) = self.active_plan(project_id) {
            if matches!(prev.status.as_str(), "needs_attention" | "failed" | "completed") {
                let d = PlanDetails::from_plan(&prev);
                if let Some(rep) = d.final_report {
                    if !rep.failed_commands.is_empty() {
                        let fails: Vec<String> = rep
                            .failed_commands
                            .iter()
                            .take(5)
                            .map(|f| {
                                let err_line = f
                                    .stderr_tail
                                    .lines()
                                    .rev()
                                    .find(|l| !l.trim().is_empty())
                                    .unwrap_or("");
                                format!("- `{}` (exit {:?}) {}", f.command, f.exit_code, err_line.trim())
                            })
                            .collect();
                        extras.push(format!("### 直前プランで失敗した検証コマンド\n{}", fails.join("\n")));
                    }
                    if let Some(w) = rep.daihon_watch {
                        extras.push(format!("### 直前の Daihon 見張り結果\n{w}"));
                    }
                }
            }
        }
        if let Some(snap) = snapshot {
            if let Some(open) = snap.top_priority_open() {
                let pending_auto: Vec<String> = open
                    .steps
                    .iter()
                    .flat_map(|st| {
                        st.checks.iter().filter_map(move |c| {
                            if c.mode == crate::daihon::CheckMode::Auto && c.state != crate::daihon::CheckState::Passed {
                                let r = c
                                    .reason
                                    .as_deref()
                                    .map(|x| format!("（前回停止理由: {x}）"))
                                    .unwrap_or_default();
                                Some(format!("- Step {} {} [{}]: {}{r}", st.number, c.id, format!("{:?}", c.state).to_lowercase(), c.description))
                            } else {
                                None
                            }
                        })
                    })
                    .take(8)
                    .collect();
                if !pending_auto.is_empty() {
                    extras.push(format!(
                        "### 未通過の Daihon 自動チェック項目（`{}`）\n{}",
                        open.id,
                        pending_auto.join("\n")
                    ));
                }
            }
        }
        if extras.is_empty() {
            return request.to_string();
        }
        format!(
            "{request}\n\n## 現在の残課題・直前の結果（Kantoku が自動収集）\n{}\n\n※ 上記の未通過チェック項目・失敗コマンドや未接続箇所を自動で特定して解消するステップを組むこと。",
            extras.join("\n\n")
        )
    }

    fn compose_report(
        &self,
        plan_id: &str,
        results: &[VerificationResult],
        skipped: &[String],
        manual_usage: &[String],
        corrections: &[CourseCorrection],
        daihon_watch: Option<String>,
    ) -> Result<FinalReport> {
        let (plan, project, runs) = self.db(|s| {
            let plan = s.get_plan(plan_id)?;
            let project = s.get_project(&plan.project_id)?;
            let runs = s.list_worker_runs(&plan.project_id, Some(plan_id))?;
            Ok((plan, project, runs))
        })?;
        let details = PlanDetails::from_plan(&plan);
        let steps: Vec<StepOutcome> = plan
            .steps
            .iter()
            .map(|s| StepOutcome {
                position: s.position,
                title: s.title.clone(),
                worker: s.assigned_agent.clone(),
                summary: s.result_summary.clone().unwrap_or_default(),
                attempts: s.attempts,
                changed_files: runs
                    .iter()
                    .filter(|r| r.plan_step_id.as_deref() == Some(s.id.as_str()))
                    .flat_map(|r| r.changed_files.iter().map(|c| c.path.clone()))
                    .collect(),
            })
            .collect();
        let verified: Vec<VerificationResult> = results.iter().filter(|r| r.success).cloned().collect();
        let failed: Vec<VerificationResult> = results.iter().filter(|r| !r.success).cloned().collect();
        let (_, worker_usage) = self.plan_marker_commands(&plan)?;
        let usage_commands: Vec<String> = details
            .usage_commands
            .iter()
            .chain(worker_usage.iter())
            .filter(|c| verified.iter().any(|v| v.command == c.trim()) || manual_usage.iter().any(|m| m == c.trim()))
            .fold(Vec::new(), |mut acc, c| {
                let trimmed = c.trim().to_string();
                if !acc.contains(&trimmed) {
                    acc.push(trimmed);
                }
                acc
            });
        let correction_lines: Vec<String> = corrections.iter().map(|c| c.chat_summary(None)).collect();
        let req = ReportRequest {
            project_name: project.name.clone(),
            project_root: project.root_path.clone(),
            request: plan.request.clone().unwrap_or_else(|| plan.goal.clone()),
            plan_summary: plan.summary.clone().unwrap_or_default(),
            approach: plan.approach.clone().unwrap_or_default(),
            deliverable: details.deliverable.clone(),
            steps: steps.clone(),
            verifications: results.to_vec(),
            usage_commands: usage_commands.clone(),
            course_corrections: correction_lines.clone(),
        };
        let draft = self
            .brain
            .compose_final_report(&req)
            .or_else(|_| DeterministicBrain::new().compose_final_report(&req))?;
        let status = if results.is_empty() {
            "unverified"
        } else if failed.is_empty() {
            "verified"
        } else {
            "needs_attention"
        };
        let mut report = FinalReport {
            plan_id: plan_id.to_string(),
            status: status.into(),
            goal: plan.goal.clone(),
            overview: draft.overview,
            deliverable: details.deliverable,
            workdir: project.root_path.clone(),
            verified_commands: verified,
            failed_commands: failed,
            skipped_commands: skipped.to_vec(),
            usage_commands,
            usage_steps: draft.usage_steps,
            steps,
            course_corrections: correction_lines,
            daihon_watch,
            markdown: String::new(),
        };
        report.render_markdown();
        Ok(report)
    }
}

fn overseer_agent_label(brain_name: &str) -> String {
    let lower = brain_name.to_ascii_lowercase();
    if lower.contains("claude") || lower.contains("anthropic") {
        "claude".into()
    } else if lower.contains("codex") || lower.contains("openai") {
        "codex".into()
    } else if lower.contains("agy") {
        "agy".into()
    } else {
        "overseer".into()
    }
}

struct DaihonAutoStop {
    scenario_id: String,
    scenario_title: String,
    step_number: u32,
    step_title: String,
    check_id: String,
    check_description: String,
    reason: Option<String>,
}

/// Find the first failing `[auto]` check after `daihon watch` so the
/// orchestrator can autonomously implement missing features and re-watch.
/// Manual (`[manual]`) checks never trigger auto-fix loops.
fn daihon_stopped_auto_check(snap: &DaihonSnapshot, focus: Option<&str>) -> Option<DaihonAutoStop> {
    let scenario = focus
        .and_then(|id| snap.scenario(id))
        .or_else(|| snap.top_priority_open())?;
    if scenario.is_passed() || scenario.status != "failed" {
        return None;
    }
    let step = scenario
        .stopped_step
        .and_then(|n| scenario.step(n))
        .or_else(|| scenario.steps.iter().find(|s| s.status == "failed"))?;
    let check = scenario
        .failed_check
        .as_deref()
        .and_then(|cid| step.checks.iter().find(|c| c.id == cid))
        .or_else(|| {
            step.checks
                .iter()
                .find(|c| c.state == crate::daihon::CheckState::Failed)
        })?;
    if check.mode != crate::daihon::CheckMode::Auto {
        return None;
    }
    Some(DaihonAutoStop {
        scenario_id: scenario.id.clone(),
        scenario_title: scenario.title.clone(),
        step_number: step.number,
        step_title: step.title.clone(),
        check_id: check.id.clone(),
        check_description: check.description.clone(),
        reason: check.reason.clone(),
    })
}

fn is_short_continuation_request(text: &str) -> bool {
    let t = text.trim();
    t.chars().count() <= 80
        && [
            "続きを進めて",
            "続きをやって",
            "続きをお願い",
            "残りを進めて",
            "残りをやって",
            "残りを仕上げて",
            "不足分を自動で仕上げて",
            "シナリオを通し切って",
            "不足分",
        ]
        .iter()
        .any(|m| t.contains(m))
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    let clipped: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// Build a planner request that preserves the full recent diagnosis / fix
/// proposal from plain chat (not truncated to 300 chars).
fn compose_request_with_chat_context(
    primary: &str,
    prev_user: Option<&str>,
    prev_proposal: Option<&str>,
) -> String {
    let mut out = primary.trim().to_string();
    if let Some(u) = prev_user.map(str::trim).filter(|s| !s.is_empty() && *s != primary.trim()) {
        out.push_str("\n\n## 直前のユーザー報告・要望\n");
        out.push_str(&clip_chars(u, 2000));
    }
    if let Some(p) = prev_proposal.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n\n## 直前の会話で合意した原因・修正方針\n");
        out.push_str(&clip_chars(p, 4000));
    }
    out
}

/// Line-aware stream filter that forwards normal assistant prose immediately
/// while holding back any line that starts with an internal `KANTOKU_`
/// directive so markers never flicker in the user's live chat stream.
struct ChatStreamFilter {
    pending_line: String,
    at_line_start: bool,
}

impl ChatStreamFilter {
    fn new() -> Self {
        Self {
            pending_line: String::new(),
            at_line_start: true,
        }
    }

    fn is_directive_line(line: &str) -> bool {
        let t = line.trim().trim_matches('`').trim();
        t.starts_with("KANTOKU_CREATE_PLAN:") || t.starts_with("KANTOKU_START_PLAN:")
    }

    fn could_become_directive(line: &str) -> bool {
        let t = line.trim_start().trim_start_matches('`').trim_start();
        if t.is_empty() {
            return true;
        }
        "KANTOKU_CREATE_PLAN:".starts_with(t)
            || "KANTOKU_START_PLAN:".starts_with(t)
            || t.starts_with("KANTOKU_CREATE_PLAN:")
            || t.starts_with("KANTOKU_START_PLAN:")
    }

    fn push(&mut self, chunk: &str) -> Option<String> {
        self.pending_line.push_str(chunk);
        let mut out = String::new();
        while let Some(nl) = self.pending_line.find('\n') {
            let line = self.pending_line[..nl].to_string();
            self.pending_line.drain(..=nl);
            if !(self.at_line_start && Self::is_directive_line(&line)) {
                out.push_str(&line);
                out.push('\n');
            }
            self.at_line_start = true;
        }
        // Flush the current partial line immediately as soon as we know it cannot
        // be a `KANTOKU_*` directive so typing feels instant token-by-token.
        if !self.pending_line.is_empty()
            && (!self.at_line_start || !Self::could_become_directive(&self.pending_line))
        {
            out.push_str(&self.pending_line);
            self.pending_line.clear();
            self.at_line_start = false;
        }
        (!out.is_empty()).then_some(out)
    }

    fn finish(self) -> Option<String> {
        if self.pending_line.is_empty() || (self.at_line_start && Self::is_directive_line(&self.pending_line)) {
            None
        } else {
            Some(self.pending_line)
        }
    }
}

/// Parse `KANTOKU_START_PLAN: <summary>` or `KANTOKU_CREATE_PLAN: <summary>`
/// emitted by the overseer in `Intent::Chat` so plain chat never traps the user
/// in a non-executable prose plan.
fn extract_chat_plan_directive(reply: &str) -> Option<(bool, String, String)> {
    let mut directive: Option<(bool, String)> = None;
    let mut kept = Vec::new();
    for line in reply.lines() {
        let trimmed = line.trim().trim_matches('`').trim();
        let rest = trimmed
            .strip_prefix("KANTOKU_START_PLAN:")
            .map(|r| (true, r.trim()))
            .or_else(|| trimmed.strip_prefix("KANTOKU_CREATE_PLAN:").map(|r| (false, r.trim())));
        if let Some((auto_start, summary)) = rest {
            directive = Some((auto_start, summary.to_string()));
        } else {
            kept.push(line);
        }
    }
    let (auto_start, summary) = directive?;
    Some((auto_start, summary, kept.join("\n").trim().to_string()))
}

fn clip_one_line(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = single.chars().take(max_chars).collect();
    if single.chars().count() > max_chars {
        format!("{clipped}…")
    } else {
        clipped
    }
}

fn format_investigation_report(
    worker: WorkerKind,
    short_topic: &str,
    took: Duration,
    result: &WorkerRunResult,
) -> String {
    if !result.success {
        let reason = result
            .spawn_error
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                result.timed_out.then(|| format!("タイムアウトしました（{}）", secs(took)))
            })
            .unwrap_or_else(|| {
                let err = tail_lines(&result.stderr, 12);
                if err.is_empty() {
                    tail_lines(&result.stdout, 12)
                } else {
                    err
                }
            });
        return format!(
            "### ⚠️ 裏調査に失敗しました（`{worker}`・{}）\n\n**依頼**: {short_topic}\n\n- 終了コード: `{:?}`\n\n```\n{}\n```",
            secs(took),
            result.exit_code,
            if reason.trim().is_empty() { "出力なし" } else { reason.trim() }
        );
    }

    let cleaned: String = result
        .stdout
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.starts_with("KANTOKU_SUMMARY:")
                && !t.starts_with("KANTOKU_VERIFY:")
                && !t.starts_with("KANTOKU_USAGE:")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    let body = if !cleaned.is_empty() {
        cleaned
    } else if let Some(s) = &result.markers.summary {
        s.clone()
    } else {
        "（サブエージェントからの出力はありませんでした）".to_string()
    };

    let mut out = format!(
        "### 🔎 裏調査の結果（`{worker}`・{}）\n\n**依頼**: {short_topic}\n\n{body}",
        secs(took)
    );
    if !result.changed_files.is_empty() {
        let paths: Vec<_> = result.changed_files.iter().map(|c| c.path.as_str()).collect();
        out.push_str(&format!("\n\n> ℹ️ 調査中に変更されたファイル: `{}`", paths.join("`, `")));
    }
    out
}

fn intent_label(i: &Intent) -> &'static str {
    match i {
        Intent::MemoryQuestion => "記憶への質問",
        Intent::ApprovePlan => "プランの承認",
        Intent::DevRequest => "開発の要望（プラン作成）",
        Intent::RefinePlan => "プランの修正",
        Intent::Investigate => "裏調査サブエージェントの起動",
        Intent::Chat => "会話",
    }
}

fn snippets_from_bundle(bundle: &crate::memory::ContextBundle, project_id: &str) -> Vec<MemorySnippet> {
    bundle
        .current
        .iter()
        .chain(bundle.other_projects.iter())
        .filter(|h| h.kind != HitKind::Message && h.kind != HitKind::Project)
        .map(|h| MemorySnippet::from_hit(h, Some(project_id)))
        .collect()
}

fn result_brief(r: &WorkerRunResult) -> WorkerResultBrief {
    WorkerResultBrief {
        worker: r.worker,
        exit_code: r.exit_code,
        success: r.success,
        timed_out: r.timed_out,
        changed_files: r
            .changed_files
            .iter()
            .map(|c| format!("{} ({})", c.path, format!("{:?}", c.change).to_lowercase()))
            .collect(),
        stdout_tail: tail_lines(&r.stdout, 20),
        stderr_tail: tail_lines(&r.stderr, 20),
        marker_summary: r.markers.summary.clone(),
    }
}

#[cfg(test)]
mod autonomy_tests {
    use super::*;
    use crate::daihon::{CheckItem, CheckMode, CheckState, ScenarioKind, ScenarioState, ScenarioStep, SnapshotSource};

    fn make_snap(mode: CheckMode) -> DaihonSnapshot {
        DaihonSnapshot {
            project_root: "/tmp/p".into(),
            source: SnapshotSource::Files,
            scenarios: vec![ScenarioState {
                id: "s1".into(),
                title: "メインシナリオ".into(),
                kind: ScenarioKind::Scenario,
                parent: None,
                blocked_by_parent: None,
                priority: "P0".into(),
                status: "failed".into(),
                summary: None,
                tags: vec![],
                path: Some("scenarios/01.md".into()),
                passed_steps: 0,
                total_steps: 1,
                stopped_step: Some(1),
                failed_check: Some("s1-c1".into()),
                drift: None,
                last_checked_at: None,
                last_checked_by: None,
                steps: vec![ScenarioStep {
                    number: 1,
                    title: "起動".into(),
                    status: "failed".into(),
                    failed_check: Some("s1-c1".into()),
                    checks: vec![CheckItem {
                        id: "s1-c1".into(),
                        mode,
                        state: CheckState::Failed,
                        description: "CLI が動く".into(),
                        reason: Some("未実装".into()),
                    }],
                }],
            }],
            next_task: None,
            latest_runs: vec![],
            drift_warnings: vec![],
            stale_scenarios: vec![],
            cli_error: None,
            captured_at: "2026-11-27T00:00:00Z".into(),
        }
    }

    #[test]
    fn daihon_stopped_auto_check_matches_auto_and_skips_manual() {
        let auto_snap = make_snap(CheckMode::Auto);
        let stop = daihon_stopped_auto_check(&auto_snap, Some("s1")).expect("auto failing check");
        assert_eq!(stop.step_number, 1);
        assert_eq!(stop.check_id, "s1-c1");
        assert_eq!(stop.reason.as_deref(), Some("未実装"));

        let manual_snap = make_snap(CheckMode::Manual);
        assert!(
            daihon_stopped_auto_check(&manual_snap, Some("s1")).is_none(),
            "manual checks must not trigger auto-fix loops"
        );
    }

    #[test]
    fn extract_chat_plan_directive_parses_create_and_start_markers() {
        let create = "原因はロケール未設定です。\nKANTOKU_CREATE_PLAN: clipboard.rs に LC_ALL=en_US.UTF-8 を付与";
        let (auto_start, summary, prose) = extract_chat_plan_directive(create).expect("create directive");
        assert!(!auto_start);
        assert_eq!(summary, "clipboard.rs に LC_ALL=en_US.UTF-8 を付与");
        assert_eq!(prose, "原因はロケール未設定です。");

        let start = "承知しました。\n`KANTOKU_START_PLAN: clipboard.rs の修正を実行`";
        let (auto_start, summary, prose) = extract_chat_plan_directive(start).expect("start directive");
        assert!(auto_start);
        assert_eq!(summary, "clipboard.rs の修正を実行");
        assert_eq!(prose, "承知しました。");

        assert!(extract_chat_plan_directive("通常の雑談応答です。").is_none());
    }

    #[test]
    fn chat_stream_filter_streams_prose_and_hides_internal_directives() {
        let mut f = ChatStreamFilter::new();
        let mut streamed = String::new();
        for chunk in [
            "原因を特定",
            "しました。\n",
            "KAN",
            "TOKU_CREATE_PLAN: ",
            "ask.rs を修正\n",
            "補足: ",
            "KANTOKU は継続します。",
        ] {
            if let Some(s) = f.push(chunk) {
                streamed.push_str(&s);
            }
        }
        if let Some(rest) = f.finish() {
            streamed.push_str(&rest);
        }
        assert!(streamed.contains("原因を特定しました。"), "{streamed:?}");
        assert!(streamed.contains("補足: KANTOKU は継続します。"), "{streamed:?}");
        assert!(!streamed.contains("KANTOKU_CREATE_PLAN"), "{streamed:?}");
    }
}
