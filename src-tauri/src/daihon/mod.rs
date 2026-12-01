//! Bridge to Daihon, the scenario-driven development harness.
//!
//! [`DaihonClient::snapshot`] prefers `daihon status --json` (authoritative
//! for computed fields such as drift and blocked-by-parent) and enriches it
//! with step / check detail parsed from `scenarios/*.md`. When the CLI is not
//! installed or fails, the same snapshot is rebuilt from the files alone
//! (`scenarios/*.md`, `.daihon/NEXT_TASK.md`, `.daihon/runs/*.json`).

mod parse;
mod sync;

pub use parse::{parse_next_task, parse_scenario, split_frontmatter, FmValue};
pub use sync::{
    ensure_gitignore_entry, infer_target_scenario, is_valid_scenario_id, render_scenario_markdown, unique_scenario_id,
    DaihonSyncResult, SyncOutcome, AUTO_TAG, PLAN_ID_KEY,
};

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    #[error("failed to launch `{binary}`: {source}")]
    Spawn {
        binary: String,
        source: std::io::Error,
    },
    #[error("`daihon {command}` exited with {code:?}: {stderr}")]
    CommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("`daihon {command}` timed out after {secs}s")]
    Timeout { command: String, secs: u64 },
    #[error("cannot parse daihon output: {0}")]
    Parse(String),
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
    /// last watch check (so background `daihon watch` should refresh them).
    #[serde(default)]
    pub stale_scenarios: Vec<String>,
    /// Why the CLI path was not used, when the snapshot fell back to files.
    pub cli_error: Option<String>,
    pub captured_at: String,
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
// CLI JSON (`daihon status --json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct CliStatusEntry {
    id: String,
    kind: Option<String>,
    parent: Option<String>,
    blocked_by_parent: Option<String>,
    priority: Option<String>,
    status: Option<String>,
    title: Option<String>,
    passed_steps: u32,
    total_steps: u32,
    stopped_step: Option<u32>,
    failed_check: Option<String>,
    drift: Option<DriftInfo>,
    last_checked_at: Option<String>,
    last_checked_by: Option<String>,
    path: Option<String>,
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode {
    /// Try the CLI, fall back to files on any CLI failure.
    #[default]
    Auto,
    CliOnly,
    FilesOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchOptions {
    pub scenario: Option<String>,
    pub dry_run_notify: bool,
    /// Optional environment variables forwarded to `daihon watch` (e.g. `DAIHON_NTFY_TOPIC`).
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Run records written by this watch invocation.
    pub new_runs: Vec<RunRecord>,
}

#[derive(Debug, Clone)]
pub struct DaihonClient {
    project_root: PathBuf,
    binary: PathBuf,
    mode: SnapshotMode,
    status_timeout: Duration,
    watch_timeout: Duration,
}

impl DaihonClient {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        let raw = project_root.into();
        let project_root = raw
            .to_str()
            .and_then(crate::normalize_dir_path)
            .unwrap_or(raw);
        Self {
            project_root,
            binary: PathBuf::from("daihon"),
            mode: SnapshotMode::Auto,
            status_timeout: Duration::from_secs(20),
            watch_timeout: Duration::from_secs(900),
        }
    }

    /// Use a specific `daihon` executable (tests point this at a mock).
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn with_mode(mut self, mode: SnapshotMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_timeouts(mut self, status: Duration, watch: Duration) -> Self {
        self.status_timeout = status;
        self.watch_timeout = watch;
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

    fn run_cli(&self, args: &[&str], timeout: Duration) -> Result<CommandOutput> {
        let mut cmd = Command::new(&self.binary);
        cmd.arg("--workdir")
            .arg(&self.project_root)
            .args(args)
            .current_dir(&self.project_root);
        run_with_timeout(cmd, timeout, &self.binary.to_string_lossy(), &args.join(" "))
    }

    /// Raw `daihon status --json`, merged with parsed scenario files.
    pub fn snapshot_from_cli(&self) -> Result<DaihonSnapshot> {
        self.check_root()?;
        let out = self.run_cli(&["status", "--json"], self.status_timeout)?;
        if out.code != Some(0) {
            return Err(DaihonError::CommandFailed {
                command: "status --json".into(),
                code: out.code,
                stderr: out.stderr,
            });
        }
        let entries: Vec<CliStatusEntry> = serde_json::from_str(out.stdout.trim())
            .map_err(|e| DaihonError::Parse(format!("status --json: {e}")))?;

        let files = read_scenarios(&self.project_root)?;
        let mut by_id: BTreeMap<String, ScenarioState> =
            files.into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut scenarios = Vec::new();
        for e in entries {
            let mut s = by_id.remove(&e.id).unwrap_or_else(|| ScenarioState {
                id: e.id.clone(),
                title: e.id.clone(),
                kind: ScenarioKind::Scenario,
                parent: None,
                blocked_by_parent: None,
                priority: "P9".into(),
                status: "pending".into(),
                summary: None,
                tags: Vec::new(),
                path: None,
                passed_steps: 0,
                total_steps: 0,
                stopped_step: None,
                failed_check: None,
                drift: None,
                last_checked_at: None,
                last_checked_by: None,
                steps: Vec::new(),
            });
            // CLI values are authoritative for computed fields.
            if let Some(t) = e.title {
                s.title = t;
            }
            s.kind = match e.kind.as_deref() {
                Some("togaki") => ScenarioKind::Togaki,
                Some(_) => ScenarioKind::Scenario,
                None => s.kind,
            };
            s.parent = e.parent.or(s.parent);
            s.blocked_by_parent = e.blocked_by_parent;
            if let Some(p) = e.priority {
                s.priority = p;
            }
            if let Some(st) = e.status {
                s.status = st;
            }
            s.passed_steps = e.passed_steps;
            s.total_steps = e.total_steps.max(s.steps.len() as u32);
            s.stopped_step = e.stopped_step;
            s.failed_check = e.failed_check;
            s.drift = e.drift;
            s.last_checked_at = e.last_checked_at.or(s.last_checked_at);
            s.last_checked_by = e.last_checked_by.or(s.last_checked_by);
            s.path = e.path.or(s.path);
            scenarios.push(s);
        }
        // Files the CLI did not report (e.g. newly added) are kept, not dropped.
        scenarios.extend(by_id.into_values());
        let scenarios = order_scenarios(scenarios);

        let runs = read_runs(&self.project_root)?;
        Ok(assemble(
            &self.project_root,
            SnapshotSource::Cli,
            scenarios,
            read_next_task(&self.project_root)?,
            runs,
            None,
        ))
    }

    /// Snapshot built purely from files under the project root.
    pub fn snapshot_from_files(&self) -> Result<DaihonSnapshot> {
        self.check_root()?;
        snapshot_from_files(&self.project_root, None)
    }

    pub fn snapshot(&self) -> Result<DaihonSnapshot> {
        match self.mode {
            SnapshotMode::CliOnly => self.snapshot_from_cli(),
            SnapshotMode::FilesOnly => self.snapshot_from_files(),
            SnapshotMode::Auto => match self.snapshot_from_cli() {
                Ok(s) => Ok(s),
                Err(DaihonError::MissingRoot(p)) => Err(DaihonError::MissingRoot(p)),
                Err(e) => snapshot_from_files(&self.project_root, Some(e.to_string())),
            },
        }
    }

    /// Run `daihon watch` (a separate watcher agent verifies scenarios) and
    /// return the run records it produced.
    pub fn watch(&self, opts: &WatchOptions) -> Result<WatchOutcome> {
        self.watch_with_progress(opts, &mut |_| {})
    }

    /// Like [`Self::watch`], streaming periodic heartbeats and stderr lines
    /// while the watcher agent runs so the UI can show live progress.
    pub fn watch_with_progress(
        &self,
        opts: &WatchOptions,
        on_progress: &mut dyn FnMut(crate::process::ProcessProgress),
    ) -> Result<WatchOutcome> {
        self.check_root()?;
        let before: HashSet<String> = run_file_names(&self.project_root)?.into_iter().collect();
        let mut spec = crate::process::CommandSpec::new(self.binary.to_string_lossy().into_owned())
            .arg("--workdir")
            .arg(self.project_root.to_string_lossy().into_owned())
            .arg("watch")
            .cwd(&self.project_root);
        let mut display_args = vec!["watch"];
        if let Some(id) = opts.scenario.as_deref() {
            spec = spec.arg("--scenario").arg(id);
            display_args.push("--scenario");
            display_args.push(id);
        }
        if opts.dry_run_notify {
            spec = spec.arg("--dry-run-notify");
            display_args.push("--dry-run-notify");
        }
        for (k, v) in &opts.env {
            spec = spec.env(k, v);
        }
        let out = crate::process::run_with_progress(
            &spec,
            self.watch_timeout,
            Some(Duration::from_secs(15)),
            on_progress,
        )
        .map_err(|e| match e {
            crate::process::ProcessError::Spawn { program, source } => DaihonError::Spawn {
                binary: program,
                source,
            },
        })?;
        if out.timed_out {
            return Err(DaihonError::Timeout {
                command: display_args.join(" "),
                secs: self.watch_timeout.as_secs(),
            });
        }
        let new_runs = read_runs(&self.project_root)?
            .into_iter()
            .filter(|(name, _)| !before.contains(name))
            .map(|(_, r)| r)
            .collect();
        Ok(WatchOutcome {
            success: out.exit_code == Some(0),
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            new_runs,
        })
    }

    /// Update a check item's state (primarily `[manual]` checks verified by the
    /// user) via `daihon check <scenario_id> <check_id> --pass|--fail`.
    /// Falls back to updating the scenario markdown file directly in
    /// `SnapshotMode::FilesOnly` or when the `daihon` CLI binary is unavailable.
    pub fn mark_check(
        &self,
        scenario_id: &str,
        check_id: &str,
        passed: bool,
        reason: Option<&str>,
        dry_run_notify: bool,
        env: &[(String, String)],
    ) -> Result<WatchOutcome> {
        self.check_root()?;
        if self.mode == SnapshotMode::FilesOnly {
            return mark_check_in_files(&self.project_root, scenario_id, check_id, passed, reason);
        }
        let mut spec = crate::process::CommandSpec::new(self.binary.to_string_lossy().into_owned())
            .arg("--workdir")
            .arg(self.project_root.to_string_lossy().into_owned())
            .arg("check")
            .arg(scenario_id)
            .arg(check_id)
            .arg(if passed { "--pass" } else { "--fail" })
            .cwd(&self.project_root);
        if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
            spec = spec.arg("--reason").arg(r);
        }
        if dry_run_notify {
            spec = spec.arg("--dry-run-notify");
        }
        for (k, v) in env {
            spec = spec.env(k, v);
        }
        let out = match crate::process::run_with_progress(&spec, self.status_timeout, None, &mut |_| {}) {
            Ok(out) => out,
            Err(crate::process::ProcessError::Spawn { program, source }) => {
                if self.mode == SnapshotMode::Auto {
                    return mark_check_in_files(&self.project_root, scenario_id, check_id, passed, reason);
                }
                return Err(DaihonError::Spawn {
                    binary: program,
                    source,
                });
            }
        };
        if out.timed_out {
            return Err(DaihonError::Timeout {
                command: format!("check {scenario_id} {check_id}"),
                secs: self.status_timeout.as_secs(),
            });
        }
        if out.exit_code != Some(0) {
            return Err(DaihonError::CommandFailed {
                command: format!("check {scenario_id} {check_id}"),
                code: out.exit_code,
                stderr: if out.stderr.trim().is_empty() {
                    out.stdout.trim().to_string()
                } else {
                    out.stderr.trim().to_string()
                },
            });
        }
        Ok(WatchOutcome {
            success: true,
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            new_runs: vec![],
        })
    }
}

fn mark_check_in_files(
    root: &Path,
    scenario_id: &str,
    check_id: &str,
    passed: bool,
    reason: Option<&str>,
) -> Result<WatchOutcome> {
    let scenarios = read_scenarios(root)?;
    let target = scenarios
        .iter()
        .find(|s| s.id == scenario_id)
        .ok_or_else(|| DaihonError::Parse(format!("scenario `{scenario_id}` not found")))?;
    let rel = target
        .path
        .as_deref()
        .ok_or_else(|| DaihonError::Parse(format!("scenario `{scenario_id}` has no path")))?;
    let path = root.join(rel);
    let raw = std::fs::read_to_string(&path).map_err(io_err(&path))?;
    let new_box = if passed { "[x]" } else { "[!]" };
    let clean_reason = reason.map(str::trim).filter(|s| !s.is_empty());

    let mut out_lines: Vec<String> = Vec::new();
    let lines: Vec<&str> = raw.lines().collect();
    let mut i = 0usize;
    let mut found = false;
    while i < lines.len() {
        let line = lines[i];
        if let Some(replaced) = replace_check_line(line, check_id, new_box) {
            found = true;
            out_lines.push(replaced);
            // Consume any immediately following indented `- reason:` line.
            if i + 1 < lines.len() && lines[i + 1].trim_start().starts_with("- reason:") {
                i += 1;
            }
            if !passed {
                if let Some(r) = clean_reason {
                    out_lines.push(format!("  - reason: {r}"));
                }
            }
        } else {
            out_lines.push(line.to_string());
        }
        i += 1;
    }
    if !found {
        return Err(DaihonError::Parse(format!(
            "check `{check_id}` not found in scenario `{scenario_id}`"
        )));
    }
    let mut updated = out_lines.join("\n");
    if raw.ends_with('\n') {
        updated.push('\n');
    }

    // Re-parse to compute updated scenario status and bump `last_checked_at`.
    let parsed = parse_scenario(&updated, Some(rel))
        .ok_or_else(|| DaihonError::Parse(format!("failed to re-parse scenario `{scenario_id}`")))?;
    let all_checks: Vec<&CheckItem> = parsed.steps.iter().flat_map(|st| st.checks.iter()).collect();
    let new_status = if all_checks.iter().any(|c| c.state == CheckState::Failed) {
        "failed"
    } else if !all_checks.is_empty() && all_checks.iter().all(|c| c.state == CheckState::Passed) {
        "passed"
    } else if !all_checks.is_empty()
        && all_checks
            .iter()
            .filter(|c| c.mode == CheckMode::Auto)
            .all(|c| c.state == CheckState::Passed)
        && all_checks
            .iter()
            .any(|c| c.mode == CheckMode::Manual && c.state == CheckState::Pending)
    {
        "ready_for_manual"
    } else {
        parsed.status.as_str()
    };
    let now = chrono::Utc::now().to_rfc3339();
    updated = update_frontmatter_fields(&updated, new_status, &now);
    std::fs::write(&path, &updated).map_err(io_err(&path))?;
    Ok(WatchOutcome {
        success: true,
        exit_code: Some(0),
        stdout: format!("updated {scenario_id} / {check_id} -> {new_box} ({new_status})"),
        stderr: String::new(),
        new_runs: vec![],
    })
}

fn replace_check_line(line: &str, check_id: &str, new_box: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    let after_dash = trimmed.strip_prefix("- [")?;
    if after_dash.len() < 3 || after_dash.as_bytes()[1] != b']' {
        return None;
    }
    let rest = &after_dash[2..];
    let rest_trim = rest.trim_start();
    let id_body = if let Some(after_mode) = rest_trim.strip_prefix('[') {
        let close = after_mode.find(']')?;
        after_mode[close + 1..].trim_start()
    } else {
        rest_trim
    };
    let candidate = id_body
        .split(|c: char| c == ':' || c == '：' || c.is_whitespace())
        .next()?;
    if candidate != check_id {
        return None;
    }
    Some(format!("{}- {new_box}{rest}", &line[..indent_len]))
}

fn update_frontmatter_fields(md: &str, status: &str, checked_at: &str) -> String {
    let mut lines: Vec<String> = md.lines().map(ToString::to_string).collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return md.to_string();
    }
    let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---").map(|i| i + 1) else {
        return md.to_string();
    };
    let mut saw_status = false;
    let mut saw_checked = false;
    for line in &mut lines[1..end_idx] {
        if line.starts_with("status:") {
            *line = format!("status: {status}");
            saw_status = true;
        } else if line.starts_with("last_checked_at:") {
            *line = format!("last_checked_at: {checked_at}");
            saw_checked = true;
        }
    }
    let mut insert_at = end_idx;
    if !saw_status {
        lines.insert(insert_at, format!("status: {status}"));
        insert_at += 1;
    }
    if !saw_checked {
        lines.insert(insert_at, format!("last_checked_at: {checked_at}"));
    }
    let mut out = lines.join("\n");
    if md.ends_with('\n') {
        out.push('\n');
    }
    out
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

/// `scenarios_dir` / `state_dir` from `.daihon.toml` (defaults otherwise).
fn configured_dirs(root: &Path) -> (PathBuf, PathBuf) {
    let mut scenarios = "scenarios".to_string();
    let mut state = ".daihon".to_string();
    if let Ok(text) = std::fs::read_to_string(root.join(".daihon.toml")) {
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                break; // only top-level keys
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').to_string();
                match k.trim() {
                    "scenarios_dir" if !v.is_empty() => scenarios = v,
                    "state_dir" if !v.is_empty() => state = v,
                    _ => {}
                }
            }
        }
    }
    (root.join(scenarios), root.join(state))
}

pub fn read_scenarios(root: &Path) -> Result<Vec<ScenarioState>> {
    let (dir, _) = configured_dirs(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(io_err(&dir))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for p in paths {
        let text = std::fs::read_to_string(&p).map_err(io_err(&p))?;
        if let Some(s) = parse_scenario(&text, Some(&p.to_string_lossy())) {
            out.push(s);
        }
    }
    Ok(out)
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

fn snapshot_from_files(root: &Path, cli_error: Option<String>) -> Result<DaihonSnapshot> {
    if !root.is_dir() {
        return Err(DaihonError::MissingRoot(root.to_path_buf()));
    }
    let mut scenarios = read_scenarios(root)?;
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
    Ok(assemble(
        root,
        SnapshotSource::Files,
        order_scenarios(scenarios),
        read_next_task(root)?,
        runs,
        cli_error,
    ))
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
    // Allow 2 seconds of slack for `daihon watch` writing the scenario file itself.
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
    }
}

// ---------------------------------------------------------------------------
// Process helper
// ---------------------------------------------------------------------------

struct CommandOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    binary: &str,
    command: &str,
) -> Result<CommandOutput> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| DaihonError::Spawn {
            binary: binary.to_string(),
            source,
        })?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(DaihonError::Timeout {
                    command: command.to_string(),
                    secs: timeout.as_secs(),
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(source) => {
                return Err(DaihonError::Spawn {
                    binary: binary.to_string(),
                    source,
                })
            }
        }
    };
    Ok(CommandOutput {
        code: status.code(),
        stdout: out_reader.join().unwrap_or_default(),
        stderr: err_reader.join().unwrap_or_default(),
    })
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
    fn missing_binary_falls_back_to_files_in_auto_mode() {
        let dir = tempfile::tempdir().unwrap();
        let client = DaihonClient::new(dir.path()).with_binary("/nonexistent/daihon-bin");
        let snap = client.snapshot().unwrap();
        assert_eq!(snap.source, SnapshotSource::Files);
        assert!(snap.cli_error.is_some());
        assert!(snap.scenarios.is_empty());
        assert!(matches!(
            client.clone().with_mode(SnapshotMode::CliOnly).snapshot(),
            Err(DaihonError::Spawn { .. })
        ));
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
        let ng = client
            .mark_check("demo-s", "s1-c2", false, Some("Shift_JISで化けた"), true, &[])
            .unwrap();
        assert!(ng.success);
        let snap_ng = client.snapshot().unwrap();
        assert_eq!(snap_ng.scenarios[0].status, "failed");
        assert_eq!(snap_ng.scenarios[0].steps[0].checks[1].state, CheckState::Failed);
        assert_eq!(
            snap_ng.scenarios[0].steps[0].checks[1].reason.as_deref(),
            Some("Shift_JISで化けた")
        );

        // Now mark OK -> scenario becomes passed and old reason is removed
        let ok = client.mark_check("demo-s", "s1-c2", true, None, true, &[]).unwrap();
        assert!(ok.success);
        let snap_ok = client.snapshot().unwrap();
        assert_eq!(snap_ok.scenarios[0].status, "passed");
        assert_eq!(snap_ok.scenarios[0].steps[0].checks[1].state, CheckState::Passed);
        assert_eq!(snap_ok.scenarios[0].steps[0].checks[1].reason, None);
    }
}
