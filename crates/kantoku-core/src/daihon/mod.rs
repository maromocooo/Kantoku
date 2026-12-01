//! Bridge to Daihon, the scenario-driven development harness.
//!
//! [`DaihonClient::snapshot`] reads the script (v1 `scenarios/*.md` or v2
//! `daihon/`) through Daihon's shared crate `daihon-core` ([`script`]) —
//! statuses, steps, checks and their evidence — plus what older Daihon
//! versions left in the v1 state directory (`.daihon/NEXT_TASK.md`,
//! `.daihon/runs/*.json`). Checks people verified are recorded through
//! daihon-core too ([`DaihonClient::mark_check`], `by: human`).
//!
//! Kantoku never runs the `daihon` executable and has no parser of its own.

mod next_task;
pub mod script;
mod sync;

/// Daihon's shared crate (re-exported so the app and tests use the same
/// version as Kantoku).
pub use daihon_core;
pub use next_task::parse_next_task;
pub use script::{configured_dirs, read_scenarios};
pub use sync::{
    ensure_gitignore_entry, infer_target_scenario, is_valid_scenario_id, render_scenario_markdown, unique_scenario_id,
    DaihonSyncResult, SyncOutcome, AUTO_TAG, PLAN_ID_KEY,
};

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum DaihonError {
    #[error("project root does not exist: {0}")]
    MissingRoot(PathBuf),
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Parse(String),
    /// The scenario file Kantoku just wrote does not pass Daihon's format check.
    #[error("invalid scenario file: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, DaihonError>;

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioKind {
    #[default]
    Scenario,
    Togaki,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckMode {
    Auto,
    Manual,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pending,
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckItem {
    pub id: String,
    pub mode: CheckMode,
    pub state: CheckState,
    pub description: String,
    pub reason: Option<String>,
    /// Who recorded the current result and on what grounds (v2 `state/`;
    /// `None` when the check has no record yet, and for v1 scripts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<CheckEvidence>,
    /// v2: the record was made for an older definition of the check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// The grounds of a check result (daihon-core's `Record`, flattened for the UI).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckEvidence {
    /// `passed` / `failed` / `pending` as recorded.
    pub state: String,
    /// `script` / `judge` / `model` / `yakusha` / `human` / `legacy`.
    pub by: String,
    pub actor: Option<String>,
    pub at: Option<String>,
    pub summary: Option<String>,
    /// Re-run script (relative to the repository root).
    pub script: Option<String>,
    pub exit_code: Option<i64>,
    /// Log excerpt (clipped).
    pub log: Option<String>,
    /// The judge's probability, as written (`0.92`).
    pub probability: Option<String>,
    pub rehearsal: Option<String>,
    /// `virtual` / `real` (people's checks).
    pub env: Option<String>,
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioStep {
    pub number: u32,
    pub title: String,
    pub status: String,
    pub failed_check: Option<String>,
    pub checks: Vec<CheckItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DriftInfo {
    pub scenario_id: String,
    pub is_drifting: bool,
    pub consecutive_same_stop: u32,
    pub code_changes_without_progress: u32,
    pub stopped_step: Option<u32>,
    pub stopped_check: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioState {
    pub id: String,
    pub title: String,
    pub kind: ScenarioKind,
    pub parent: Option<String>,
    /// Set when this is a togaki whose parent scenario has not passed yet.
    pub blocked_by_parent: Option<String>,
    pub priority: String,
    pub status: String,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub path: Option<String>,
    pub passed_steps: u32,
    pub total_steps: u32,
    pub stopped_step: Option<u32>,
    pub failed_check: Option<String>,
    pub drift: Option<DriftInfo>,
    pub last_checked_at: Option<String>,
    pub last_checked_by: Option<String>,
    pub steps: Vec<ScenarioStep>,
    /// v2: the personas of the scenario's line (`@solo-dev`), primary first.
    #[serde(default)]
    pub personas: Vec<String>,
    /// v2: every dependency still waited for (`session-start`, `spike:x`).
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// v2: the group heading of the list (`### セッション`).
    #[serde(default)]
    pub group: Option<String>,
    /// Checks passed / all checks (v2 derived; v1 counted from the markers).
    #[serde(default)]
    pub passed_checks: u32,
    #[serde(default)]
    pub total_checks: u32,
}

impl ScenarioState {
    pub fn is_togaki(&self) -> bool {
        self.kind == ScenarioKind::Togaki
    }

    pub fn is_drifting(&self) -> bool {
        self.drift.as_ref().is_some_and(|d| d.is_drifting)
    }

    pub fn is_passed(&self) -> bool {
        self.status == "passed"
    }

    pub fn step(&self, number: u32) -> Option<&ScenarioStep> {
        self.steps.iter().find(|s| s.number == number)
    }

    /// The failing check item at the stopped step, if known.
    pub fn failed_check_item(&self) -> Option<&CheckItem> {
        let id = self.failed_check.as_deref()?;
        self.steps
            .iter()
            .flat_map(|s| s.checks.iter())
            .find(|c| c.id == id)
    }
}

/// `[DRIFT]` warning: a scenario stuck on the same step / check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftWarning {
    pub scenario_id: String,
    pub title: String,
    pub priority: String,
    pub stopped_step: Option<u32>,
    pub stopped_check: Option<String>,
    pub failed_check_text: Option<String>,
    pub consecutive_same_stop: u32,
    pub code_changes_without_progress: u32,
    pub reason: Option<String>,
}

impl DriftWarning {
    /// One-line form used in overseer prompts and the UI.
    pub fn to_line(&self) -> String {
        let step = self
            .stopped_step
            .map(|n| format!("Step {n}"))
            .unwrap_or_else(|| "Step ?".into());
        let check = self.stopped_check.as_deref().unwrap_or("?");
        format!(
            "[DRIFT] [{}] {} — {} ({}) で {} 回連続停止、進捗なしのコード変更 {} 回{}",
            self.priority,
            self.scenario_id,
            step,
            check,
            self.consecutive_same_stop,
            self.code_changes_without_progress,
            self.failed_check_text
                .as_deref()
                .map(|t| format!(": {t}"))
                .unwrap_or_default()
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextTask {
    pub updated_at: Option<String>,
    pub scenario_id: Option<String>,
    pub scenario_title: Option<String>,
    pub priority: Option<String>,
    pub stopped_step: Option<u32>,
    pub stopped_step_title: Option<String>,
    pub failed_check_id: Option<String>,
    pub failed_check_text: Option<String>,
    pub failed_reason: Option<String>,
    pub stagnation: Option<String>,
    pub drift_detected: bool,
    pub raw: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunCheckResult {
    pub check_id: String,
    pub mode: String,
    pub state: String,
    pub command_run: Option<String>,
    pub evidence: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunStepResult {
    pub step_number: u32,
    pub step_title: String,
    pub checks: Vec<RunCheckResult>,
}

/// One `.daihon/runs/*.json` watcher run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunRecord {
    pub run_id: String,
    pub scenario_id: String,
    pub watcher_agent: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub previous_status: Option<String>,
    pub new_status: Option<String>,
    pub stopped_step: Option<u32>,
    pub stopped_check: Option<String>,
    pub stopped_reason: Option<String>,
    pub step_results: Vec<RunStepResult>,
    pub drift: Option<DriftInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotSource {
    /// Only in snapshots saved by older versions (`daihon status --json`).
    Cli,
    Files,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaihonSnapshot {
    pub project_root: String,
    pub source: SnapshotSource,
    /// Ordered by priority, each parent scenario followed by its togaki.
    pub scenarios: Vec<ScenarioState>,
    pub next_task: Option<NextTask>,
    /// Latest run per scenario, ordered like `scenarios`.
    pub latest_runs: Vec<RunRecord>,
    pub drift_warnings: Vec<DriftWarning>,
    /// Scenario IDs that are `pending` or modified more recently than their
    /// last watch check (so the background watch should refresh them).
    #[serde(default)]
    pub stale_scenarios: Vec<String>,
    /// Older versions: why the `daihon` CLI was not used (always `None` now).
    #[serde(default)]
    pub cli_error: Option<String>,
    pub captured_at: String,
    /// `v1` / `v2` (`None` when the repository has no script).
    #[serde(default)]
    pub script_version: Option<String>,
    /// v2: scenarios the script decided not to do (`## 見送り`), with the reason.
    #[serde(default)]
    pub declined: Vec<DeclinedScenario>,
    /// v2: the personas of the script (id → display name).
    #[serde(default)]
    pub personas: Vec<PersonaInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeclinedScenario {
    pub id: String,
    pub summary: String,
    pub priority: Option<String>,
    pub personas: Vec<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersonaInfo {
    pub id: String,
    pub name: String,
}

impl DaihonSnapshot {
    pub fn scenario(&self, id: &str) -> Option<&ScenarioState> {
        self.scenarios.iter().find(|s| s.id == id)
    }

    pub fn togaki_of<'a>(&'a self, parent_id: &'a str) -> impl Iterator<Item = &'a ScenarioState> {
        self.scenarios
            .iter()
            .filter(move |s| s.is_togaki() && s.parent.as_deref() == Some(parent_id))
    }

    /// The first not-yet-passed scenario in priority order (parents before
    /// togaki) — what the overseer should push forward next.
    pub fn top_priority_open(&self) -> Option<&ScenarioState> {
        self.scenarios.iter().find(|s| !s.is_passed())
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Kept for compatibility with saved settings and older callers: every mode
/// reads the files through daihon-core now (the `daihon` CLI is not used).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode {
    #[default]
    Auto,
    CliOnly,
    FilesOnly,
}

/// What [`DaihonClient::mark_check`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckMarked {
    pub scenario_id: String,
    pub check_id: String,
    pub passed: bool,
    /// The scenario's status after the record.
    pub new_status: String,
    /// One line for people (`updated demo / s1-c2 -> [x] (passed)`).
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct DaihonClient {
    project_root: PathBuf,
}

impl DaihonClient {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        let raw = project_root.into();
        let project_root = raw
            .to_str()
            .and_then(crate::normalize_dir_path)
            .unwrap_or(raw);
        Self { project_root }
    }

    /// No-op kept for older callers (every mode reads the files).
    pub fn with_mode(self, _mode: SnapshotMode) -> Self {
        self
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    fn check_root(&self) -> Result<()> {
        if self.project_root.is_dir() {
            Ok(())
        } else {
            Err(DaihonError::MissingRoot(self.project_root.clone()))
        }
    }

    /// Snapshot built purely from files under the project root.
    pub fn snapshot_from_files(&self) -> Result<DaihonSnapshot> {
        self.check_root()?;
        snapshot_from_files(&self.project_root)
    }

    /// The script as it is now (through daihon-core).
    pub fn snapshot(&self) -> Result<DaihonSnapshot> {
        self.snapshot_from_files()
    }

    /// Record a check people verified (primarily `[manual]` checks) through
    /// daihon-core with `by: human`: v1 is written back into the scenario
    /// file (minimal diff), v2 into `state/scenarios/<id>.json`.
    pub fn mark_check(&self, scenario_id: &str, check_id: &str, passed: bool, reason: Option<&str>) -> Result<CheckMarked> {
        self.check_root()?;
        mark_check_in_files(&self.project_root, scenario_id, check_id, passed, reason)
    }
}

/// Record a check through daihon-core (`by: human`): v1 is written back into
/// the scenario file (minimal diff), v2 into `state/scenarios/<id>.json`.
fn mark_check_in_files(
    root: &Path,
    scenario_id: &str,
    check_id: &str,
    passed: bool,
    reason: Option<&str>,
) -> Result<CheckMarked> {
    use daihon_core::{By, CheckRecord, RecordState};
    let mut project = script::open_project(root)?
        .ok_or_else(|| DaihonError::Parse(format!("scenario `{scenario_id}` not found (no Daihon script)")))?;
    if project.script.scenario(scenario_id).is_none() {
        return Err(DaihonError::Parse(format!("scenario `{scenario_id}` not found")));
    }
    let clean_reason = reason.map(str::trim).filter(|s| !s.is_empty());
    let mut record = CheckRecord::new(
        if passed { RecordState::Passed } else { RecordState::Failed },
        By::Human,
    )
    .actor("owner");
    if !passed {
        record = record.summary(clean_reason.unwrap_or("人が確かめて落ちた（理由の記入なし）"));
    }
    use crate::redact::RedactedWrites;
    project
        .record_check_redacted(scenario_id, check_id, record)
        .map_err(script::core_err)?;
    let new_status = script::scenarios_of(&project)
        .into_iter()
        .find(|s| s.id == scenario_id)
        .map(|s| s.status)
        .unwrap_or_default();
    let new_box = if passed { "[x]" } else { "[!]" };
    Ok(CheckMarked {
        scenario_id: scenario_id.to_string(),
        check_id: check_id.to_string(),
        passed,
        message: format!("updated {scenario_id} / {check_id} -> {new_box} ({new_status})"),
        new_status,
    })
}

// ---------------------------------------------------------------------------
// File readers
// ---------------------------------------------------------------------------

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> DaihonError + '_ {
    move |source| DaihonError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub fn read_next_task(root: &Path) -> Result<Option<NextTask>> {
    let (_, state) = configured_dirs(root);
    let path = state.join("NEXT_TASK.md");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(parse_next_task(&text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path)(e)),
    }
}

fn run_file_names(root: &Path) -> Result<Vec<String>> {
    let (_, state) = configured_dirs(root);
    let dir = state.join("runs");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(io_err(&dir))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    Ok(names)
}

/// All parseable run records as `(file name, record)`, oldest first.
/// Unparseable files are skipped rather than failing the whole snapshot.
pub fn read_runs(root: &Path) -> Result<Vec<(String, RunRecord)>> {
    let (_, state) = configured_dirs(root);
    let dir = state.join("runs");
    let mut out = Vec::new();
    for name in run_file_names(root)? {
        let path = dir.join(&name);
        let text = std::fs::read_to_string(&path).map_err(io_err(&path))?;
        if let Ok(run) = serde_json::from_str::<RunRecord>(&text) {
            out.push((name, run));
        }
    }
    out.sort_by(|a, b| {
        let ka = a.1.finished_at.as_deref().or(a.1.started_at.as_deref()).unwrap_or("");
        let kb = b.1.finished_at.as_deref().or(b.1.started_at.as_deref()).unwrap_or("");
        ka.cmp(kb).then_with(|| a.0.cmp(&b.0))
    });
    Ok(out)
}

fn priority_rank(p: &str) -> u32 {
    p.trim_start_matches(['P', 'p']).parse().unwrap_or(99)
}

/// Priority order with each parent immediately followed by its togaki.
fn order_scenarios(mut all: Vec<ScenarioState>) -> Vec<ScenarioState> {
    all.sort_by(|a, b| {
        priority_rank(&a.priority)
            .cmp(&priority_rank(&b.priority))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.id.cmp(&b.id))
    });
    let ids: HashSet<String> = all.iter().map(|s| s.id.clone()).collect();
    let (children, roots): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| {
        s.is_togaki() && s.parent.as_ref().is_some_and(|p| ids.contains(p))
    });
    let mut out = Vec::new();
    for root in roots {
        let id = root.id.clone();
        out.push(root);
        out.extend(
            children
                .iter()
                .filter(|c| c.parent.as_deref() == Some(id.as_str()))
                .cloned(),
        );
    }
    // Togaki nested under another togaki: keep them rather than lose them.
    for c in &children {
        if !out.iter().any(|s| s.id == c.id) {
            out.push(c.clone());
        }
    }
    out
}

fn snapshot_from_files(root: &Path) -> Result<DaihonSnapshot> {
    if !root.is_dir() {
        return Err(DaihonError::MissingRoot(root.to_path_buf()));
    }
    let project = script::open_project(root)?;
    let mut scenarios = project.as_ref().map(script::scenarios_of).unwrap_or_default();
    let overview = project.as_ref().map(script::overview_of);
    let runs = read_runs(root)?;

    // Drift comes from the latest run of each scenario.
    let mut latest: BTreeMap<&str, &RunRecord> = BTreeMap::new();
    for (_, r) in &runs {
        latest.insert(r.scenario_id.as_str(), r);
    }
    let statuses: BTreeMap<String, String> = scenarios
        .iter()
        .map(|s| (s.id.clone(), s.status.clone()))
        .collect();
    for s in &mut scenarios {
        if let Some(run) = latest.get(s.id.as_str()) {
            s.drift = run.drift.clone();
        }
        if s.is_togaki() {
            if let Some(parent) = &s.parent {
                if statuses.get(parent).is_some_and(|st| st != "passed") {
                    s.blocked_by_parent = Some(parent.clone());
                }
            }
        }
    }
    let mut snap = assemble(
        root,
        SnapshotSource::Files,
        order_scenarios(scenarios),
        read_next_task(root)?,
        runs,
        None,
    );
    if let Some(o) = overview {
        snap.script_version = Some(o.version);
        snap.declined = o.declined;
        snap.personas = o.personas;
    }
    Ok(snap)
}

fn scenario_file_modified_after_check(s: &ScenarioState) -> bool {
    let Some(path) = s.path.as_deref() else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return false;
    };
    let Some(checked_raw) = s.last_checked_at.as_deref() else {
        return true;
    };
    let Ok(checked) = chrono::DateTime::parse_from_rfc3339(checked_raw) else {
        return false;
    };
    let mtime_dt: chrono::DateTime<chrono::Utc> = mtime.into();
    // Allow 2 seconds of slack for the watch writing the scenario file itself.
    mtime_dt > checked.with_timezone(&chrono::Utc) + chrono::Duration::seconds(2)
}

fn assemble(
    root: &Path,
    source: SnapshotSource,
    mut scenarios: Vec<ScenarioState>,
    mut next_task: Option<NextTask>,
    runs: Vec<(String, RunRecord)>,
    cli_error: Option<String>,
) -> DaihonSnapshot {
    let mut latest: BTreeMap<String, RunRecord> = BTreeMap::new();
    for (_, r) in runs {
        latest.insert(r.scenario_id.clone(), r);
    }
    let mut stale_scenarios = Vec::new();
    for s in &mut scenarios {
        let is_pending = s.status == "pending";
        if is_pending {
            // A pending/reset scenario has not been evaluated in its current form;
            // suppress ghost drift warnings carried over from pre-edit run files.
            s.drift = None;
        }
        if is_pending || (!s.is_passed() && scenario_file_modified_after_check(s)) {
            stale_scenarios.push(s.id.clone());
        }
    }
    if let Some(nt) = &next_task {
        if let Some(sid) = nt.scenario_id.as_deref() {
            if scenarios.iter().any(|s| s.id == sid && s.status == "pending") {
                next_task = None;
            }
        }
    }
    let latest_runs = scenarios
        .iter()
        .filter_map(|s| latest.get(&s.id).cloned())
        .collect();
    let drift_warnings = scenarios
        .iter()
        .filter(|s| s.is_drifting())
        .map(|s| {
            let d = s.drift.clone().unwrap_or_default();
            DriftWarning {
                scenario_id: s.id.clone(),
                title: s.title.clone(),
                priority: s.priority.clone(),
                stopped_step: d.stopped_step.or(s.stopped_step),
                stopped_check: d.stopped_check.clone().or_else(|| s.failed_check.clone()),
                failed_check_text: s.failed_check_item().map(|c| c.description.clone()),
                consecutive_same_stop: d.consecutive_same_stop,
                code_changes_without_progress: d.code_changes_without_progress,
                reason: d.reason,
            }
        })
        .collect();
    DaihonSnapshot {
        project_root: root.to_string_lossy().into_owned(),
        source,
        scenarios,
        next_task,
        latest_runs,
        drift_warnings,
        stale_scenarios,
        cli_error,
        captured_at: chrono::Utc::now().to_rfc3339(),
        script_version: None,
        declined: Vec::new(),
        personas: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, prio: &str, kind: ScenarioKind, parent: Option<&str>) -> ScenarioState {
        ScenarioState {
            id: id.into(),
            title: id.into(),
            kind,
            parent: parent.map(Into::into),
            blocked_by_parent: None,
            priority: prio.into(),
            status: "pending".into(),
            summary: None,
            tags: vec![],
            path: Some(format!("{id}.md")),
            passed_steps: 0,
            total_steps: 0,
            stopped_step: None,
            failed_check: None,
            drift: None,
            last_checked_at: None,
            last_checked_by: None,
            steps: vec![],
            personas: vec![],
            blocked_by: vec![],
            group: None,
            passed_checks: 0,
            total_checks: 0,
        }
    }

    #[test]
    fn ordering_puts_togaki_after_parent() {
        let ordered = order_scenarios(vec![
            s("t1", "P1", ScenarioKind::Togaki, Some("root")),
            s("other", "P1", ScenarioKind::Scenario, None),
            s("root", "P0", ScenarioKind::Scenario, None),
            s("orphan", "P2", ScenarioKind::Togaki, Some("missing")),
        ]);
        let ids: Vec<_> = ordered.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["root", "t1", "other", "orphan"]);
    }

    #[test]
    fn drift_warning_line_mentions_step_and_count() {
        let w = DriftWarning {
            scenario_id: "x".into(),
            title: "t".into(),
            priority: "P0".into(),
            stopped_step: Some(2),
            stopped_check: Some("s2-c1".into()),
            failed_check_text: Some("動く".into()),
            consecutive_same_stop: 3,
            code_changes_without_progress: 2,
            reason: None,
        };
        let line = w.to_line();
        assert!(line.starts_with("[DRIFT] [P0] x"));
        assert!(line.contains("Step 2 (s2-c1)"));
        assert!(line.contains("3 回連続"));
    }

    #[test]
    fn snapshots_never_need_the_daihon_binary() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [SnapshotMode::Auto, SnapshotMode::CliOnly, SnapshotMode::FilesOnly] {
            let snap = DaihonClient::new(dir.path()).with_mode(mode).snapshot().unwrap();
            assert_eq!(snap.source, SnapshotSource::Files);
            assert!(snap.cli_error.is_none());
            assert!(snap.scenarios.is_empty());
        }
    }

    #[test]
    fn missing_root_is_an_error_even_in_auto_mode() {
        let client = DaihonClient::new("/nonexistent/kantoku-root");
        assert!(matches!(client.snapshot(), Err(DaihonError::MissingRoot(_))));
    }

    #[test]
    fn pending_scenario_suppresses_ghost_drift_and_next_task_and_marks_stale() {
        let mut pending = s("veilvoice-e2e", "P0", ScenarioKind::Scenario, None);
        pending.status = "pending".into();
        pending.drift = Some(DriftInfo {
            scenario_id: "veilvoice-e2e".into(),
            is_drifting: true,
            consecutive_same_stop: 8,
            code_changes_without_progress: 0,
            stopped_step: Some(1),
            stopped_check: Some("s1-c1".into()),
            reason: Some("old windows drift".into()),
        });
        let ghost_next = NextTask {
            scenario_id: Some("veilvoice-e2e".into()),
            scenario_title: Some("old".into()),
            priority: Some("P0".into()),
            stopped_step: Some(1),
            stopped_step_title: Some("Step 1: old".into()),
            failed_check_id: Some("s1-c1".into()),
            failed_check_text: Some("old windows check".into()),
            ..Default::default()
        };
        let snap = assemble(
            Path::new("/tmp/proj"),
            SnapshotSource::Files,
            vec![pending],
            Some(ghost_next),
            vec![],
            None,
        );
        assert!(snap.drift_warnings.is_empty(), "pending scenario must not show ghost drift");
        assert!(snap.next_task.is_none(), "pending scenario must not show ghost next_task");
        assert_eq!(snap.stale_scenarios, vec!["veilvoice-e2e".to_string()]);
    }

    #[test]
    fn mark_check_updates_scenario_file_and_status_in_files_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let scen_dir = dir.path().join("scenarios");
        std::fs::create_dir_all(&scen_dir).unwrap();
        std::fs::write(
            scen_dir.join("01-demo.md"),
            "---\nid: demo-s\ntitle: Demo\npriority: P0\nstatus: ready_for_manual\n---\n\n## ステップ\n\n### Step 1: 確認\n- [x] [auto] s1-c1: 自動OK\n- [ ] [manual] s1-c2: 実機で文字化けしない\n",
        )
        .unwrap();

        let client = DaihonClient::new(dir.path()).with_mode(SnapshotMode::FilesOnly);
        // Mark NG with reason first
        let ng = client.mark_check("demo-s", "s1-c2", false, Some("Shift_JISで化けた")).unwrap();
        assert!(!ng.passed);
        assert_eq!(ng.new_status, "failed");
        let snap_ng = client.snapshot().unwrap();
        assert_eq!(snap_ng.scenarios[0].status, "failed");
        assert_eq!(snap_ng.scenarios[0].steps[0].checks[1].state, CheckState::Failed);
        assert_eq!(
            snap_ng.scenarios[0].steps[0].checks[1].reason.as_deref(),
            Some("Shift_JISで化けた")
        );

        // Now mark OK -> scenario becomes passed and old reason is removed
        let ok = client.mark_check("demo-s", "s1-c2", true, None).unwrap();
        assert!(ok.passed);
        let snap_ok = client.snapshot().unwrap();
        assert_eq!(snap_ok.scenarios[0].status, "passed");
        assert_eq!(snap_ok.scenarios[0].steps[0].checks[1].state, CheckState::Passed);
        assert_eq!(snap_ok.scenarios[0].steps[0].checks[1].reason, None);
    }
}
