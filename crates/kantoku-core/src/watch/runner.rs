//! The swap point for "run the watch once": [`WatchRunner`].
//!
//! The framework around it ([`super::Watcher`]: scheduling, locking,
//! skip-if-unchanged, state and status) does not care how a watch is done.
//! The default runner is [`super::verify::CoreWatchRunner`], built on
//! Daihon's shared `daihon-core` crate (script re-run → judge model → strong
//! model). [`DaihonCliWatchRunner`], the bridge to the v1 `daihon watch` CLI,
//! stays selectable (`--runner daihon-cli`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::daihon::{DaihonClient, SnapshotMode, WatchOptions};
use crate::process::{self, ProcessProgress};

/// The result class of one watch run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchVerdict {
    /// The watch ran and everything it checked passed.
    Passed,
    /// The watch ran and found failures (or the watcher exited non-zero).
    Failed,
    /// No watch implementation is available on this machine; nothing ran.
    NotConnected,
    /// The watch could not run to completion (spawn error, timeout, …).
    Error,
}

impl WatchVerdict {
    /// True when the watch actually examined the code (so its fingerprint
    /// may be recorded and an unchanged tree skipped next time).
    pub fn completed(self) -> bool {
        matches!(self, WatchVerdict::Passed | WatchVerdict::Failed)
    }

    pub fn label_ja(self) -> &'static str {
        match self {
            WatchVerdict::Passed => "合格",
            WatchVerdict::Failed => "不合格",
            WatchVerdict::NotConnected => "未接続",
            WatchVerdict::Error => "エラー",
        }
    }
}

/// What a runner reports back; timing and fingerprint are added by the
/// framework.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerOutput {
    pub verdict: WatchVerdict,
    /// One line for humans (shown by `kantoku status`).
    pub summary: String,
    /// Longer detail (e.g. the tail of the watcher's output).
    #[serde(default)]
    pub details: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Per-check results of the daihon-core runner (`None` for runners that
    /// do not verify check by check, such as the v1 CLI bridge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<VerifySummary>,
}

/// What happened to one check in a watch run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    /// Verified and passed (recorded).
    Passed,
    /// Verified and failed (recorded with a one-line reason).
    Failed,
    /// Cannot be run in this environment (script exit 77, or the strong model
    /// could not do it). The state is unchanged.
    Skipped,
    /// Needs a model (judge or strong) that was not available or not allowed
    /// (`--no-model`). The state is unchanged.
    NeedsModel,
    /// The re-run script was written for an older definition of the check;
    /// it was not used and must be regenerated. The state is unchanged.
    StaleScript,
    /// Not re-verified: the judge saw no reason to (no script, already
    /// passed, nothing related changed). The state is unchanged.
    Kept,
    /// Kantoku could not verify it (script could not start, model error…).
    Error,
}

impl CheckResult {
    pub fn label_ja(self) -> &'static str {
        match self {
            CheckResult::Passed => "通った",
            CheckResult::Failed => "落ちた",
            CheckResult::Skipped => "この環境では実行できない",
            CheckResult::NeedsModel => "モデル待ち",
            CheckResult::StaleScript => "スクリプトの作り直しが要る",
            CheckResult::Kept => "据え置き",
            CheckResult::Error => "エラー",
        }
    }
}

/// One check's outcome in [`VerifySummary::checks`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub scenario: String,
    pub check: String,
    pub result: CheckResult,
    /// Which tier decided: `script` (1), `judge` (2), `model` (3) or `none`.
    pub via: String,
    /// `by` of the record written to `state/` (`None` = nothing recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// One line: the reason of a failure, why a check was skipped, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Re-run script (relative to the repository root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// The strong model's diagnosis of a failure (not recorded as a result).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<String>,
}

/// A scenario the run did not verify, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioNote {
    pub scenario: String,
    pub reason: String,
}

/// Check-by-check result of a daihon-core watch run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifySummary {
    /// `v1` or `v2`.
    pub script_version: String,
    /// `--no-model` was in effect.
    pub no_model: bool,
    /// Calls of a model: the strong model plus judges that are models
    /// (the built-in heuristic judge is not a model and is not counted).
    pub model_calls: u32,
    pub strong_calls: u32,
    pub judge_calls: u32,
    pub checks: Vec<CheckOutcome>,
    /// Scenarios that were not verified (blocked, undetailed, declined…).
    #[serde(default)]
    pub not_verified: Vec<ScenarioNote>,
    /// Format errors found while reading the script (the run continues).
    #[serde(default)]
    pub format_errors: usize,
    /// Yakusha rehearsals run after the checks (only when turned on).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rehearsals: Vec<RehearsalNote>,
    /// Stuck notices raised for checks that keep failing (one line each).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stuck_notices: Vec<String>,
}

/// A rehearsal the watch ran as its post-processing step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RehearsalNote {
    pub scenario: String,
    /// `reached` / `not_reached` / `aborted`, `refused` or `error`.
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehearsal: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    /// One line for humans.
    pub summary: String,
}

impl VerifySummary {
    pub fn count(&self, r: CheckResult) -> usize {
        self.checks.iter().filter(|c| c.result == r).count()
    }

    /// `通った 2・落ちた 0・…（モデル呼び出し 0 回）`
    pub fn headline(&self) -> String {
        let parts: Vec<String> = [
            CheckResult::Passed,
            CheckResult::Failed,
            CheckResult::Skipped,
            CheckResult::NeedsModel,
            CheckResult::StaleScript,
            CheckResult::Kept,
            CheckResult::Error,
        ]
        .into_iter()
        .filter_map(|r| {
            let n = self.count(r);
            (n > 0 || matches!(r, CheckResult::Passed | CheckResult::Failed)).then(|| format!("{} {n}", r.label_ja()))
        })
        .collect();
        format!("{}（モデル呼び出し {} 回）", parts.join("・"), self.model_calls)
    }
}

impl RunnerOutput {
    pub fn new(verdict: WatchVerdict, summary: impl Into<String>) -> Self {
        Self {
            verdict,
            summary: summary.into(),
            details: None,
            exit_code: None,
            verify: None,
        }
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        let d = details.into();
        self.details = (!d.trim().is_empty()).then_some(d);
        self
    }
}

/// One request to run the watch.
pub struct WatchRequest<'a> {
    /// Repository root being watched.
    pub root: &'a Path,
    /// Limit the watch to one scenario (`None` = everything due).
    pub scenario: Option<&'a str>,
    /// `<root>/.kantoku` (runners may keep their own files under it).
    pub state_dir: &'a Path,
    /// Live progress lines (CLI prints them, the daemon logs them).
    pub progress: &'a (dyn Fn(&str) + Sync),
}

/// Runs the watch once. Implementations must be safe to call from the
/// daemon's scheduler threads.
pub trait WatchRunner: Send + Sync {
    /// Short identifier recorded in reports (e.g. `daihon-cli`).
    fn name(&self) -> &str;
    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput;
}

/// Bridge to the v1 `daihon watch` CLI (what the desktop app runs today).
/// Notifications are suppressed (`--dry-run-notify`).
#[derive(Debug, Clone)]
pub struct DaihonCliWatchRunner {
    binary: String,
    watch_timeout: Duration,
    path_env: Option<String>,
}

pub const DAIHON_CLI_RUNNER: &str = "daihon-cli";

impl DaihonCliWatchRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            watch_timeout: Duration::from_secs(900),
            path_env: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.watch_timeout = timeout;
        self
    }

    /// Search `path_env` instead of the enriched runtime PATH (tests).
    pub fn with_path_env(mut self, path_env: impl Into<String>) -> Self {
        self.path_env = Some(path_env.into());
        self
    }

    /// The `daihon` executable, if it can be found.
    pub fn resolve(&self) -> Option<PathBuf> {
        let path_env = self.path_env.as_deref().unwrap_or_else(|| process::runtime_path());
        let p = process::resolve_program(&self.binary, path_env);
        p.is_file().then_some(p)
    }
}

/// The message used when no watch implementation is available.
pub fn not_connected_message(detail: &str) -> String {
    format!(
        "見張りの本体は未接続です（{detail}）。次の段で Daihon の共通クレート daihon-core を使った見張りに差し替えます。"
    )
}

impl WatchRunner for DaihonCliWatchRunner {
    fn name(&self) -> &str {
        DAIHON_CLI_RUNNER
    }

    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
        let Some(binary) = self.resolve() else {
            return RunnerOutput::new(
                WatchVerdict::NotConnected,
                not_connected_message(&format!("`{}` コマンドが見つかりません", self.binary)),
            );
        };
        let client = DaihonClient::new(req.root)
            .with_binary(&binary)
            .with_timeouts(Duration::from_secs(20), self.watch_timeout);
        (req.progress)(&format!("daihon watch を実行します（{}）", binary.display()));
        let outcome = client.watch_with_progress(
            &WatchOptions {
                scenario: req.scenario.map(str::to_string),
                dry_run_notify: true,
                env: Vec::new(),
            },
            &mut |p| match p {
                ProcessProgress::Heartbeat { elapsed } => {
                    (req.progress)(&format!("daihon watch 実行中…（{}秒経過）", elapsed.as_secs()))
                }
                ProcessProgress::Stdout { line, .. } | ProcessProgress::Stderr { line, .. } => {
                    if !line.trim().is_empty() {
                        (req.progress)(line.trim());
                    }
                }
            },
        );
        match outcome {
            Ok(o) => {
                let headline = client
                    .clone()
                    .with_mode(SnapshotMode::FilesOnly)
                    .snapshot()
                    .map(|snap| crate::orchestrator::brief_from_snapshot(&snap).headline())
                    .unwrap_or_else(|_| format!("daihon watch exit {:?}", o.exit_code));
                let verdict = if o.success {
                    WatchVerdict::Passed
                } else {
                    WatchVerdict::Failed
                };
                let tail = process::tail_lines(&format!("{}\n{}", o.stdout, o.stderr), 20);
                let mut out = RunnerOutput::new(verdict, headline).with_details(tail);
                out.exit_code = o.exit_code;
                out
            }
            Err(e) => RunnerOutput::new(WatchVerdict::Error, format!("daihon watch を実行できませんでした: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_daihon_is_reported_as_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let runner = DaihonCliWatchRunner::new("daihon").with_path_env(dir.path().to_string_lossy());
        let out = runner.run_once(&WatchRequest {
            root: dir.path(),
            scenario: None,
            state_dir: &dir.path().join(".kantoku"),
            progress: &|_| {},
        });
        assert_eq!(out.verdict, WatchVerdict::NotConnected);
        assert!(out.summary.contains("見張りの本体は未接続"), "{}", out.summary);
        assert!(!out.verdict.completed());
    }
}
