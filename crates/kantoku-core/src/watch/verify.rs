//! The real watch ([`CoreWatchRunner`]): read the Daihon script with
//! `daihon-core`, verify the `[auto]` checks of the scenarios that can be
//! worked on, and record each result with its evidence in the script's state
//! (`state/` for v2; the check markers in the scenario file for v1).
//!
//! Three tiers, cheapest first (design memo 5.4):
//!
//! 1. **Script, no model.** `state/scripts/<scenario>/<check>.sh` written for
//!    the current definition (`script_is_current`) is re-run: exit 0 =
//!    passed, 77 = cannot run here (state unchanged), anything else = failed
//!    (with the exit code and a one-line reason). Recorded `by: script`. A
//!    script for an older definition is not used (`stale_script`).
//! 2. **Judge** (`kantoku-judge`, `<root>/.kantoku/judge.toml`): does the log
//!    match the expectation after a script passed; does an already passed
//!    check without a script need re-verification given the changed files.
//!    `decide` turns answers into actions: revert widely, promote carefully.
//!    Every judgement is in the judge log.
//! 3. **Strong model** ([`super::strong::StrongModel`]): first verification
//!    (no script), regeneration of a stale script, a judge that is not sure,
//!    and diagnosis of a failure. Kantoku runs the script it leaves and
//!    records the script's result `by: model` (the model as the actor, the
//!    script and its exit code as the evidence); checks that cannot be
//!    scripted are recorded `by: model` with the model's summary.
//!
//! A failing re-run script (current definition, a new failure) is diagnosed
//! by the strong model, which follows the steps again and says who is at
//! fault ([`FailureCause`]): the product (recorded `failed` with the
//! diagnosis), the script (its rewrite is run by Kantoku; only if it passes
//! does it replace the old script, which is moved under `.kantoku/`, and the
//! check is recorded `passed`, `by: script`, with the rebuild marked in the
//! evidence), or unknown (`failed`). Rebuilds are kept rare
//! ([`super::repair`]).
//!
//! With `--no-model` neither judge models nor the strong model are called:
//! scripts are re-run and the built-in heuristic judge decides; checks that
//! need a model are reported as `needs_model` and left unchanged.
//!
//! `[manual]` checks are never passed by the watch (people only). The watch
//! writes only to the script's `state/` and to `.kantoku/`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use daihon_core::{By, Check, CheckRecord, CheckStatus, Evidence, Project, RecordState, Status, Version};
use kantoku_judge::{
    decide, judge_or_unknown, Action, CheckRef, Context, Expectation, Judge, JudgeConfig, JudgeKind, Question,
    QuestionKind, ScriptResult, Thresholds,
};
use serde::{Deserialize, Serialize};

use super::limits::{self, ScriptLimits};
use super::lint;
use super::repair::{self, RepairLog, RepairMemory, DEFAULT_REPAIR_LIMIT, DEFAULT_REPAIR_WINDOW};
use super::runner::{
    CheckOutcome, CheckResult, RehearsalNote, RepairOutcome, RewriteReason, RewritesExhausted, RunnerOutput, ScenarioNote,
    ScriptRepair, UnmetDependency, VerifySummary, WatchRequest,
};
use super::strong::{FailureCause, StrongModel, StrongPurpose, StrongReply, StrongRequest, StrongVerdict};
use super::{WatchRunner, WatchVerdict};
use crate::process::{self, CommandSpec};
use crate::redact::RedactedWrites;
use crate::workers::WorkerRunner;

/// `actor` of the pending record made when a placed re-run script drops the
/// agent mark or the inside-run mark and its earlier pass is not trusted.
pub const MARK_RESET_ACTOR: &str = "kantoku-rule:script-drops-mark";

/// Name recorded in reports for this runner.
pub const CORE_RUNNER: &str = "daihon-core";
/// Exit code of a script meaning "cannot run in this environment".
pub const EXIT_UNRUNNABLE: i32 = 77;
/// Exit code given to a script Kantoku stopped at the per-script time limit
/// (as `timeout(1)` does; a failure).
pub const EXIT_TIMED_OUT: i32 = 124;
/// Longest log excerpt kept in the evidence (spec: about 2000 characters).
const LOG_LIMIT: usize = 2000;
/// Evidence key (unknown keys are kept by daihon-core) marking a check whose
/// re-run script Kantoku rebuilt: `{ "why": …, "previous": … }`.
pub const EVIDENCE_REPAIR_KEY: &str = "x-kantoku-script-repair";
/// Evidence key of a check failed because the run right after its first pass
/// failed (the script's fault, r16/r17): `{"first": {...}, "second": {...}}`.
pub const EVIDENCE_FIRST_PASS_KEY: &str = "x-kantoku-first-pass-rerun";
/// How many times, within one watch, the strong model is asked to rewrite a
/// script that failed a check before placing — the model-free check
/// ([`lint`]) or the run-twice check (two runs in a row gave different
/// results) — before Kantoku gives up on it.
pub const LINT_REWRITE_LIMIT: usize = 2;

/// The daihon-core watch runner.
pub struct CoreWatchRunner {
    no_model: bool,
    strong: Option<Arc<dyn StrongModel>>,
    judge: Option<(Arc<dyn Judge>, bool, Thresholds)>,
    /// Overrides the per-script time limit of [`ScriptLimits`] (tests).
    script_timeout: Option<Duration>,
    escalate_unrunnable: bool,
    /// Yakusha (an agent CLI) and its timeout, for the rehearsal after the checks.
    rehearser: Option<(Arc<dyn WorkerRunner>, Duration)>,
    /// `Some(on)` overrides `.kantoku/rehearse.json` (`kantoku watch --rehearse`).
    auto_rehearse: Option<bool>,
    /// Raise stuck notices for checks that keep failing (`.kantoku/notices.json`).
    stuck_notices: bool,
    /// Rebuild a wrong re-run script (see [`super::repair`]); `(limit, window)`.
    script_repair: Option<(u32, u32)>,
}

impl Default for CoreWatchRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreWatchRunner {
    pub fn new() -> Self {
        Self {
            no_model: false,
            strong: None,
            judge: None,
            script_timeout: None,
            escalate_unrunnable: false,
            rehearser: None,
            auto_rehearse: None,
            stuck_notices: true,
            script_repair: Some((DEFAULT_REPAIR_LIMIT, DEFAULT_REPAIR_WINDOW)),
        }
    }

    /// A rebuild of a wrong re-run script that would be the `limit`-th within
    /// the last `window` watches of that check is refused (default 2 within 3).
    /// `limit` 0 turns rebuilding off (failures are only diagnosed).
    pub fn with_repair_limit(mut self, limit: u32, window: u32) -> Self {
        self.script_repair = (limit > 0).then_some((limit, window.max(1)));
        self
    }

    /// The agent CLI that plays Yakusha in the rehearsal after the checks.
    /// Rehearsals run only when turned on ([`Self::auto_rehearse`] or
    /// `.kantoku/rehearse.json`) and never with `--no-model`.
    pub fn with_rehearser(mut self, runner: Arc<dyn WorkerRunner>, timeout: Duration) -> Self {
        self.rehearser = Some((runner, timeout));
        self
    }

    /// `Some(true)`: rehearse after the checks (`kantoku watch --rehearse`);
    /// `None`: as `.kantoku/rehearse.json` says (default off).
    pub fn auto_rehearse(mut self, on: Option<bool>) -> Self {
        self.auto_rehearse = on;
        self
    }

    /// Turn the stuck notices of the watch off (default on; they still obey
    /// `.kantoku/notices.json`).
    pub fn stuck_notices(mut self, on: bool) -> Self {
        self.stuck_notices = on;
        self
    }

    /// `--no-model`: call neither judge models nor the strong model.
    pub fn no_model(mut self, on: bool) -> Self {
        self.no_model = on;
        self
    }

    /// Tier 3. Without one, checks that need it are `needs_model`.
    pub fn with_strong(mut self, strong: Arc<dyn StrongModel>) -> Self {
        self.strong = Some(strong);
        self
    }

    /// Use this judge instead of the one configured in `.kantoku/judge.toml`.
    /// `is_model` says whether its calls count as model calls.
    pub fn with_judge(mut self, judge: Arc<dyn Judge>, is_model: bool, thresholds: Thresholds) -> Self {
        self.judge = Some((judge, is_model, thresholds));
        self
    }

    /// Use this per-script time limit instead of the repository's
    /// ([`ScriptLimits`]: `KANTOKU_SCRIPT_TIMEOUT_SECS`, `.kantoku/scripts.json`).
    pub fn with_script_timeout(mut self, timeout: Duration) -> Self {
        self.script_timeout = Some(timeout);
        self
    }

    /// Hand checks whose script exits 77 to the strong model (default off:
    /// the strong model usually cannot run them here either, and it costs).
    pub fn escalate_unrunnable(mut self, on: bool) -> Self {
        self.escalate_unrunnable = on;
        self
    }

    fn strong_allowed(&self) -> Option<&Arc<dyn StrongModel>> {
        if self.no_model {
            None
        } else {
            self.strong.as_ref()
        }
    }

    /// The judge for this run: the injected one, or `.kantoku/judge.toml`
    /// (a command judge is a model; with `--no-model` it is replaced by the
    /// heuristic judge).
    fn judge_for(&self, root: &Path, notes: &mut Vec<String>) -> (Arc<dyn Judge>, bool, Thresholds) {
        if let Some((j, is_model, t)) = &self.judge {
            if self.no_model && *is_model {
                return (heuristic_judge(&JudgeConfig::default()), false, *t);
            }
            return (j.clone(), *is_model, *t);
        }
        let mut cfg = match JudgeConfig::load_for_root(root) {
            Ok(c) => c,
            Err(e) => {
                notes.push(format!("判定モデルの設定を読めないため、決め打ちの判定を使います: {e}"));
                let mut c = JudgeConfig::default();
                c.resolve_paths(root);
                c
            }
        };
        let is_model = |c: &JudgeConfig| {
            c.kind == JudgeKind::Command || c.shadow.as_ref().is_some_and(|s| s.kind == JudgeKind::Command)
        };
        if self.no_model && is_model(&cfg) {
            cfg.kind = JudgeKind::Heuristic;
            cfg.command = None;
            cfg.shadow = None;
        }
        match kantoku_judge::build_judge(&cfg) {
            Ok(j) => {
                let model = is_model(&cfg);
                (Arc::from(j), model, cfg.thresholds)
            }
            Err(e) => {
                notes.push(format!("判定モデルを組み立てられないため、決め打ちの判定を使います: {e}"));
                (heuristic_judge(&cfg), false, cfg.thresholds)
            }
        }
    }
}

fn heuristic_judge(cfg: &JudgeConfig) -> Arc<dyn Judge> {
    Arc::new(kantoku_judge::HeuristicJudge::new(cfg.heuristic.clone()))
}

impl WatchRunner for CoreWatchRunner {
    fn name(&self) -> &str {
        CORE_RUNNER
    }

    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
        match self.run(req) {
            Ok(out) => out,
            Err(e) => RunnerOutput::new(WatchVerdict::Error, e),
        }
    }
}

// ---------------------------------------------------------------------------
// One run
// ---------------------------------------------------------------------------

struct Run<'a> {
    runner: &'a CoreWatchRunner,
    /// The working folder: results are recorded here.
    root: &'a Path,
    /// Where the checks run: the copy of the working folder made at the start
    /// ([`super::snapshot`]), or `root` itself when there is no copy.
    work: &'a Path,
    state_dir: &'a Path,
    progress: &'a (dyn Fn(&str) + Sync),
    judge: Arc<dyn Judge>,
    judge_is_model: bool,
    thresholds: Thresholds,
    changed_files: Vec<String>,
    summary: VerifySummary,
    repairs: RepairMemory,
    /// Time limits of the scripts (per script, and of each run before placing).
    limits: ScriptLimits,
    /// 原本の場所の指紋（見張りの始めに取る）。「通った」の記録の根拠に残す（[`super::originals`]）。
    originals: Option<serde_json::Value>,
}

/// Small per-repository memory of the runner (`.kantoku/watch/verify.json`).
#[derive(Debug, Default, Serialize, Deserialize)]
struct VerifyMemory {
    /// `HEAD` at the end of the last completed run (for "changed files").
    #[serde(default)]
    last_head: Option<String>,
}

fn memory_path(state_dir: &Path) -> PathBuf {
    state_dir.join("watch").join("verify.json")
}

impl CoreWatchRunner {
    fn run(&self, req: &WatchRequest<'_>) -> Result<RunnerOutput, String> {
        let Some(mut project) = crate::daihon::script::open_project(req.root).map_err(|e| e.to_string())? else {
            return Ok(RunnerOutput::new(
                WatchVerdict::NotConnected,
                "台本が見つかりません（daihon/spec.md も scenarios/*.md もありません）",
            ));
        };
        let mut notes = Vec::new();
        // The definitions were read just now (above); the checks run in a copy
        // of the working folder made now, so the working folder may change
        // while the watch runs. Results are still recorded in the working folder.
        let snapshot = super::snapshot::for_run(req.root, "watch", &mut |line| {
            (req.progress)(&line);
            notes.push(line);
        });
        let work: &Path = snapshot.as_ref().map(|s| s.path()).unwrap_or(req.root);
        let start_head = git(req.root, &["rev-parse", "HEAD"]);
        let (judge, judge_is_model, thresholds) = self.judge_for(req.root, &mut notes);
        let memory: VerifyMemory = std::fs::read_to_string(memory_path(req.state_dir))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let changed_files = changed_files(req.root, memory.last_head.as_deref(), &project.script.state_dir());
        let mut limits = ScriptLimits::load_for_root(req.root);
        if let Some(t) = self.script_timeout {
            limits.per_script = t;
        }
        // 原本の場所の指紋は、チェックが使う写しを作った直後に取る（チェックが確かめたときの中身）。
        let originals = super::originals::stamp(req.root);
        let mut run = Run {
            originals,
            limits,
            runner: self,
            root: req.root,
            work,
            state_dir: req.state_dir,
            progress: req.progress,
            judge,
            judge_is_model,
            thresholds,
            changed_files,
            repairs: RepairMemory::load(req.state_dir),
            summary: VerifySummary {
                script_version: match project.script.version {
                    Version::V1 => "v1".into(),
                    Version::V2 => "v2".into(),
                },
                no_model: self.no_model,
                format_errors: project.report.errors(),
                snapshot: snapshot.is_some(),
                ..Default::default()
            },
        };
        let targets = run.select(&project, req.scenario, req.ignore_dependencies)?;
        for sid in &targets {
            run.verify_scenario(&mut project, sid);
        }
        run.after_checks(&mut project, &targets);
        run.summary.real_model_scripts = targets.iter().map(|sid| real_model_scripts(&project, sid)).sum();
        // 修正ループの順番待ちから、落ちていたチェックがどれも落ちていなくなったシナリオを消す。
        match project.prune_fix_queue() {
            Ok(removed) => {
                for sid in removed {
                    (req.progress)(&format!("修正ループの順番待ちから {sid} を外しました（落ちていたチェックが落ちていない）"));
                }
            }
            Err(e) => notes.push(format!("修正ループの順番待ちを書けませんでした: {e}")),
        }
        if let Err(e) = run.repairs.save(req.state_dir) {
            notes.push(format!("スクリプトの作り直しの記録を書けませんでした: {e}"));
        }
        // `HEAD` at the start: what this run checked (a commit made meanwhile is checked next time).
        let head = start_head;
        if head.is_some() {
            let _ = std::fs::create_dir_all(req.state_dir.join("watch"));
            let _ = std::fs::write(
                memory_path(req.state_dir),
                serde_json::to_string_pretty(&VerifyMemory { last_head: head }).unwrap_or_default() + "\n",
            );
        }

        let s = run.summary;
        let failed = s.count(CheckResult::Failed) + s.count(CheckResult::Error);
        let verdict = if failed > 0 { WatchVerdict::Failed } else { WatchVerdict::Passed };
        let mut headline = s.headline();
        if req.scenario.is_some() && s.skipped_for_dependencies() {
            // 名指ししたシナリオを、依存が満たされていないために 1 つも確かめなかった（合格ではない）。
            headline = format!(
                "{} は確かめていない — {}",
                s.not_verified.iter().map(|n| n.scenario.as_str()).collect::<Vec<_>>().join(", "),
                s.not_verified.iter().map(|n| n.reason.as_str()).collect::<Vec<_>>().join(" / ")
            );
        } else if s.checks.is_empty() {
            headline = format!("確かめる [auto] のチェックがありませんでした（{headline}）");
        }
        if s.format_errors > 0 {
            headline.push_str(&format!("。台本に形式エラーが {} 件あります（daihon validate）", s.format_errors));
        }
        let mut details: Vec<String> = s
            .checks
            .iter()
            .map(|c| {
                format!(
                    "{}/{}: {}{}",
                    c.scenario,
                    c.check,
                    c.result.label_ja(),
                    c.summary.as_deref().map(|x| format!(" — {x}")).unwrap_or_default()
                )
            })
            .collect();
        details.extend(s.not_verified.iter().map(|n| format!("{}: 確かめていない — {}", n.scenario, n.reason)));
        details.extend(s.rehearsals.iter().map(|r| format!("通し稽古 {}: {} — {}", r.scenario, r.outcome, r.summary)));
        details.extend(s.stuck_notices.iter().cloned());
        details.extend(notes);
        details.extend(s.real_model_line());
        let mut out = RunnerOutput::new(verdict, headline).with_details(details.join("\n"));
        out.verify = Some(s);
        Ok(out)
    }
}

impl Run<'_> {
    fn note(&self, line: &str) {
        (self.progress)(line);
    }

    /// The re-run script to run: the copy's (as it was at the start), or the
    /// working folder's when the copy has none (placed by this run).
    fn script_abs(&self, project: &Project, rel: &str) -> PathBuf {
        let in_copy = self.work.join(rel);
        if in_copy.is_file() {
            in_copy
        } else {
            project.abs(rel)
        }
    }

    /// Post-processing after the checks: stuck notices for checks that keep
    /// failing, then (when turned on) one Yakusha rehearsal per scenario whose
    /// auto checks all passed (`rehearsal_due`).
    fn after_checks(&mut self, project: &mut Project, targets: &[String]) {
        if project.reload().is_err() {
            return;
        }
        // デーモンが回す修正ループの中では、詰まりの知らせと発見を出さない（デーモンが回した 1 本の
        // 終わりに、数え方を決めて出す）。
        if self.runner.stuck_notices && project.script.version == Version::V2 && !crate::auto_fix::in_daemon_run() {
            let cfg = crate::notice::NoticeConfig::load_for_root(self.root);
            let now = chrono::Local::now().fixed_offset();
            // 書き直しを打ち切ったチェックは、落ち続けを待たずにチェックごとに知らせる（下）。
            let failed: Vec<CheckOutcome> = self
                .summary
                .checks
                .iter()
                .filter(|c| c.result == CheckResult::Failed && c.rewrites_exhausted.is_none())
                .cloned()
                .collect();
            let exhausted: Vec<CheckOutcome> =
                self.summary.checks.iter().filter(|c| c.rewrites_exhausted.is_some()).cloned().collect();
            for c in &exhausted {
                match crate::agent_runs::stuck_link::raise_for_rewrites(self.root, project, c, &cfg, now) {
                    Some(Ok(crate::notice::stuck::RaiseOutcome::Sent { receipt, finding })) => {
                        let line = format!(
                            "{}/{}: 書き直しを打ち切ったため詰まりの知らせを出した（{}{}）",
                            c.scenario,
                            c.check,
                            receipt.location,
                            finding.map(|f| format!("、sakka consult --finding {f}")).unwrap_or_default()
                        );
                        self.note(&line);
                        self.summary.stuck_notices.push(line);
                    }
                    Some(Ok(_)) | None => {}
                    Some(Err(e)) => {
                        self.summary.stuck_notices.push(format!("{}/{}: 知らせを出せない: {e}", c.scenario, c.check))
                    }
                }
            }
            // 止まっているシナリオ（できること）ごとに 1 件。
            let mut scenarios: Vec<String> = Vec::new();
            for c in &failed {
                if !scenarios.contains(&c.scenario) {
                    scenarios.push(c.scenario.clone());
                }
            }
            for sid in &scenarios {
                match crate::agent_runs::stuck_link::raise_for_watch(self.root, project, sid, &failed, &cfg, now) {
                    Some(Ok(crate::notice::stuck::RaiseOutcome::Sent { receipt, finding })) => {
                        let checks: Vec<&str> =
                            failed.iter().filter(|c| &c.scenario == sid).map(|c| c.check.as_str()).collect();
                        let line = format!(
                            "{sid}（{}）: 落ち続けているため詰まりの知らせを出した（{}{}）",
                            checks.join("・"),
                            receipt.location,
                            finding.map(|f| format!("、sakka consult --finding {f}")).unwrap_or_default()
                        );
                        self.note(&line);
                        self.summary.stuck_notices.push(line);
                    }
                    Some(Ok(crate::notice::stuck::RaiseOutcome::Held { findings })) => {
                        let line = format!(
                            "{sid}: 仕分けていない「止まっている」の発見（{}）があるので、新しい知らせは出していない（triage.md で仕分けるまで増やさない）",
                            findings.join("・")
                        );
                        self.summary.stuck_notices.push(line);
                        self.summary.stuck_held.push(super::runner::StuckHeld { scenario: sid.clone(), findings });
                    }
                    Some(Ok(_)) | None => {}
                    Some(Err(e)) => self.summary.stuck_notices.push(format!("{sid}: 知らせを出せない: {e}")),
                }
            }
            let _ = project.reload();
        }
        let Some((yakusha, timeout)) = self.runner.rehearser.clone() else { return };
        if self.runner.no_model || project.script.version != Version::V2 {
            return;
        }
        let on = self
            .runner
            .auto_rehearse
            .unwrap_or_else(|| crate::agent_runs::rehearse::RehearseConfig::load_for_root(self.root).auto);
        if !on {
            return;
        }
        let report = daihon_core::status_report(&project.script);
        for sid in targets {
            let Some(view) = report.scenario(sid) else { continue };
            if !view.rehearsal_due {
                continue;
            }
            self.note(&format!("{sid}: auto が全部通ったので、Yakusha が通し稽古をします"));
            let opts = crate::agent_runs::rehearse::RehearseOptions {
                scenario: sid.clone(),
                persona: None,
                force: false,
                timeout,
            };
            let note = match crate::agent_runs::rehearse::rehearse_in(self.root, self.work, yakusha.as_ref(), &opts) {
                Ok(crate::agent_runs::rehearse::RehearseResult::Recorded(r)) => {
                    self.summary.model_calls += 1;
                    RehearsalNote {
                        scenario: sid.clone(),
                        outcome: serde_json::to_value(r.outcome).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(),
                        rehearsal: Some(r.rehearsal.clone()),
                        findings: r.findings.iter().map(|f| f.id.clone()).collect(),
                        summary: r.summary.clone(),
                    }
                }
                Ok(crate::agent_runs::rehearse::RehearseResult::Refused { unmet, .. }) => RehearsalNote {
                    scenario: sid.clone(),
                    outcome: "refused".into(),
                    rehearsal: None,
                    findings: Vec::new(),
                    summary: unmet.iter().map(|u| format!("{}（{}）", u.reason, u.next)).collect::<Vec<_>>().join(" / "),
                },
                Err(e) => {
                    self.summary.model_calls += 1;
                    RehearsalNote { scenario: sid.clone(), outcome: "error".into(), rehearsal: None, findings: Vec::new(), summary: e }
                }
            };
            self.note(&format!("{sid}: 通し稽古 {} — {}", note.outcome, note.summary));
            self.summary.rehearsals.push(note);
        }
    }

    /// Scenarios to verify (in list order). A scenario named with
    /// `--scenario` that cannot be worked on is reported, not verified.
    /// `ignore_dependencies`: verify scenarios whose dependencies are not met too.
    fn select(&mut self, project: &Project, only: Option<&str>, ignore_dependencies: bool) -> Result<Vec<String>, String> {
        let report = daihon_core::status_report(&project.script);
        if let Some(id) = only {
            if project.script.scenario(id).is_none() {
                return Err(format!("シナリオ `{id}` は台本にありません"));
            }
        }
        let mut out = Vec::new();
        for view in &report.scenarios {
            if only.is_some_and(|id| id != view.id) {
                continue;
            }
            let mut unmet = Vec::new();
            let reason = if view.status == Status::Declined {
                Some("見送りのシナリオ".to_string())
            } else if view.status == Status::Undetailed {
                Some("詳細（scenarios/<id>.md）がない".to_string())
            } else if !ignore_dependencies && !view.blocked_by.is_empty() {
                unmet = view.blocked_by.iter().map(|d| unmet_dependency(&report, d)).collect();
                Some(format!(
                    "依存が満たされていない: {}",
                    unmet
                        .iter()
                        .map(|u: &UnmetDependency| {
                            if u.not_passed.len() == 1 && u.not_passed[0] == u.dependency {
                                u.dependency.clone()
                            } else {
                                format!("{}（通っていない: {}）", u.dependency, u.not_passed.join(", "))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            } else {
                None
            };
            match reason {
                Some(reason) => self.summary.not_verified.push(ScenarioNote {
                    scenario: view.id.clone(),
                    reason,
                    unmet,
                }),
                None => out.push(view.id.clone()),
            }
        }
        Ok(out)
    }

    fn verify_scenario(&mut self, project: &mut Project, sid: &str) {
        let Some(entry) = project.script.scenario(sid) else { return };
        let checks: Vec<(String, Check)> = entry
            .detail
            .iter()
            .flat_map(|d| d.steps.iter().flat_map(|st| st.checks.iter().map(move |c| (st.title.clone(), c.clone()))))
            .filter(|(_, c)| c.mode.counts_as_auto())
            .collect();
        let context = daihon_core::worker_context(&project.script, sid)
            .map(|c| c.render_markdown())
            .unwrap_or_default();
        for (step_title, check) in checks {
            self.note(&format!("{sid}/{}: 確かめています", check.id));
            let outcome = self.verify_check(project, sid, &step_title, &check, &context);
            self.note(&format!(
                "{sid}/{}: {}{}",
                check.id,
                outcome.result.label_ja(),
                outcome.summary.as_deref().map(|s| format!(" — {s}")).unwrap_or_default()
            ));
            self.summary.checks.push(outcome);
        }
    }

    fn outcome(&self, sid: &str, check: &Check, result: CheckResult, via: &str) -> CheckOutcome {
        CheckOutcome {
            scenario: sid.to_string(),
            check: check.id.clone(),
            result,
            via: via.to_string(),
            recorded_by: None,
            exit_code: None,
            summary: None,
            script: None,
            diagnosis: None,
            repair: None,
            rewrites_exhausted: None,
            kept_draft: None,
            hit_lines: Vec::new(),
        }
    }

    /// Keep a draft that was not placed, as it is (never rewritten), under
    /// `.kantoku/verify/unplaced/<scenario>/<check>-<time>.sh` of the working
    /// folder (not the copy the watch runs in, not the script directory). An
    /// earlier kept draft is never overwritten. Returns the place relative to
    /// the repository root.
    fn keep_draft(&self, sid: &str, cid: &str, text: &str) -> Option<String> {
        use std::io::Write as _;
        let dir = self.state_dir.join("verify").join("unplaced").join(sid);
        std::fs::create_dir_all(&dir).ok()?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let mut n = 1u32;
        let path = loop {
            let name = if n == 1 { format!("{cid}-{stamp}.sh") } else { format!("{cid}-{stamp}-{n}.sh") };
            let p = dir.join(name);
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => {
                    f.write_all(text.as_bytes()).ok()?;
                    break p;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                Err(_) => return None,
            }
        };
        Some(match path.strip_prefix(self.root) {
            Ok(r) => r.to_string_lossy().into_owned(),
            Err(_) => crate::redact::Redactor::for_repo(self.root).text(&path.to_string_lossy()),
        })
    }

    /// A draft not placed because it carries an absolute path: keep it and
    /// pick the lines that carried one (redacted). Returns the kept place, the
    /// lines and the note for the one-line reason.
    fn keep_abspath_draft(&self, project: &Project, sid: &str, check: &Check, body: &str) -> (Option<String>, Vec<String>, String) {
        let text = with_header(body, sid, &check.id, &check.def_hash);
        let kept = self.keep_draft(sid, &check.id, &text);
        let hits = private_path_lines(&project.redactor(), &text);
        let note = super::runner::kept_draft_note(kept.as_deref(), &hits);
        (kept, hits, note)
    }

    fn verify_check(
        &mut self,
        project: &mut Project,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
    ) -> CheckOutcome {
        let rel = project.script_path(sid, &check.id);
        let abs = project.abs(&rel);
        let record = project
            .script
            .state
            .scenarios
            .get(sid)
            .and_then(|s| s.checks.get(&check.id))
            .and_then(|c| c.result.clone());
        let status = daihon_core::derive::check_status(check, record.as_ref());

        // Tier 1: a script for the current definition.
        if abs.is_file() && project.script_is_current(sid, &check.id) {
            return self.rerun(project, sid, step_title, check, context, &rel, record.as_ref());
        }
        let strong = self.runner.strong_allowed().cloned();
        if abs.is_file() {
            // Written for an older definition: never used.
            return match strong {
                Some(m) => self.ask_strong(project, &m, StrongPurpose::Regenerate, sid, step_title, check, context),
                None => {
                    let mut o = self.outcome(sid, check, CheckResult::StaleScript, "none");
                    o.script = Some(rel);
                    o.summary = Some("チェックの定義が変わったため、古い再実行用スクリプトは使わない（作り直しが要る）".into());
                    o
                }
            };
        }
        // No script.
        if self.runner.no_model {
            let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "none");
            o.summary = Some("再実行用スクリプトがない（初回の検証に強いモデルが要る）".into());
            return o;
        }
        if status == CheckStatus::Passed {
            // Tier 2: does a passed check without a script need re-verifying?
            let q = Question::new(QuestionKind::NeedsReverify, check.text.clone())
                .with_id(format!("{sid}/{}", check.id))
                .with_context(Context {
                    check_id: Some(check.id.clone()),
                    check_title: Some(check.text.clone()),
                    changed_files: self.changed_files.clone(),
                    checks: vec![CheckRef {
                        id: check.id.clone(),
                        title: check.text.clone(),
                        related_paths: related_paths(&check.text),
                    }],
                    ..Default::default()
                });
            let v = self.ask_judge(&q);
            let d = decide(QuestionKind::NeedsReverify, &v.answer, ScriptResult::Absent, &self.thresholds);
            match d.action {
                Action::Keep | Action::PromoteToPassed => {
                    let mut o = self.outcome(sid, check, CheckResult::Kept, "judge");
                    o.summary = Some(format!("確かめ直さない（判定: {}）", d.reason));
                    return o;
                }
                Action::RevertToPending | Action::Escalate => {
                    if strong.is_none() {
                        if d.action == Action::RevertToPending {
                            let rec = CheckRecord::new(RecordState::Pending, By::Judge)
                                .actor(v.judge.clone())
                                .summary(format!("確かめ直しが要る（判定: {}）", d.reason));
                            let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "judge");
                            o.summary = Some(format!("検証待ちに戻した。確かめ直すには強いモデルが要る（{}）", d.reason));
                            if self.record(project, sid, check, rec, &mut o) {
                                o.recorded_by = Some("judge".into());
                            }
                            return o;
                        }
                        let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "judge");
                        o.summary = Some(format!("判定が決められず、強いモデルが要る（{}）", d.reason));
                        return o;
                    }
                }
            }
        }
        match strong {
            Some(m) => self.ask_strong(project, &m, StrongPurpose::FirstVerify, sid, step_title, check, context),
            None => {
                let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "none");
                o.summary = Some("再実行用スクリプトがなく、強いモデルが設定されていない".into());
                o
            }
        }
    }

    fn ask_judge(&mut self, q: &Question) -> kantoku_judge::Verdict {
        self.summary.judge_calls += 1;
        if self.judge_is_model {
            self.summary.model_calls += 1;
        }
        judge_or_unknown(self.judge.as_ref(), q)
    }

    fn record(&self, project: &mut Project, sid: &str, check: &Check, mut rec: CheckRecord, o: &mut CheckOutcome) -> bool {
        // 「通った」には、そのときの原本の場所の指紋を残す。原本の場所が変わったら、
        // `daihon status` とページが見張りを待たずに検証待ちと出せるように。
        if rec.state == RecordState::Passed {
            if let Some(v) = &self.originals {
                rec.evidence.extra.insert(super::originals::EVIDENCE_KEY.to_string(), v.clone());
            }
        }
        match project.record_check_redacted(sid, &check.id, rec) {
            Ok(()) => {
                // 同じ記録を写しの中にも入れる。あとから写しの中で走るチェックが、
                // この見張りのそこまでの記録を読めるように（Issue #48）。
                if self.work != self.root {
                    if let Err(e) = super::snapshot::mirror_check_record(project, self.work, sid, &check.id) {
                        self.note(&format!("{sid}/{}: 写しの中の記録を書けませんでした: {e}", check.id));
                    }
                }
                true
            }
            Err(e) => {
                o.result = CheckResult::Error;
                o.summary = Some(format!("状態に記録できませんでした: {e}"));
                false
            }
        }
    }

    /// Tier 1 (+ tier 2 on a pass, tier 3 diagnosis on a failure).
    #[allow(clippy::too_many_arguments)]
    fn rerun(
        &mut self,
        project: &mut Project,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        rel: &str,
        previous: Option<&daihon_core::Record>,
    ) -> CheckOutcome {
        if let Some((_, window)) = self.runner.script_repair {
            self.repairs.observe(&repair::key(sid, &check.id), &check.def_hash, window);
        }
        let script = self.script_abs(project, rel);
        // r5: a placed script that drops the agent mark is never run.
        let text = std::fs::read_to_string(&script).unwrap_or_default();
        let marks = lint::agent_mark_issues(&text);
        if !marks.is_empty() {
            return self.placed_drops_mark(project, sid, step_title, check, context, rel, text, &marks, previous);
        }
        let mut run = run_script(&script, self.work, self.limits.per_script);
        let mut o = self.outcome(sid, check, CheckResult::Error, "script");
        o.script = Some(rel.to_string());
        o.exit_code = run.exit_code;
        if let Some(e) = run.error.clone() {
            o.summary = Some(e);
            return o;
        }
        // A script stopped at the time limit fails with "時間切れ" as its reason.
        match run.exit_code {
            Some(0) if !run.timed_out => {
                // First pass of a check that had not passed (no record, failed,
                // pending): run it once more right away, without a model; only a
                // second pass counts (r15). A script that calls a real model runs
                // once (r18).
                let first_pass = daihon_core::derive::check_status(check, previous) != CheckStatus::Passed
                    && !std::fs::read_to_string(&script).is_ok_and(|t| limits::calls_real_model(&t));
                let mut first_pass_note: Option<&str> = None;
                if first_pass {
                    let second = run_script(&script, self.work, self.limits.per_script);
                    if second.error.is_some() || second.timed_out || second.exit_code != Some(0) {
                        return self.first_pass_rerun_failed(project, sid, step_title, check, context, rel, &run, &second);
                    }
                    self.note(&format!(
                        "{sid}/{}: 初めて通ったので、続けてもう 1 回走らせました（2 回目も通った）",
                        check.id
                    ));
                    first_pass_note = Some("初めて通ったので、続けてもう 1 回走らせ、2 回目も通った");
                    run = second;
                    o.exit_code = run.exit_code;
                }
                o.summary = first_pass_note.map(str::to_string);
                let q = Question::new(QuestionKind::LogMatches, check.text.clone())
                    .with_id(format!("{sid}/{}", check.id))
                    .with_context(Context {
                        check_id: Some(check.id.clone()),
                        check_title: Some(check.text.clone()),
                        expected: Some(Expectation {
                            description: Some(check.expect.clone()),
                            exit_code: Some(0),
                            ..Default::default()
                        }),
                        log: Some(run.log.clone()),
                        exit_code: Some(0),
                        ..Default::default()
                    });
                let v = self.ask_judge(&q);
                let d = decide(QuestionKind::LogMatches, &v.answer, ScriptResult::Passed, &self.thresholds);
                match d.action {
                    Action::PromoteToPassed | Action::Keep => {
                        let rec = CheckRecord::new(RecordState::Passed, By::Script).evidence(Evidence {
                            summary: first_pass_note.map(str::to_string),
                            script: Some(rel.to_string()),
                            exit_code: Some(0),
                            log: excerpt(&run.log),
                            ..Default::default()
                        });
                        o.result = CheckResult::Passed;
                        if self.record(project, sid, check, rec, &mut o) {
                            o.recorded_by = Some("script".into());
                        }
                        o
                    }
                    Action::Escalate => match self.runner.strong_allowed().cloned() {
                        Some(m) => self.ask_strong(project, &m, StrongPurpose::Escalated, sid, step_title, check, context),
                        None => {
                            o.result = CheckResult::NeedsModel;
                            o.via = "judge".into();
                            o.summary = Some(format!("スクリプトは通ったが判定が弱く、強いモデルが要る（{}）", d.reason));
                            o
                        }
                    },
                    Action::RevertToPending => {
                        let rec = CheckRecord::new(RecordState::Pending, By::Judge)
                            .actor(v.judge.clone())
                            .evidence(Evidence {
                                summary: Some(format!("スクリプトは通ったが、ログが期待と合わない（{}）", d.reason)),
                                probability: v.answer.probability(),
                                log: excerpt(&run.log),
                                script: Some(rel.to_string()),
                                exit_code: Some(0),
                                ..Default::default()
                            });
                        o.via = "judge".into();
                        o.result = CheckResult::NeedsModel;
                        o.summary = Some(format!("ログが期待と合わないため検証待ちに戻した（{}）", d.reason));
                        if self.record(project, sid, check, rec, &mut o) {
                            o.recorded_by = Some("judge".into());
                        }
                        o
                    }
                }
            }
            Some(EXIT_UNRUNNABLE) if !run.timed_out => {
                o.result = CheckResult::Skipped;
                o.summary = Some(format!(
                    "この環境では実行できない（終了コード 77）{}",
                    reason_line(&run.log).map(|l| format!(": {l}")).unwrap_or_default()
                ));
                if self.runner.escalate_unrunnable {
                    if let Some(m) = self.runner.strong_allowed().cloned() {
                        return self.ask_strong(project, &m, StrongPurpose::Escalated, sid, step_title, check, context);
                    }
                }
                o
            }
            code => {
                let code_text = code.map(|c| c.to_string()).unwrap_or_else(|| "なし（シグナル）".into());
                let reason = if run.timed_out {
                    format!(
                        "再実行用スクリプトが時間切れ（上限 {} 秒）で止められて落ちた",
                        self.limits.per_script.as_secs()
                    )
                } else {
                    format!(
                        "再実行用スクリプトが終了コード {code_text} で落ちた: {}",
                        failure_reason_line(&run.log).unwrap_or_else(|| "（出力なし）".into())
                    )
                };
                o.result = CheckResult::Failed;
                // Diagnose only a new failure: the same one as last time is a
                // failure by the script with the same exit code and the same
                // reason (the failure-like line picked from the output).
                let same_as_before = previous.is_some_and(|r| {
                    r.state == RecordState::Failed
                        && r.by == By::Script
                        && r.evidence.exit_code == code.map(i64::from)
                        && r.evidence.log.as_deref().and_then(failure_reason_line) == failure_reason_line(&run.log)
                        // A failed run right after a first pass is the script's
                        // fault, not the product's: never skip the next diagnosis.
                        && !r.evidence.extra.contains_key(EVIDENCE_FIRST_PASS_KEY)
                });
                let mut summary = reason.clone();
                if !same_as_before {
                    if let Some(m) = self.runner.strong_allowed().cloned() {
                        match self.diagnose(project, &m, sid, step_title, check, context, rel, &run) {
                            Diagnosed::Repaired(done) => return *done,
                            Diagnosed::Failed { diagnosis, note, repair, exhausted } => {
                                summary = format!("{reason}。{note}");
                                o.diagnosis = Some(diagnosis);
                                o.repair = repair;
                                o.kept_draft = exhausted.as_ref().and_then(|e| e.kept_draft.clone());
                                o.rewrites_exhausted = exhausted;
                            }
                        }
                    }
                }
                let rec = CheckRecord::new(RecordState::Failed, By::Script).evidence(Evidence {
                    summary: Some(summary.clone()),
                    script: Some(rel.to_string()),
                    exit_code: code.map(i64::from),
                    log: excerpt(&run.log),
                    ..Default::default()
                });
                o.summary = Some(summary);
                if self.record(project, sid, check, rec, &mut o) {
                    o.recorded_by = Some("script".into());
                }
                o
            }
        }
    }

    /// Tier 3 on a failing re-run script: the strong model follows the steps
    /// again and says whether the product or the script is at fault. A wrong
    /// script is rebuilt only when the rewrite passes when Kantoku runs it.
    #[allow(clippy::too_many_arguments)]
    fn diagnose(
        &mut self,
        project: &mut Project,
        model: &Arc<dyn StrongModel>,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        rel: &str,
        failed: &ScriptRun,
    ) -> Diagnosed {
        let mut req =
            self.strong_request(project, StrongPurpose::Diagnose, sid, step_title, check, context, Some(failed.log.clone()));
        req.previous_script = std::fs::read_to_string(project.abs(rel)).ok();
        req.previous_exit_code = failed.exit_code;
        self.summary.strong_calls += 1;
        self.summary.model_calls += 1;
        self.note(&format!("{sid}/{}: 強いモデル（{}）に落ちた理由を切り分けさせています", check.id, model.name()));
        let linted = match self.ask_linted(project, model, req, sid, check, Vec::new()) {
            Ok(r) => r,
            Err(e) => {
                let d = format!("診断できませんでした: {e}");
                return Diagnosed::Failed { note: d.clone(), diagnosis: d, repair: None, exhausted: None };
            }
        };
        let lint_note = linted.note();
        let Linted { reply, rejected: lint_rejected, checked, .. } = linted;
        let why = one_line(&reply.summary);
        let product =
            || Diagnosed::Failed { note: format!("診断: {why}"), diagnosis: why.clone(), repair: None, exhausted: None };
        let script_wrong = reply.cause == Some(FailureCause::Script);
        let rewrite = reply.script.as_deref().filter(|b| !b.trim().is_empty());
        let Some((limit, window)) = self.runner.script_repair else { return product() };
        if !script_wrong {
            return product();
        }
        if reply.verdict != StrongVerdict::Passed {
            // "The script is wrong" but the product did not meet the expectation either.
            return Diagnosed::Failed {
                note: format!("診断（スクリプトのせいと答えたが、踏み直しても期待を満たさなかったため作り直さない）: {why}"),
                diagnosis: why.clone(),
                repair: None,
                exhausted: None,
            };
        }
        let key = repair::key(sid, &check.id);
        let fail = |this: &mut Self, outcome: RepairOutcome, note: String| {
            let recent = this.repairs.recent(&key, &check.def_hash);
            this.repairs.remember(
                &key,
                RepairLog {
                    at: chrono::Local::now().to_rfc3339(),
                    def_hash: check.def_hash.clone(),
                    outcome,
                    why: why.clone(),
                    previous: None,
                    actor: Some(reply.actor.clone()),
                },
            );
            Diagnosed::Failed {
                note,
                diagnosis: why.clone(),
                repair: Some(ScriptRepair { outcome, why: why.clone(), previous: None, recent_repairs: recent }),
                exhausted: None,
            }
        };
        let Some(body) = rewrite else {
            return fail(self, RepairOutcome::RewriteFailed, format!("スクリプトの作り直しを試したが、書き直しがなかった（{why}）"));
        };
        if let Some(ex) = lint_rejected {
            let mut d = fail(
                self,
                RepairOutcome::RewriteFailed,
                format!(
                    "スクリプトの作り直しを試したが、{LINT_REWRITE_LIMIT} 回書き直させても{}ため置き換えなかった（{}）{}。強いモデルの見立て: {why}",
                    ex.reason.failed_ja(),
                    ex.last,
                    ex.kept_note()
                ),
            );
            if let Diagnosed::Failed { exhausted, .. } = &mut d {
                *exhausted = Some(ex);
            }
            return d;
        }
        if !self.repairs.allowed(&key, &check.def_hash, limit) {
            let recent = self.repairs.recent(&key, &check.def_hash);
            return fail(
                self,
                RepairOutcome::Limited,
                format!(
                    "同じ定義のままスクリプトの作り直しが続いている（最近 {window} 回の見張りで {} 回目になる）ため作り直さない: {why}",
                    recent + 1
                ),
            );
        }
        if project.redactor().has_private_path(body) {
            let (_, _, note) = self.keep_abspath_draft(project, sid, check, body);
            return fail(self, RepairOutcome::RewriteFailed, format!("スクリプトの作り直しを試したが、{SCRIPT_HAS_ABSOLUTE_PATH}{note}"));
        }
        // The rewrite already ran twice from `.kantoku/` (the run-twice check);
        // the old script stays until it passes.
        let text = with_header(body, sid, &check.id, &check.def_hash);
        let run = match checked {
            Some(run) => run,
            None => {
                let candidate =
                    self.state_dir.join("watch").join("repair-candidates").join(sid).join(format!("{}.sh", check.id));
                if let Err(e) = write_script(&candidate, &text) {
                    return fail(self, RepairOutcome::RewriteFailed, format!("スクリプトの作り直しを試したが、書き直しを置けなかった: {e}"));
                }
                let run = run_script(&candidate, self.work, self.limits.per_script);
                let _ = std::fs::remove_file(&candidate);
                run
            }
        };
        if run.error.is_some() || run.exit_code != Some(0) {
            let how = run.error.clone().unwrap_or_else(|| {
                format!(
                    "終了コード {}: {}",
                    run.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                    failure_reason_line(&run.log).unwrap_or_else(|| "（出力なし）".into())
                )
            });
            return fail(
                self,
                RepairOutcome::RewriteFailed,
                format!("スクリプトの作り直しを試したが通らなかった（{how}）。強いモデルの見立て: {why}"),
            );
        }
        // The rewrite passed: move the old script away (never delete it), then replace.
        let abs = project.abs(rel);
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let backup = self.state_dir.join("watch").join("replaced-scripts").join(sid).join(format!("{}-{stamp}.sh", check.id));
        let moved = backup
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| std::fs::copy(&abs, &backup).map(|_| ()));
        if let Err(e) = moved {
            return fail(self, RepairOutcome::RewriteFailed, format!("スクリプトの作り直しは通ったが、古いスクリプトを退避できなかった: {e}"));
        }
        if let Err(e) = write_script(&abs, &text) {
            return fail(self, RepairOutcome::RewriteFailed, format!("スクリプトの作り直しは通ったが、置き換えられなかった: {e}"));
        }
        let previous = backup
            .strip_prefix(self.root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| format!("{}/watch/replaced-scripts/{sid}/{}-{stamp}.sh", super::STATE_DIR_NAME, check.id));
        self.repairs.remember(
            &key,
            RepairLog {
                at: chrono::Local::now().to_rfc3339(),
                def_hash: check.def_hash.clone(),
                outcome: RepairOutcome::Replaced,
                why: why.clone(),
                previous: Some(previous.clone()),
                actor: Some(reply.actor.clone()),
            },
        );
        let recent = self.repairs.recent(&key, &check.def_hash);
        let summary = format!("スクリプトを作り直した（古いスクリプトの誤り: {why}）{}", lint_note.unwrap_or_default());
        let mut extra = serde_json::Map::new();
        extra.insert(EVIDENCE_REPAIR_KEY.into(), serde_json::json!({ "why": why, "previous": previous }));
        let rec = CheckRecord::new(RecordState::Passed, By::Script).actor(reply.actor.clone()).evidence(Evidence {
            summary: Some(summary.clone()),
            script: Some(rel.to_string()),
            exit_code: Some(0),
            log: excerpt(&run.log),
            extra,
            ..Default::default()
        });
        let mut o = self.outcome(sid, check, CheckResult::Passed, "script");
        o.script = Some(rel.to_string());
        o.exit_code = Some(0);
        o.summary = Some(summary);
        o.repair = Some(ScriptRepair { outcome: RepairOutcome::Replaced, why, previous: Some(previous), recent_repairs: recent });
        if self.record(project, sid, check, rec, &mut o) {
            o.recorded_by = Some("script".into());
        }
        Diagnosed::Repaired(Box::new(o))
    }

    /// A check that had not passed passed its script for the first time, and
    /// the run right after it failed: the script leans on what an earlier run
    /// left behind (r16, r17). The diagnosis is skipped; with a model the strong
    /// model is asked to rewrite the script (counted as one of the
    /// [`LINT_REWRITE_LIMIT`] rewrites; the rewrite goes through the lint and
    /// the run-twice check before it replaces the script). Without a model the
    /// check fails with that as its reason. Never "passed" from the old script.
    #[allow(clippy::too_many_arguments)]
    fn first_pass_rerun_failed(
        &mut self,
        project: &mut Project,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        rel: &str,
        first: &ScriptRun,
        second: &ScriptRun,
    ) -> CheckOutcome {
        let (a, b) = (draft_run(first), draft_run(second));
        let shown = lint::rerun_one_line(&a, &b);
        let base = format!(
            "初めて通ったあとに続けて走らせた 2 回目が落ちた（スクリプトの書き方の落ち。製品の落ちとはしない）: {shown}"
        );
        let mut o = self.outcome(sid, check, CheckResult::Failed, "script");
        o.script = Some(rel.to_string());
        o.exit_code = second.exit_code;
        let summary = match self.runner.strong_allowed().cloned() {
            None => {
                self.note(&format!(
                    "{sid}/{}: {base}。モデルを使わない見張りなので書き直させられず、通ったにしません",
                    check.id
                ));
                format!("{base}。モデルを使わない見張りのため書き直させられない（通ったにしない）")
            }
            Some(m) => match self.rewrite_after_first_pass(project, &m, sid, step_title, check, context, rel, &a, &b, &shown) {
                Ok(done) => return done,
                Err((note, exhausted)) => {
                    o.kept_draft = exhausted.as_ref().and_then(|e| e.kept_draft.clone());
                    o.rewrites_exhausted = exhausted;
                    format!("{base}。{note}")
                }
            },
        };
        let mut extra = serde_json::Map::new();
        extra.insert(
            EVIDENCE_FIRST_PASS_KEY.into(),
            serde_json::json!({
                "first": { "exit_code": a.exit_code, "last_line": a.last_line },
                "second": { "exit_code": b.exit_code, "last_line": b.last_line },
            }),
        );
        let rec = CheckRecord::new(RecordState::Failed, By::Script).evidence(Evidence {
            summary: Some(summary.clone()),
            script: Some(rel.to_string()),
            exit_code: second.exit_code.map(i64::from),
            log: excerpt(&second.log),
            extra,
            ..Default::default()
        });
        o.summary = Some(summary);
        if self.record(project, sid, check, rec, &mut o) {
            o.recorded_by = Some("script".into());
        }
        o
    }

    /// The rewrite of [`Self::first_pass_rerun_failed`] with a model. `Ok`: the
    /// rewrite replaced the script and the check was recorded passed. `Err`:
    /// the note for the failed record (and the given-up rewrites, if any).
    #[allow(clippy::too_many_arguments)]
    fn rewrite_after_first_pass(
        &mut self,
        project: &mut Project,
        model: &Arc<dyn StrongModel>,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        rel: &str,
        first: &lint::DraftRun,
        second: &lint::DraftRun,
        shown: &str,
    ) -> Result<CheckOutcome, (String, Option<RewritesExhausted>)> {
        let mut req = self.strong_request(project, StrongPurpose::Regenerate, sid, step_title, check, context, None);
        req.previous_script = std::fs::read_to_string(project.abs(rel)).ok();
        req.previous_exit_code = second.exit_code;
        req.lint_feedback = Some(lint::first_pass_request(first, second));
        self.summary.strong_calls += 1;
        self.summary.model_calls += 1;
        self.note(&format!(
            "{sid}/{}: 初めて通ったあとに続けて走らせた 2 回目が落ちたため、スクリプトの書き方の落ちとして、切り分けを飛ばして強いモデル（{}）に書き直させています（1 回目）: {shown}",
            check.id,
            model.name()
        ));
        let counted = vec![format!("初めて通ったあとの 2 回目が落ちた: {shown}")];
        let linted = self
            .ask_linted(project, model, req, sid, check, counted)
            .map_err(|e| (format!("強いモデルに書き直させられなかった: {e}"), None))?;
        let lint_note = linted.note().unwrap_or_default();
        let Linted { reply, rejected, checked, .. } = linted;
        if let Some(ex) = rejected {
            let note = format!(
                "書き直させたが、{LINT_REWRITE_LIMIT} 回書き直させても{}ため置き換えなかった（通ったにしない）: {}{}",
                ex.reason.failed_ja(),
                ex.last,
                ex.kept_note()
            );
            return Err((note, Some(ex)));
        }
        let Some(body) = reply.script.as_deref().filter(|b| !b.trim().is_empty()) else {
            return Err((format!("書き直させたが、書き直しがなかった（強いモデルの所見: {}）", one_line(&reply.summary)), None));
        };
        if project.redactor().has_private_path(body) {
            let (_, _, note) = self.keep_abspath_draft(project, sid, check, body);
            return Err((format!("書き直させたが、{SCRIPT_HAS_ABSOLUTE_PATH}{note}"), None));
        }
        let Some(run) = checked else {
            return Err(("書き直させたが、置く前に走らせられなかった".into(), None));
        };
        if run.error.is_some() || run.exit_code != Some(0) {
            let how = run.error.clone().unwrap_or_else(|| {
                format!(
                    "終了コード {}: {}",
                    run.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                    failure_reason_line(&run.log).unwrap_or_else(|| "（出力なし）".into())
                )
            });
            return Err((format!("書き直させたスクリプトが通らなかったため置き換えなかった（{how}）"), None));
        }
        // The rewrite passed twice before placing: move the old script away
        // (never delete it), then replace it.
        let abs = project.abs(rel);
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let backup = self.state_dir.join("watch").join("replaced-scripts").join(sid).join(format!("{}-{stamp}.sh", check.id));
        let moved = backup
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| std::fs::copy(&abs, &backup).map(|_| ()));
        if let Err(e) = moved {
            return Err((format!("書き直しは通ったが、古いスクリプトを退避できなかった: {e}"), None));
        }
        let text = with_header(body, sid, &check.id, &check.def_hash);
        if let Err(e) = write_script(&abs, &text) {
            return Err((format!("書き直しは通ったが、置き換えられなかった: {e}"), None));
        }
        let previous = backup
            .strip_prefix(self.root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| format!("{}/watch/replaced-scripts/{sid}/{}-{stamp}.sh", super::STATE_DIR_NAME, check.id));
        let why = format!("初めて通ったあとに続けて走らせた 2 回目が落ちた（{shown}）");
        let key = repair::key(sid, &check.id);
        self.repairs.remember(
            &key,
            RepairLog {
                at: chrono::Local::now().to_rfc3339(),
                def_hash: check.def_hash.clone(),
                outcome: RepairOutcome::Replaced,
                why: why.clone(),
                previous: Some(previous.clone()),
                actor: Some(reply.actor.clone()),
            },
        );
        let recent = self.repairs.recent(&key, &check.def_hash);
        let summary = format!(
            "初めて通ったあとに続けて走らせた 2 回目が落ちたため、スクリプトの書き方の落ちとして切り分けを飛ばし、スクリプトを書き直させた（{shown}）{lint_note}"
        );
        let mut extra = serde_json::Map::new();
        extra.insert(EVIDENCE_REPAIR_KEY.into(), serde_json::json!({ "why": why, "previous": previous }));
        let rec = CheckRecord::new(RecordState::Passed, By::Script).actor(reply.actor.clone()).evidence(Evidence {
            summary: Some(summary.clone()),
            script: Some(rel.to_string()),
            exit_code: Some(0),
            log: excerpt(&run.log),
            extra,
            ..Default::default()
        });
        let mut o = self.outcome(sid, check, CheckResult::Passed, "script");
        o.script = Some(rel.to_string());
        o.exit_code = Some(0);
        o.summary = Some(summary);
        o.repair = Some(ScriptRepair { outcome: RepairOutcome::Replaced, why, previous: Some(previous), recent_repairs: recent });
        if self.record(project, sid, check, rec, &mut o) {
            o.recorded_by = Some("script".into());
        }
        Ok(o)
    }

    /// A placed re-run script drops the agent mark (r5): it is not run. With
    /// the strong model, the model writes it again within this watch, with the
    /// offending lines and the rule (r6; the request counts as one of the
    /// [`LINT_REWRITE_LIMIT`] rewrites). Without it, the check needs the model
    /// (r7); a current "passed" record is not trusted (it may have been made
    /// where a human could be recorded) and goes back to pending, with the
    /// reason and the script in its evidence (script-mark-reset r1/r2). The
    /// earlier pass stays in the history; any other record is left as it is.
    #[allow(clippy::too_many_arguments)]
    fn placed_drops_mark(
        &mut self,
        project: &mut Project,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        rel: &str,
        text: String,
        marks: &[lint::LintIssue],
        previous: Option<&daihon_core::Record>,
    ) -> CheckOutcome {
        let shown = lint::one_line(marks);
        let mark = lint::mark_label(marks);
        match self.runner.strong_allowed().cloned() {
            None if daihon_core::derive::check_status(check, previous) == CheckStatus::Passed => {
                let summary = format!(
                    "再実行用スクリプトが {mark} を外す書き方なので、前の「通った」を当てにせず検証待ちに戻した（走らせなかった。作り直しに強いモデルが要る。スクリプト: {rel}）: {shown}"
                );
                self.note(&format!(
                    "{sid}/{}: 置いてある再実行用スクリプトが {mark} を外す書き方なので走らせず、前の「通った」を当てにせず検証待ちに戻しました（スクリプト: {rel}）: {shown}",
                    check.id
                ));
                // The script did not run (no exit code), so this is a rule's
                // decision rather than a script's record.
                let rec = CheckRecord::new(RecordState::Pending, By::Judge).actor(MARK_RESET_ACTOR).evidence(Evidence {
                    summary: Some(summary.clone()),
                    script: Some(rel.to_string()),
                    ..Default::default()
                });
                let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "rule");
                o.script = Some(rel.to_string());
                o.summary = Some(summary);
                if self.record(project, sid, check, rec, &mut o) {
                    o.recorded_by = Some("judge".into());
                }
                o
            }
            None => {
                self.note(&format!(
                    "{sid}/{}: 置いてある再実行用スクリプトが {mark} を外す書き方なので走らせませんでした（記録は変えない。作り直しに強いモデルが要る）: {shown}",
                    check.id
                ));
                let mut o = self.outcome(sid, check, CheckResult::NeedsModel, "none");
                o.script = Some(rel.to_string());
                o.summary = Some(format!(
                    "再実行用スクリプトが {mark} を外す書き方なので走らせなかった（記録は変えない。作り直しに強いモデルが要る）: {shown}"
                ));
                o
            }
            Some(m) => {
                self.note(&format!(
                    "{sid}/{}: 置いてある再実行用スクリプトが {mark} を外す書き方なので走らせず、強いモデル（{}）に作り直させています: {shown}",
                    check.id,
                    m.name()
                ));
                let prior = Prior {
                    feedback: lint::placed_mark_request(marks),
                    previous_script: Some(text),
                    counted: vec![format!("置いてあった再実行用スクリプトが {mark} を外す書き方だった（走らせなかった）: {shown}")],
                };
                self.ask_strong_with(project, &m, StrongPurpose::Regenerate, sid, step_title, check, context, Some(prior))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn strong_request(
        &self,
        project: &Project,
        purpose: StrongPurpose,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        previous_log: Option<String>,
    ) -> StrongRequest {
        StrongRequest {
            purpose,
            root: self.work.to_path_buf(),
            scenario: sid.to_string(),
            check: check.id.clone(),
            step_title: step_title.to_string(),
            text: check.text.clone(),
            operation: check.operation.clone(),
            expect: check.expect.clone(),
            def_hash: check.def_hash.clone(),
            // In the copy's `.kantoku/` (the strong model works in the copy).
            draft_path: self
                .work
                .join(super::STATE_DIR_NAME)
                .join("verify")
                .join("drafts")
                .join(sid)
                .join(format!("{}.sh", check.id)),
            header: script_header(sid, &check.id, &check.def_hash),
            context: context.to_string(),
            previous_log: previous_log.map(|l| excerpt(&l).unwrap_or_default()),
            previous_script: None,
            previous_exit_code: None,
            lint_feedback: None,
        }
        .with_project_dir(project)
    }

    /// Ask the strong model, then check the script it leaves before it is
    /// placed, without a model: first [`lint`] (`bash -n` and `$name` followed
    /// by a non-ASCII character), then two runs in a row whose results (exit
    /// 0, 77 or anything else) must be the same. A script that fails either is
    /// never used: the model is asked to write it again with what went wrong
    /// and how to fix it, at most [`LINT_REWRITE_LIMIT`] times in total; after
    /// that the reply comes back with [`Linted::rejected`] set. A script that
    /// passes comes back with the second run in [`Linted::checked`]. The first
    /// call is counted by the caller.
    fn ask_linted(
        &mut self,
        project: &Project,
        model: &Arc<dyn StrongModel>,
        mut req: StrongRequest,
        sid: &str,
        check: &Check,
        counted: Vec<String>,
    ) -> Result<Linted, String> {
        let mut reply = model.verify(&req)?;
        // `counted`: rewrites asked for before this call (the request itself is
        // one when it is the rewrite after a failed run right after a first pass).
        let mut rewrites: Vec<String> = counted;
        loop {
            // A diagnosis carries a script only as the rewrite of a wrong one.
            let uses_script = req.purpose != StrongPurpose::Diagnose
                || (reply.cause == Some(FailureCause::Script) && reply.verdict == StrongVerdict::Passed);
            let Some(body) = reply.script.as_deref().filter(|b| uses_script && !b.trim().is_empty()) else {
                return Ok(Linted { reply, rewrites, rejected: None, checked: None, hit_lines: Vec::new() });
            };
            let text = with_header(body, sid, &check.id, &check.def_hash);
            // The script goes into the (public) script directory as it is:
            // Kantoku never rewrites it, so one carrying a home / temp /
            // repository absolute path is never placed. Checked after the
            // other checks (their reasons come first); the lines that hit go
            // back to the model masked, with the rule.
            let redactor = project.redactor();
            let hit_lines = if redactor.has_private_path(body) {
                let hits = private_path_lines(&redactor, &text);
                if hits.is_empty() {
                    // The path spans lines: still name the rule.
                    vec![format!("（行に分けられなかった）{}", one_line(&redactor.text(body)))]
                } else {
                    hits
                }
            } else {
                Vec::new()
            };
            let issues = lint::lint_script(&text, &self.state_dir.join("verify").join("lint"));
            let (reason, shown, feedback) = if issues.is_empty() {
                // A script that calls a real model runs once, not twice (r18).
                let times = if limits::calls_real_model(&text) { 1 } else { 2 };
                let (runs, run) = self.run_drafts(&text, sid, &check.id, times);
                let limit = self.limits.pre_place;
                let private = !hit_lines.is_empty();
                if runs.iter().any(|r| r.elapsed > limit) {
                    (RewriteReason::Slow, lint::slow_one_line(&runs, limit), lint::slow_request(&runs, limit, private))
                } else if runs.iter().any(|r| r.leftovers) {
                    // Left a background process behind (r20), even within the limit.
                    (
                        RewriteReason::Leftover,
                        lint::leftover_one_line(&runs),
                        lint::leftover_request(&runs, private),
                    )
                } else if runs.len() == 2 && runs[0].class() != runs[1].class() {
                    let (first, second) = (&runs[0], &runs[1]);
                    (RewriteReason::Rerun, lint::rerun_one_line(first, second), lint::rerun_request(first, second, private))
                } else if private {
                    (RewriteReason::AbsPath, lint::abspath_one_line(&hit_lines), lint::abspath_request(&hit_lines))
                } else {
                    return Ok(Linted { reply, rewrites, rejected: None, checked: Some(run), hit_lines: Vec::new() });
                }
            } else {
                let mut request = lint::rewrite_request(&issues);
                if !hit_lines.is_empty() {
                    // Not run: the absolute path goes back with the lint, masked.
                    request.push('\n');
                    request.push_str(&lint::abspath_request(&hit_lines));
                }
                (RewriteReason::Lint, lint::one_line(&issues), request)
            };
            let drops_mark = reason == RewriteReason::Lint && !lint::mark_issues(&issues).is_empty();
            let what = match reason {
                RewriteReason::Lint if drops_mark => {
                    format!("{} を外す書き方だった（検査に引っかかった）: {shown}", lint::mark_label(&lint::mark_issues(&issues)))
                }
                RewriteReason::Lint => format!("検査に引っかかった: {shown}"),
                RewriteReason::Rerun => format!("続けて 2 回走らせた結果が違った: {shown}"),
                RewriteReason::Slow => format!("時間が上限を超えた: {shown}"),
                RewriteReason::Leftover => format!("裏にプロセスが残った: {shown}"),
                RewriteReason::AbsPath => format!("絶対パスが入っていた: {shown}"),
            };
            if rewrites.len() >= LINT_REWRITE_LIMIT {
                self.note(&format!(
                    "{sid}/{}: 強いモデルが書いたスクリプトが、{LINT_REWRITE_LIMIT} 回書き直させても{}ため、書き直しを打ち切りました（置かない）: {shown}",
                    check.id,
                    reason.failed_ja()
                ));
                let mut drafts = rewrites.clone();
                drafts.push(what);
                let kept_draft = self.keep_draft(sid, &check.id, &text);
                if let Some(p) = &kept_draft {
                    self.note(&format!("{sid}/{}: 置かなかった最後の下書きを {p} に残しました", check.id));
                }
                return Ok(Linted {
                    reply,
                    rejected: Some(RewritesExhausted {
                        reason,
                        rewrites: rewrites.len() as u32,
                        drafts,
                        last: shown,
                        kept_draft,
                    }),
                    rewrites,
                    checked: None,
                    hit_lines: if reason == RewriteReason::AbsPath { hit_lines } else { Vec::new() },
                });
            }
            rewrites.push(what);
            let why = match reason {
                RewriteReason::Lint if drops_mark => {
                    format!("{} を外す書き方だった（検査に引っかかった）", lint::mark_label(&lint::mark_issues(&issues)))
                }
                RewriteReason::Lint => "検査に引っかかった".to_string(),
                RewriteReason::Rerun => "続けて 2 回走らせた結果が違った".to_string(),
                RewriteReason::Slow => "かかった時間が置く前の時間の上限を超えた".to_string(),
                RewriteReason::Leftover => "本体が終わったあとに裏にプロセスを残した".to_string(),
                RewriteReason::AbsPath => {
                    "絶対パス（ホームディレクトリ・一時フォルダ・リポジトリのルート）が入っていた".to_string()
                }
            };
            self.note(&format!(
                "{sid}/{}: 強いモデルが書いたスクリプトが{why}ため、置かずに書き直させています（{} 回目）: {shown}",
                check.id,
                rewrites.len()
            ));
            req.lint_feedback = Some(feedback);
            self.summary.strong_calls += 1;
            self.summary.model_calls += 1;
            reply = model.verify(&req)?;
        }
    }

    /// Run a draft `times` times in a row (twice; once for a script that
    /// calls a real model) from `.kantoku/` (repository root as the working
    /// directory), as the placed script would be run. Returns every run and
    /// the last run in full.
    fn run_drafts(&self, text: &str, sid: &str, cid: &str, times: usize) -> (Vec<lint::DraftRun>, ScriptRun) {
        let path = self.state_dir.join("verify").join("rerun").join(sid).join(format!("{cid}.sh"));
        if let Err(e) = write_script(&path, text) {
            let why = format!("下書きを置けなかった: {e}");
            let run = lint::DraftRun { exit_code: None, last_line: why.clone(), elapsed: Duration::ZERO, leftovers: false };
            return (
                vec![run; times.max(1)],
                ScriptRun {
                    exit_code: None,
                    log: String::new(),
                    error: Some(why),
                    timed_out: false,
                    elapsed: Duration::ZERO,
                    leftovers: false,
                },
            );
        }
        let mut runs = Vec::new();
        let mut last = run_script(&path, self.work, self.limits.per_script);
        runs.push(draft_run(&last));
        for _ in 1..times.max(1) {
            last = run_script(&path, self.work, self.limits.per_script);
            runs.push(draft_run(&last));
        }
        let _ = std::fs::remove_file(&path);
        (runs, last)
    }

    /// Tier 3: the strong model follows the steps; Kantoku runs the script it
    /// leaves and records that result.
    #[allow(clippy::too_many_arguments)]
    fn ask_strong(
        &mut self,
        project: &mut Project,
        model: &Arc<dyn StrongModel>,
        purpose: StrongPurpose,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
    ) -> CheckOutcome {
        self.ask_strong_with(project, model, purpose, sid, step_title, check, context, None)
    }

    /// [`Self::ask_strong`], with what went wrong with the placed script
    /// (`prior`): it goes into the first request, and the placed script is
    /// moved under `.kantoku/` before the new one replaces it.
    #[allow(clippy::too_many_arguments)]
    fn ask_strong_with(
        &mut self,
        project: &mut Project,
        model: &Arc<dyn StrongModel>,
        purpose: StrongPurpose,
        sid: &str,
        step_title: &str,
        check: &Check,
        context: &str,
        prior: Option<Prior>,
    ) -> CheckOutcome {
        let mut req = self.strong_request(project, purpose, sid, step_title, check, context, None);
        let replaces = prior.is_some();
        let counted = match prior {
            Some(p) => {
                req.lint_feedback = Some(p.feedback);
                req.previous_script = p.previous_script;
                p.counted
            }
            None => Vec::new(),
        };
        self.summary.strong_calls += 1;
        self.summary.model_calls += 1;
        self.note(&format!("{sid}/{}: 強いモデル（{}）に確かめさせています", check.id, model.name()));
        let mut o = self.outcome(sid, check, CheckResult::Error, "model");
        let linted = match self.ask_linted(project, model, req, sid, check, counted) {
            Ok(r) => r,
            Err(e) => {
                o.summary = Some(format!("強いモデルで確かめられませんでした: {e}"));
                return o;
            }
        };
        let lint_note = linted.note().unwrap_or_default();
        let Linted { reply, rejected, checked, hit_lines, .. } = linted;
        if let Some(ex) = rejected {
            // Never placed, never recorded: the check is not "passed".
            o.summary = Some(if ex.reason == RewriteReason::AbsPath {
                format!(
                    "{SCRIPT_HAS_ABSOLUTE_PATH}ため、{LINT_REWRITE_LIMIT} 回書き直させても置かなかった（通ったにしない）: {}{}",
                    ex.last,
                    ex.kept_note()
                )
            } else {
                format!(
                    "強いモデルが書いたスクリプトが、{LINT_REWRITE_LIMIT} 回書き直させても{}ため置かなかった（通ったにしない）: {}{}",
                    ex.reason.failed_ja(),
                    ex.last,
                    ex.kept_note()
                )
            });
            o.kept_draft = ex.kept_draft.clone();
            o.hit_lines = hit_lines;
            o.rewrites_exhausted = Some(ex);
            return o;
        }

        if let Some(body) = reply.script.as_deref().filter(|b| !b.trim().is_empty()) {
            // The script goes into the (public) script directory as it is:
            // Kantoku never rewrites it, so one carrying a home / temp /
            // repository absolute path is not placed at all.
            // ask_linted already sends such a draft back; kept as a safety net.
            if project.redactor().has_private_path(body) {
                let (kept, hits, note) = self.keep_abspath_draft(project, sid, check, body);
                o.summary = Some(format!("{SCRIPT_HAS_ABSOLUTE_PATH}（置かなかった）{note}"));
                o.kept_draft = kept;
                o.hit_lines = hits;
                return o;
            }
            let rel = project.script_path(sid, &check.id);
            let abs = project.abs(&rel);
            if replaces && abs.is_file() {
                // Move the placed script away (never delete it).
                let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
                let backup =
                    self.state_dir.join("watch").join("replaced-scripts").join(sid).join(format!("{}-{stamp}.sh", check.id));
                let moved = backup
                    .parent()
                    .map(std::fs::create_dir_all)
                    .unwrap_or(Ok(()))
                    .and_then(|_| std::fs::copy(&abs, &backup).map(|_| ()));
                if let Err(e) = moved {
                    o.summary = Some(format!("置いてあった再実行用スクリプトを退避できなかったため、置き換えなかった: {e}{lint_note}"));
                    return o;
                }
            }
            if let Err(e) = write_script(&abs, &with_header(body, sid, &check.id, &check.def_hash)) {
                o.summary = Some(format!("再実行用スクリプトを書けませんでした: {e}"));
                return o;
            }
            o.script = Some(rel.clone());
            // Kantoku ran the script itself (twice, before placing it) before
            // recording anything; the second run is the result.
            let run = checked.unwrap_or_else(|| run_script(&abs, self.work, self.limits.per_script));
            o.exit_code = run.exit_code;
            if let Some(e) = run.error {
                o.summary = Some(e);
                return o;
            }
            o.via = "script".into();
            let (state, result, summary) = match run.exit_code {
                Some(0) => (Some(RecordState::Passed), CheckResult::Passed, reply.summary.clone()),
                Some(EXIT_UNRUNNABLE) => (
                    None,
                    CheckResult::Skipped,
                    format!("強いモデルが書いたスクリプトが、この環境では実行できない（77）: {}", reply.summary),
                ),
                code => (
                    Some(RecordState::Failed),
                    CheckResult::Failed,
                    format!(
                        "再実行用スクリプトが終了コード {} で落ちた: {}（強いモデルの所見: {}）",
                        code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                        failure_reason_line(&run.log).unwrap_or_else(|| "（出力なし）".into()),
                        reply.summary
                    ),
                ),
            };
            let summary = format!("{summary}{lint_note}");
            o.result = result;
            o.summary = Some(summary.clone());
            if let Some(state) = state {
                // The strong model followed the steps and wrote the script:
                // the record says so (`by: model`, its actor), and its evidence
                // is the run Kantoku made of that script (first-verify r3).
                let rec = CheckRecord::new(state, By::Model).actor(reply.actor.clone()).evidence(Evidence {
                    summary: Some(summary),
                    script: Some(rel),
                    exit_code: run.exit_code.map(i64::from),
                    log: excerpt(&run.log),
                    ..Default::default()
                });
                if self.record(project, sid, check, rec, &mut o) {
                    o.recorded_by = Some("model".into());
                }
            }
            return o;
        }
        // No script: record the model's own observation.
        let reply = StrongReply { summary: format!("{}{lint_note}", reply.summary), ..reply };
        let state = match reply.verdict {
            StrongVerdict::Passed => Some((RecordState::Passed, CheckResult::Passed)),
            StrongVerdict::Failed => Some((RecordState::Failed, CheckResult::Failed)),
            StrongVerdict::Cannot => None,
        };
        o.summary = Some(reply.summary.clone());
        match state {
            None => {
                o.result = CheckResult::Skipped;
                o
            }
            Some((st, result)) => {
                o.result = result;
                let rec = CheckRecord::new(st, By::Model).actor(reply.actor.clone()).summary(reply.summary);
                if self.record(project, sid, check, rec, &mut o) {
                    o.recorded_by = Some("model".into());
                }
                o
            }
        }
    }
}

/// What went wrong with a placed script, for the first request to the strong
/// model ([`Run::ask_strong_with`]).
struct Prior {
    /// Added to the prompt (`lint_feedback`).
    feedback: String,
    /// The placed script, shown to the model.
    previous_script: Option<String>,
    /// Counted as rewrites already asked for (the request itself is one).
    counted: Vec<String>,
}

/// The strong model's reply after the model-free check of its script.
struct Linted {
    reply: StrongReply,
    /// What each draft that was sent back for a rewrite failed on.
    rewrites: Vec<String>,
    /// Set when the rewrites were given up (the last draft still failed).
    rejected: Option<RewritesExhausted>,
    /// The second of the two runs of the script that passed the checks.
    checked: Option<ScriptRun>,
    /// When the last draft was given up for an absolute path: the lines that
    /// hit, masked (`<n> 行目: <line>`).
    hit_lines: Vec<String>,
}

impl Linted {
    /// The note added to the check's reason when a draft was sent back.
    fn note(&self) -> Option<String> {
        if self.rewrites.is_empty() {
            return None;
        }
        let each: Vec<String> =
            self.rewrites.iter().enumerate().map(|(i, r)| format!("{} 回目: {r}", i + 1)).collect();
        Some(format!("（置く前の確かめに通らなかったため書き直させた。{}）", each.join(" / ")))
    }
}

/// What [`Run::diagnose`] decided.
enum Diagnosed {
    /// The script was rebuilt and the check recorded passed.
    Repaired(Box<CheckOutcome>),
    /// Record `failed`; `note` goes into the reason.
    Failed { diagnosis: String, note: String, repair: Option<ScriptRepair>, exhausted: Option<RewritesExhausted> },
}

/// How many re-run scripts of the scenario `sid` carry the mark of a script
/// calling a real model (r21).
/// What has not passed in a dependency that is not met: the auto checks of a
/// scenario that have not passed (`<scenario>/<check>`; the scenario id when
/// there is none to name), or `spike:<id>` for a spike.
pub fn unmet_dependency(report: &daihon_core::StatusReport, dep: &daihon_core::Dependency) -> UnmetDependency {
    let dependency = dep.to_string();
    let not_passed = match dep {
        daihon_core::Dependency::Spike(_) => vec![dependency.clone()],
        daihon_core::Dependency::Scenario(id) => {
            let ids: Vec<String> = report
                .scenario(id)
                .map(|v| {
                    v.steps
                        .iter()
                        .flat_map(|s| &s.checks)
                        .filter(|c| c.mode.counts_as_auto() && c.status != CheckStatus::Passed)
                        .map(|c| format!("{id}/{}", c.id))
                        .collect()
                })
                .unwrap_or_default();
            if ids.is_empty() {
                vec![dependency.clone()]
            } else {
                ids
            }
        }
    };
    UnmetDependency { dependency, not_passed }
}

fn real_model_scripts(project: &Project, sid: &str) -> usize {
    let Some(dir) = project.abs(&project.script_path(sid, "_")).parent().map(Path::to_path_buf) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else { return 0 };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "sh"))
        .filter(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| limits::calls_real_model(&t)))
        .count()
}

/// One run as the run-twice check sees it.
fn draft_run(r: &ScriptRun) -> lint::DraftRun {
    lint::DraftRun {
        exit_code: r.exit_code,
        last_line: r.error.clone().or_else(|| reason_line(&r.log)).unwrap_or_else(|| "（出力なし）".into()),
        elapsed: r.elapsed,
        leftovers: r.leftovers,
    }
}

/// The lines of `text` that carry an absolute path to replace, as
/// `<n> 行目: <line>` with the paths replaced (at most 5, 200 characters each).
fn private_path_lines(redactor: &crate::redact::Redactor, text: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| redactor.has_private_path(l))
        .take(5)
        .map(|(i, l)| format!("{} 行目: {}", i + 1, one_line(&redactor.text(l))))
        .collect()
}

/// One line of at most 200 characters.
fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(200).collect()
}

trait WithProjectDir {
    fn with_project_dir(self, project: &Project) -> Self;
}

impl WithProjectDir for StrongRequest {
    /// Point the context at the script directory too (for the model).
    fn with_project_dir(mut self, project: &Project) -> Self {
        self.context = format!("（台本ディレクトリ: {}）\n\n{}", project.script.dir, self.context);
        self
    }
}

// ---------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------

/// Why a script from the strong model was not placed.
pub const SCRIPT_HAS_ABSOLUTE_PATH: &str =
    "再実行用スクリプトに絶対パス（ホームディレクトリ・一時フォルダ・リポジトリのルート）が入っている";

/// The two header lines a re-run script must carry (scenario-format 18.6).
pub fn script_header(sid: &str, cid: &str, def_hash: &str) -> String {
    format!("# daihon-check: {sid}/{cid}\n# def-hash: {def_hash}")
}

/// Make sure `body` carries the header lines for this definition within its
/// first 10 lines (replacing stale ones, inserting after the shebang).
pub fn with_header(body: &str, sid: &str, cid: &str, def_hash: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .filter(|l| !l.starts_with("# daihon-check:") && !l.starts_with("# def-hash:"))
        .collect();
    let mut out = Vec::new();
    let mut rest = lines.as_slice();
    if let Some(first) = rest.first().filter(|l| l.starts_with("#!")) {
        out.push(first.to_string());
        rest = &rest[1..];
    } else {
        out.push("#!/usr/bin/env bash".to_string());
    }
    out.push(script_header(sid, cid, def_hash));
    out.extend(rest.iter().map(|l| l.to_string()));
    let mut text = out.join("\n");
    text.push('\n');
    text
}

fn write_script(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("sh.tmp-{}", std::process::id()));
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, path)
}

pub(crate) struct ScriptRun {
    pub(crate) exit_code: Option<i32>,
    pub(crate) log: String,
    pub(crate) error: Option<String>,
    /// Stopped at the per-script time limit (the log ends with "時間切れ").
    pub(crate) timed_out: bool,
    /// From the start until the script itself ended.
    pub(crate) elapsed: Duration,
    /// Processes started by the script were still there when the script
    /// itself ended (they were killed).
    pub(crate) leftovers: bool,
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Run a re-run script with the repository root as the working directory
/// and the watcher's own environment (its `PATH` as it is: what the script
/// can find is what this environment has). The developer's mark
/// ([`crate::workers::DEVELOPER_MARK_ENV`]) and the inside-run mark
/// ([`crate::workers::INSIDE_RUN_ENV`]) are never passed on: the watcher's
/// re-run scripts are not the developer, even when the developer started the
/// watcher (`kantoku watch --once --no-record` inside the fix loop).
///
/// The script runs in a process group of its own. When the script itself
/// ends, what is left of the group (background children holding the output
/// open) is killed and the run is over. A script that takes longer than
/// `timeout` is stopped (the whole group); its log ends with the line
/// `時間切れ（上限 N 秒）…`, [`ScriptRun::timed_out`] is set and the exit code
/// is [`EXIT_TIMED_OUT`].
///
/// When starting the script is refused with "Text file busy" (ETXTBSY), it
/// is retried up to [`process::BUSY_SPAWN_RETRIES`] times with short waits
/// ([`process::spawn_retrying_busy`]); if it is still refused, the error says
/// "Text file busy" and how many tries were made.
pub(crate) fn run_script(path: &Path, root: &Path, timeout: Duration) -> ScriptRun {
    let mut spec = if is_executable(path) {
        CommandSpec::new(path.to_string_lossy().into_owned())
    } else {
        CommandSpec::new("bash").arg(path.to_string_lossy().into_owned())
    };
    spec = spec
        .cwd(root)
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env_remove(crate::workers::DEVELOPER_MARK_ENV)
        .env_remove(crate::workers::INSIDE_RUN_ENV)
        .kill_leftovers(true)
        // A script written a moment ago can be refused to start with
        // "Text file busy" on Linux while another thread forks; only that
        // start is retried (a few times, under 2 s), never the run itself.
        .retry_busy_spawn(true);
    let join = |out: &process::ProcessOutput| {
        let mut log = out.stdout.trim_end().to_string();
        if !out.stderr.trim().is_empty() {
            if !log.is_empty() {
                log.push('\n');
            }
            log.push_str(out.stderr.trim_end());
        }
        log
    };
    match process::run_with_progress(&spec, timeout, None, &mut |_| {}) {
        Ok(out) if out.timed_out => {
            let mut log = join(&out);
            if !log.is_empty() {
                log.push('\n');
            }
            log.push_str(&format!("時間切れ（上限 {} 秒）: Kantoku が再実行用スクリプトを止めた", timeout.as_secs()));
            ScriptRun {
                exit_code: Some(EXIT_TIMED_OUT),
                log,
                error: None,
                timed_out: true,
                elapsed: Duration::from_millis(out.duration_ms),
                leftovers: false,
            }
        }
        Ok(out) => ScriptRun {
            exit_code: out.exit_code,
            log: join(&out),
            error: None,
            timed_out: false,
            elapsed: Duration::from_millis(out.duration_ms),
            leftovers: out.leftovers,
        },
        Err(e) => ScriptRun {
            exit_code: None,
            log: String::new(),
            error: Some(format!("再実行用スクリプトを起動できませんでした: {e}")),
            timed_out: false,
            elapsed: Duration::ZERO,
            leftovers: false,
        },
    }
}

/// The last non-empty output line (the reason of a skip, the last line the
/// run-twice check compares).
pub(crate) fn reason_line(log: &str) -> Option<String> {
    log.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(200).collect())
}

/// Words that start a failure-like line (`NG: …`, `FAIL …`, `not ok 3`).
const FAILURE_HEADS: &[&str] = &["NG", "FAIL", "FAILED", "ERROR", "not ok"];
/// Words that start a success-like line (`OK: …`, `PASS`).
const SUCCESS_HEADS: &[&str] = &["OK", "PASS", "PASSED"];

/// Whether the trimmed `line` starts with one of `heads` (case-insensitive)
/// followed by the end of the line or a character that is not an ASCII
/// letter or digit.
fn starts_with_head(line: &str, heads: &[&str]) -> bool {
    heads.iter().any(|h| {
        line.get(..h.len()).is_some_and(|p| p.eq_ignore_ascii_case(h))
            && line[h.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric())
    })
}

/// The reason of a failed script run, picked from its output:
/// the first failure-like line; else the last non-empty line that is not
/// success-like; else (only success-like lines) a sentence saying no
/// failure-like line was found, with the last line attached. The head words
/// are a guess, not a contract with the script: the whole tail of the output
/// stays in the record's excerpt either way. `None` when the output is empty.
pub(crate) fn failure_reason_line(log: &str) -> Option<String> {
    let cut = |l: &str| -> String { l.chars().take(200).collect() };
    let lines: Vec<&str> = log.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if let Some(l) = lines.iter().find(|l| starts_with_head(l, FAILURE_HEADS)) {
        return Some(cut(l));
    }
    if let Some(l) = lines.iter().rev().find(|l| !starts_with_head(l, SUCCESS_HEADS)) {
        return Some(cut(l));
    }
    lines.last().map(|l| format!("出力に失敗らしい行が無い（最後の行は「{}」）", cut(l)))
}

/// The tail of a log, at most [`LOG_LIMIT`] characters (`None` when empty).
fn excerpt(log: &str) -> Option<String> {
    let t = log.trim();
    if t.is_empty() {
        return None;
    }
    let n = t.chars().count();
    Some(if n <= LOG_LIMIT {
        t.to_string()
    } else {
        format!("…{}", t.chars().skip(n - LOG_LIMIT).collect::<String>())
    })
}

/// Path-like words inside the inline code of a check (`src/a.rs`, `Cargo.toml`).
fn related_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, part) in text.split('`').enumerate() {
        if i % 2 == 0 {
            continue;
        }
        for word in part.split_whitespace() {
            let w = word.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
            let looks_like_path = (w.contains('/') || w.rsplit_once('.').is_some_and(|(a, b)| !a.is_empty() && b.len() <= 5 && b.chars().all(|c| c.is_ascii_alphanumeric())))
                && !w.starts_with('-')
                && !w.contains("://")
                && !w.contains('=');
            if looks_like_path && !out.iter().any(|x| x == w) {
                out.push(w.trim_start_matches("./").to_string());
            }
        }
    }
    out
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Files changed since `last_head` (committed, uncommitted and untracked),
/// without the script's `state/` and `.kantoku/`.
fn changed_files(root: &Path, last_head: Option<&str>, state_rel: &str) -> Vec<String> {
    let Some(head) = last_head else { return Vec::new() };
    let mut files: Vec<String> = Vec::new();
    for args in [
        vec!["diff", "--name-only", head, "--", "."],
        vec!["ls-files", "--others", "--exclude-standard", "--", "."],
    ] {
        if let Some(text) = git(root, &args) {
            files.extend(text.lines().map(str::to_string));
        }
    }
    files.retain(|f| !Path::new(f).starts_with(state_rel) && !Path::new(f).starts_with(super::STATE_DIR_NAME));
    files.sort();
    files.dedup();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_inserted_after_the_shebang_and_stale_lines_replaced() {
        let s = with_header("#!/bin/sh\n# def-hash: sha256:old\necho hi\n", "a", "s1-c1", "sha256:new");
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines[0], "#!/bin/sh");
        assert_eq!(lines[1], "# daihon-check: a/s1-c1");
        assert_eq!(lines[2], "# def-hash: sha256:new");
        assert_eq!(lines[3], "echo hi");
        assert!(with_header("echo x", "a", "b", "h").starts_with("#!/usr/bin/env bash\n"));
    }

    #[test]
    fn related_paths_come_from_inline_code() {
        assert_eq!(
            related_paths("`cargo test -p x` と `src/lib.rs` と `Cargo.toml` → `ok` と出る"),
            vec!["src/lib.rs", "Cargo.toml"]
        );
    }

    #[test]
    fn reason_and_excerpt() {
        assert_eq!(reason_line("a\nb\n\n").as_deref(), Some("b"));
        assert_eq!(reason_line("  \n"), None);
        let log = "OK: a\nng: README\nOK: b\nFAIL: second\nOK: end\n";
        assert_eq!(failure_reason_line(log).as_deref(), Some("ng: README"));
        assert_eq!(failure_reason_line("  not ok 3 - x\nok\n").as_deref(), Some("not ok 3 - x"));
        assert_eq!(failure_reason_line("Failure: x\nERROR\n").as_deref(), Some("ERROR"));
        assert_eq!(failure_reason_line("FAILED: x\n").as_deref(), Some("FAILED: x"));
        assert_eq!(failure_reason_line("NGINX up\nErrors: 0\nOK\n").as_deref(), Some("Errors: 0"));
        assert_eq!(
            failure_reason_line("OK: a\ngrep: docs/guide.md: No such file or directory\nOK: end\n").as_deref(),
            Some("grep: docs/guide.md: No such file or directory")
        );
        let only_ok = failure_reason_line("OK: a\n\npassed\nPASS: end\n").unwrap();
        assert!(only_ok.contains("失敗らしい行") && only_ok.contains("PASS: end"), "{only_ok}");
        assert_eq!(failure_reason_line(" \n"), None);
        assert_eq!(excerpt(""), None);
        let long = "x".repeat(LOG_LIMIT + 10);
        assert_eq!(excerpt(&long).unwrap().chars().count(), LOG_LIMIT + 1);
    }
}
