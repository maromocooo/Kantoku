//! Data exchanged between the orchestrator and an [`super::OverseerBrain`].
//! Every brain (CLI, API, deterministic) consumes and produces exactly these
//! types, so tests with the deterministic brain exercise the production flow.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::memory::{HitKind, SearchHit};
use crate::workers::{TaskKind, WorkerKind};

/// A memory record handed to the brain, always with its provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySnippet {
    pub kind: HitKind,
    pub record_id: String,
    pub project_id: String,
    pub project_name: String,
    pub session_id: Option<String>,
    pub title: String,
    pub body: String,
    pub context: Option<String>,
    pub tradeoffs: Option<String>,
    pub source_ref: String,
    pub recorded_at: String,
    /// True when the record belongs to the project currently being worked on.
    pub is_current_project: bool,
}

impl MemorySnippet {
    pub fn from_hit(hit: &SearchHit, current_project_id: Option<&str>) -> Self {
        Self {
            kind: hit.kind,
            record_id: hit.id.clone(),
            project_id: hit.project_id.clone(),
            project_name: hit.project_name.clone(),
            session_id: hit.session_id.clone(),
            title: hit.title.clone(),
            body: hit.body.clone(),
            context: hit.context.clone(),
            tradeoffs: hit.tradeoffs.clone(),
            source_ref: hit.source_ref.clone(),
            recorded_at: hit.recorded_at.clone(),
            is_current_project: current_project_id == Some(hit.project_id.as_str()),
        }
    }

    /// Human-readable provenance, e.g. `プロジェクト「seguito」/ ref=file:... / session=...`.
    pub fn provenance(&self) -> String {
        format!(
            "プロジェクト「{}」/ {} / 参照 {}{}",
            self.project_name,
            self.kind.label_ja(),
            self.source_ref,
            self.session_id
                .as_deref()
                .map(|s| format!(" / セッション {s}"))
                .unwrap_or_default()
        )
    }

    pub fn prompt_line(&self) -> String {
        let scope = if self.is_current_project {
            "現在のプロジェクト"
        } else {
            "他プロジェクト（参考情報）"
        };
        let mut line = format!(
            "- [id={}] [{scope}] [{}] {}: {}",
            self.record_id,
            self.kind.label_ja(),
            self.title,
            self.body
        );
        if let Some(c) = &self.context {
            line.push_str(&format!("（背景: {c}）"));
        }
        line.push_str(&format!(" 〔出典: {}〕", self.provenance()));
        line
    }
}

/// The part of a Daihon snapshot that matters for orchestration decisions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaihonBrief {
    pub scenario_id: Option<String>,
    pub scenario_title: Option<String>,
    pub priority: Option<String>,
    pub status: Option<String>,
    pub stopped_step: Option<u32>,
    pub stopped_step_title: Option<String>,
    pub failed_check: Option<String>,
    pub failed_check_text: Option<String>,
    pub drift_warnings: Vec<String>,
    pub source: String,
}

impl DaihonBrief {
    pub fn headline(&self) -> String {
        match (&self.scenario_id, &self.scenario_title) {
            (Some(id), title) => {
                let mut s = format!(
                    "[{}] {} (`{id}`)",
                    self.priority.as_deref().unwrap_or("P?"),
                    title.as_deref().unwrap_or(id)
                );
                if let Some(n) = self.stopped_step {
                    s.push_str(&format!(
                        " — 停止: Step {n}{}",
                        self.stopped_step_title
                            .as_deref()
                            .map(|t| format!(": {t}"))
                            .unwrap_or_default()
                    ));
                }
                if let Some(c) = &self.failed_check {
                    s.push_str(&format!(" / {c}"));
                    if let Some(t) = &self.failed_check_text {
                        s.push_str(&format!(" — {t}"));
                    }
                }
                s
            }
            _ => "未達シナリオなし".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviationKind {
    /// Daihon reported a `[DRIFT]` warning for the plan's focus scenario.
    DaihonDrift,
    /// The worker changed files outside the step's expected scope.
    OffTrackChanges,
    /// Non-zero exit, timeout or launch failure.
    WorkerFailed,
    /// A step that must change files changed nothing.
    NoProgress,
    /// The overseer judged the result off-track from the output.
    OverseerJudgement,
}

impl DeviationKind {
    pub fn label_ja(self) -> &'static str {
        match self {
            DeviationKind::DaihonDrift => "Daihon の [DRIFT] 警告",
            DeviationKind::OffTrackChanges => "計画外のファイル変更（脇道）",
            DeviationKind::WorkerFailed => "作業エージェントの異常終了",
            DeviationKind::NoProgress => "成果物の変更なし（停滞）",
            DeviationKind::OverseerJudgement => "俯瞰エージェントの判断による差し戻し",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deviation {
    pub kind: DeviationKind,
    pub detail: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub scenario_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepBrief {
    pub position: i64,
    pub total: usize,
    pub title: String,
    pub kind: Option<TaskKind>,
    pub instructions: String,
    pub expected_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerResultBrief {
    pub worker: WorkerKind,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub changed_files: Vec<String>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub marker_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    pub command: String,
    pub purpose: String,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub duration_ms: u64,
}

// ---------------------------------------------------------------------------
// Requests / responses
// ---------------------------------------------------------------------------

/// Lightweight capability representation exchanged between orchestrator and brain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDraft {
    /// Required Daihon check ID (e.g. `"s1-c1"`).
    pub daihon_check_id: String,
    pub title: String,
    /// `"auto"` or `"manual"`.
    #[serde(default = "default_cap_mode")]
    pub mode: String,
    /// Concrete step-by-step human verification instructions for `"manual"` items.
    #[serde(default)]
    pub manual_steps: Vec<String>,
    /// Copy-pasteable commands for `"manual"` verification.
    #[serde(default)]
    pub manual_commands: Vec<String>,
}

fn default_cap_mode() -> String {
    "auto".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanRequest {
    pub project_name: String,
    pub project_root: Option<String>,
    pub request: String,
    /// Recent conversation (role, content), oldest first. Q&A excluded.
    pub conversation: Vec<(String, String)>,
    pub memories: Vec<MemorySnippet>,
    pub daihon: Option<DaihonBrief>,
    /// When true, ask the overseer to decompose the scenario into fine-grained
    /// independently verifiable parts (with no upper limit on count) that can
    /// be developed in parallel isolated worktrees.
    #[serde(default)]
    pub parallel_parts_mode: bool,
    /// Authoritative check items loaded from the existing Daihon scenario (source
    /// of truth). When non-empty, steps must map to these `daihon_check_id`s
    /// instead of inventing new ones.
    #[serde(default)]
    pub existing_capabilities: Vec<CapabilityDraft>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDraft {
    pub title: String,
    pub kind: Option<TaskKind>,
    pub instructions: String,
    #[serde(default)]
    pub expected_paths: Vec<String>,
    #[serde(default)]
    pub recommended_worker: Option<WorkerKind>,
    /// Short kebab-case identifier for this part (used in parallel-parts mode).
    #[serde(default)]
    pub part_key: Option<String>,
    /// `part_key`s that must be verified and merged before this part starts.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Required link to one or more `daihon_check_id`s that this part contributes to.
    #[serde(default)]
    pub capability_ids: Vec<String>,
    /// Human-readable acceptance criteria checked for this part alone.
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    /// Per-part unit/component test commands run inside this part's worktree.
    #[serde(default)]
    pub verification_commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationOption {
    pub label: String,
    #[serde(default)]
    pub recommended: bool,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationQuestion {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub options: Vec<ClarificationOption>,
}

/// Output of the pre-plan clarification check (no upper limit on question count).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClarifyDraft {
    pub needs_clarification: bool,
    pub intro: Option<String>,
    pub questions: Vec<ClarificationQuestion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDraft {
    pub goal: String,
    pub summary: String,
    pub approach: String,
    pub steps: Vec<StepDraft>,
    #[serde(default)]
    pub verification_commands: Vec<String>,
    #[serde(default)]
    pub usage_commands: Vec<String>,
    /// What each verification / usage command is meant to check (command →
    /// one Japanese sentence). Optional; the UI infers a purpose otherwise.
    #[serde(default)]
    pub command_purposes: BTreeMap<String, String>,
    #[serde(default)]
    pub deliverable: Option<String>,
    /// How past decisions / terms shaped this plan, with provenance.
    #[serde(default)]
    pub memory_references: Vec<String>,
    /// Explicit assumptions the overseer made on minor details so the user can
    /// spot mismatches on the PlanCard before approving.
    #[serde(default)]
    pub assumptions: Vec<String>,
    /// Proposed user-observable capabilities (only used when Daihon has no check
    /// items yet; written to Daihon only after the user reviews & approves).
    #[serde(default)]
    pub capabilities: Vec<CapabilityDraft>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewRequest {
    /// Rendered persistent overseer context (request, plan, summaries, memories).
    pub context_prompt: String,
    pub step: StepBrief,
    pub result: WorkerResultBrief,
    pub deviations: Vec<Deviation>,
    pub attempt: u32,
    pub max_attempts: u32,
    pub daihon: Option<DaihonBrief>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Continue,
    Retry,
    Abort,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecision {
    pub verdict: ReviewVerdict,
    /// Concise interpretation of the step's result (kept in the context).
    pub step_summary: String,
    /// Clear instruction that pulls the worker back on track (for Retry).
    #[serde(default)]
    pub correction_instruction: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QaProjectGroup {
    pub project_id: String,
    pub project_name: String,
    pub hits: Vec<MemorySnippet>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QaRequest {
    pub question: String,
    pub current_project_name: String,
    /// Never empty: with no hits the orchestrator answers "no record" itself.
    pub groups: Vec<QaProjectGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QaDraft {
    pub answer: String,
    pub cited_record_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub position: i64,
    pub title: String,
    pub worker: Option<String>,
    pub summary: String,
    pub attempts: i64,
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRequest {
    pub project_name: String,
    pub project_root: Option<String>,
    pub request: String,
    pub plan_summary: String,
    pub approach: String,
    pub deliverable: Option<String>,
    pub steps: Vec<StepOutcome>,
    pub verifications: Vec<VerificationResult>,
    pub usage_commands: Vec<String>,
    pub course_corrections: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportDraft {
    pub overview: String,
    pub usage_steps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub project_name: String,
    #[serde(default)]
    pub project_root: Option<String>,
    pub message: String,
    pub conversation: Vec<(String, String)>,
    pub memories: Vec<MemorySnippet>,
    pub active_plan: Option<String>,
    pub daihon: Option<DaihonBrief>,
    /// Ground-truth snapshot of currently running agents/sub-processes under Kantoku.
    #[serde(default)]
    pub active_agents: Vec<String>,
}

/// Request asking the overseer to write concrete human verification steps for a
/// `[manual]` capability item (used on demand for existing plans or when a
/// manual item lacks explicit steps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualGuideRequest {
    pub project_name: String,
    pub project_root: Option<String>,
    pub plan_goal: String,
    pub plan_approach: String,
    pub check_id: String,
    pub check_title: String,
    pub linked_parts: Vec<String>,
    pub usage_commands: Vec<String>,
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualGuideDraft {
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
}
