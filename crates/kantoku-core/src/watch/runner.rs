//! The swap point for "run the watch once": [`WatchRunner`].
//!
//! The framework around it ([`super::Watcher`]: scheduling, locking,
//! skip-if-unchanged, state and status) does not care how a watch is done.
//! The runner is [`super::verify::CoreWatchRunner`], built on Daihon's
//! shared `daihon-core` crate (script re-run → judge model → strong model);
//! tests swap in mocks. (The old bridge to the v1 `daihon watch` command is
//! gone: Kantoku never runs the `daihon` executable.)

use std::path::Path;

use serde::{Deserialize, Serialize};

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
    /// do not verify check by check).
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
    /// The strong model said the re-run script (not the product) was wrong
    /// and Kantoku tried to rebuild it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<ScriptRepair>,
    /// The strong model was asked to rewrite its script within this watch
    /// until the limit and the script still did not pass the checks before
    /// placing (lint, run-twice or the time limit): not placed, not passed, raised as stuck.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrites_exhausted: Option<RewritesExhausted>,
    /// A draft of the re-run script that was not placed (an absolute path in
    /// it, or the rewrites given up), kept as it was under `.kantoku/verify/`
    /// (relative to the repository root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_draft: Option<String>,
    /// The lines of that draft that carried an absolute path (`<n> 行目: <line>`),
    /// with the absolute paths replaced as in the state (`~`, `$TMPDIR`, `.`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hit_lines: Vec<String>,
}

/// Which pre-placement check a script kept failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewriteReason {
    /// The model-free check (`bash -n`, `$name` followed by non-ASCII).
    Lint,
    /// Two runs in a row gave different results.
    Rerun,
    /// A run before placing took longer than the time limit before placing.
    Slow,
    /// A run before placing left processes behind after the script itself
    /// ended.
    Leftover,
    /// The draft carried an absolute path (home directory, temporary folder or
    /// repository root).
    AbsPath,
}

impl RewriteReason {
    /// What the script failed, as a phrase (`…検査に通らなかった`).
    pub fn failed_ja(self) -> &'static str {
        match self {
            RewriteReason::Lint => "検査に通らなかった",
            RewriteReason::Rerun => "続けて 2 回走らせた結果が同じにならなかった",
            RewriteReason::Slow => "置く前に走らせたときにかかった時間が上限を超えた",
            RewriteReason::Leftover => "置く前に走らせたときにスクリプト本体が終わったあとも裏にプロセスが残った",
            RewriteReason::AbsPath => "絶対パス（ホームディレクトリ・一時フォルダ・リポジトリのルート）が入っていた",
        }
    }
}

/// [`CheckOutcome::rewrites_exhausted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewritesExhausted {
    /// What the last draft failed.
    pub reason: RewriteReason,
    /// How many times the model was asked to rewrite.
    pub rewrites: u32,
    /// What each draft failed on, in order (the last one included).
    pub drafts: Vec<String>,
    /// What the last draft failed on (the offending lines, or the two runs).
    pub last: String,
    /// Where the last draft was kept as it was (relative to the repository root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_draft: Option<String>,
}

impl RewritesExhausted {
    /// Where the last draft was kept, for the one-line reason (empty when it
    /// could not be kept). A space follows the path so it stands alone.
    pub fn kept_note(&self) -> String {
        kept_draft_note(self.kept_draft.as_deref(), &[])
    }
}

/// `（置かなかった下書きを残した場所: <path> 。当たった行: …）` for a check's one-line reason.
pub fn kept_draft_note(kept: Option<&str>, hits: &[String]) -> String {
    let mut parts = Vec::new();
    if let Some(p) = kept {
        parts.push(format!("置かなかった下書きを残した場所: {p} "));
    }
    if !hits.is_empty() {
        parts.push(format!("絶対パスが当たった行（伏せ字）: {}", hits.join(" / ")));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("（{}）", parts.join("。"))
    }
}

/// What became of rebuilding a wrong re-run script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairOutcome {
    /// The rewrite passed when Kantoku ran it: it replaced the old script
    /// (moved under `.kantoku/`) and the check was recorded passed.
    Replaced,
    /// The rewrite did not pass: the old script stays, the check is failed.
    RewriteFailed,
    /// Rebuilt too often for the same definition: not rebuilt, the check is
    /// failed and a stuck notice is raised.
    Limited,
}

/// [`CheckOutcome::repair`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRepair {
    pub outcome: RepairOutcome,
    /// One line: why the old script was wrong (the strong model's answer).
    pub why: String,
    /// Where the old script was moved (relative to the repository root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// Rebuilds of this definition counted in the recent watches (a
    /// replacement counts itself; a refused or failed rebuild does not).
    pub recent_repairs: u32,
}

/// A scenario the run did not verify, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioNote {
    pub scenario: String,
    pub reason: String,
    /// Dependencies that are not met (only when the scenario was skipped for
    /// its dependencies), each with what has not passed yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmet: Vec<UnmetDependency>,
}

/// A dependency that is not met, and what has not passed in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmetDependency {
    /// The dependency as written in `after:` (`<scenario>` or `spike:<id>`).
    pub dependency: String,
    /// What has not passed: `<scenario>/<check>` for the auto checks of a
    /// scenario, `spike:<id>` for a spike (the scenario id when it has no
    /// check to name).
    pub not_passed: Vec<String>,
}

impl ScenarioNote {
    /// `通っていないもの: a/s1-c3, spike:x` (empty when no dependency is unmet).
    pub fn not_passed_ja(&self) -> String {
        let all: Vec<&str> = self.unmet.iter().flat_map(|u| u.not_passed.iter().map(|s| s.as_str())).collect();
        if all.is_empty() {
            String::new()
        } else {
            format!("通っていないもの: {}", all.join(", "))
        }
    }
}

impl VerifySummary {
    /// The run (named with `--scenario`) verified nothing because the
    /// scenario's dependencies are not met.
    pub fn skipped_for_dependencies(&self) -> bool {
        self.checks.is_empty() && !self.not_verified.is_empty() && self.not_verified.iter().all(|n| !n.unmet.is_empty())
    }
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
    /// Scenarios whose stuck notice was held back because a stuck finding the
    /// watch placed earlier is still waiting in `triage.md` (one per scenario).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stuck_held: Vec<StuckHeld>,
    /// Re-run scripts of the watched scenarios that carry the mark of a script
    /// calling a real model (r21; only counted, never judged).
    #[serde(default)]
    pub real_model_scripts: usize,
    /// The checks ran in a copy of the working folder made at the start
    /// ([`super::snapshot`]), not in the working folder itself.
    #[serde(default)]
    pub snapshot: bool,
}

impl VerifySummary {
    /// The line about [`VerifySummary::real_model_scripts`] shown at the end
    /// of the watch output: only when at least one script carries the mark
    /// (none at all is an internal detail, so no line).
    pub fn real_model_line(&self) -> Option<String> {
        (self.real_model_scripts > 0).then(|| {
            format!(
                "本物のモデルを呼ぶ印（`{}`）の付いた再実行用スクリプト: {} 個（見張ったシナリオの分。続けて 2 回ではなく 1 回だけ走らせる）",
                super::limits::REAL_MODEL_MARK,
                self.real_model_scripts
            )
        })
    }
}

/// A stuck notice the watch held back (no new finding, no new notice) because
/// the scenario still has an untriaged stuck finding from the watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StuckHeld {
    pub scenario: String,
    /// The untriaged stuck findings (oldest first).
    pub findings: Vec<String>,
}

impl StuckHeld {
    /// The one line telling that the notice was held back (same in
    /// `kantoku watch` and in the fix loop's recheck).
    pub fn line(&self) -> String {
        format!(
            "{}: 仕分けていない「止まっている」の発見（{}）があるので、新しい知らせは出していない（triage.md で仕分けるまで増やさない）",
            self.scenario,
            self.findings.join("・")
        )
    }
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
    /// Verify scenarios whose dependencies are not met too (the fix loop:
    /// its own scenario and the whole-script recheck before merge).
    pub ignore_dependencies: bool,
}

/// Runs the watch once. Implementations must be safe to call from the
/// daemon's scheduler threads.
pub trait WatchRunner: Send + Sync {
    /// Short identifier recorded in reports (e.g. `daihon-core`).
    fn name(&self) -> &str;
    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput;
}
