//! Headless watch ("見張り") framework: run the watch once or on an
//! interval, without the desktop app, a database or a registered project —
//! only the repository.
//!
//! The actual watch is behind [`WatchRunner`] (see [`runner`]); this module
//! owns everything around it:
//!
//! * one run per repository at a time (`watch.lock`, an OS file lock),
//! * skip when the code has not changed since the last completed run
//!   ([`fingerprint`]),
//! * one scheduler per target (`schedules/<key>.lock`), owned either by a
//!   foreground `kantoku watch --interval` or by the daemon ([`host`]),
//! * stop requests and a status view (`kantoku status`).
//!
//! State lives under `<repo>/.kantoku/` (the directory ignores itself in git):
//!
//! ```text
//! .kantoku/.gitignore              "*"
//! .kantoku/watch/state.json        last report / fingerprint per target
//! .kantoku/watch/watch.lock        held while a watch runs
//! .kantoku/watch/runs/*.json       recent reports (newest RUN_HISTORY kept)
//! .kantoku/watch/schedules/<key>.json / .lock / .stop
//! ```

pub mod fingerprint;
pub mod host;
pub mod inproc;
pub mod limits;
pub mod lint;
pub mod lock;
pub mod originals;
pub mod repair;
pub mod rerun_only;
pub mod runner;
pub mod snapshot;
pub mod strong;
pub mod verify;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub use fingerprint::Fingerprint;
pub use lock::FileLock;
pub use runner::{
    CheckOutcome, CheckResult, RehearsalNote, RepairOutcome, RewriteReason, RewritesExhausted, RunnerOutput, ScenarioNote, StuckHeld,
    ScriptRepair, UnmetDependency, VerifySummary,
    WatchRequest,
    WatchRunner, WatchVerdict,
};
pub use strong::{AgentCliStrongModel, MockStrongModel, StrongModel};
pub use verify::{CoreWatchRunner, CORE_RUNNER};

/// Name of the per-repository state directory.
pub const STATE_DIR_NAME: &str = ".kantoku";
/// How many past reports are kept under `watch/runs/`.
pub const RUN_HISTORY: usize = 50;
const STATE_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("見張り対象のフォルダがありません: {0}")]
    MissingRoot(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("この対象（{key}）の定期見張りはすでに動いています{}", pid.map(|p| format!("（pid {p}）")).unwrap_or_default())]
    AlreadyScheduled { key: String, pid: Option<u32> },
    #[error("インターバルを解釈できません: {0}（例: 30s, 15m, 1h）")]
    BadInterval(String),
    #[error("インターバルが短すぎます: {0}（{MIN_INTERVAL_SECS} 秒以上。例: 1m, 15m, 1h）")]
    IntervalTooShort(String),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> WatchError + '_ {
    move |source| WatchError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What to watch: a repository and optionally one scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchTarget {
    pub root: PathBuf,
    #[serde(default)]
    pub scenario: Option<String>,
}

impl WatchTarget {
    pub fn new(root: impl Into<PathBuf>, scenario: Option<String>) -> Self {
        Self {
            root: root.into(),
            scenario: scenario.filter(|s| !s.trim().is_empty()),
        }
    }

    /// Key used for per-target state and schedule files (`all` or the
    /// scenario id made file-safe).
    pub fn key(&self) -> String {
        match &self.scenario {
            None => "all".into(),
            Some(id) => id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
                .collect(),
        }
    }
}

/// `<root>/.kantoku`.
pub fn state_dir_for(root: &Path) -> PathBuf {
    root.join(STATE_DIR_NAME)
}

/// Shortest interval accepted for a periodic watch (`--interval 1m`).
pub const MIN_INTERVAL_SECS: u64 = 60;

/// Parse an interval for a periodic watch: like [`parse_interval`], and at
/// least [`MIN_INTERVAL_SECS`].
pub fn parse_watch_interval(raw: &str) -> Result<Duration, WatchError> {
    let d = parse_interval(raw)?;
    if d.as_secs() < MIN_INTERVAL_SECS {
        return Err(WatchError::IntervalTooShort(raw.to_string()));
    }
    Ok(d)
}

/// Parse `30s`, `15m`, `1h` or bare seconds (ported from Daihon).
pub fn parse_interval(raw: &str) -> Result<Duration, WatchError> {
    let s = raw.trim().to_ascii_lowercase();
    let (num, mult) = if let Some(v) = s.strip_suffix('s') {
        (v, 1u64)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60)
    } else if let Some(v) = s.strip_suffix('h') {
        (v, 3600)
    } else {
        (s.as_str(), 1)
    };
    match num.trim().parse::<u64>() {
        Ok(n) if n > 0 => Ok(Duration::from_secs(n.saturating_mul(mult))),
        _ => Err(WatchError::BadInterval(raw.to_string())),
    }
}

/// Human form of an interval (`15m`, `90s`, `2h`).
pub fn format_interval(d: Duration) -> String {
    let s = d.as_secs();
    if s.is_multiple_of(3600) && s >= 3600 {
        format!("{}h", s / 3600)
    } else if s.is_multiple_of(60) && s >= 60 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

// ---------------------------------------------------------------------------
// Reports and persisted state
// ---------------------------------------------------------------------------

/// Who started a watch run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTrigger {
    /// `kantoku watch --once` (or another one-off call).
    #[default]
    Once,
    /// A foreground `kantoku watch --interval` loop.
    Foreground,
    /// The Kantoku daemon's periodic watch.
    Daemon,
    /// Kantoku's own process: the desktop app's "run the watch now", the
    /// automatic watch of edited scenarios, and the watch after a plan run
    /// ([`inproc`]).
    App,
}

impl RunTrigger {
    pub fn label_ja(self) -> &'static str {
        match self {
            RunTrigger::Once => "1 回の実行",
            RunTrigger::Foreground => "フォアグラウンドの定期見張り",
            RunTrigger::Daemon => "デーモン",
            RunTrigger::App => "アプリ",
        }
    }
}

impl From<ScheduleOwner> for RunTrigger {
    fn from(o: ScheduleOwner) -> Self {
        match o {
            ScheduleOwner::Foreground => RunTrigger::Foreground,
            ScheduleOwner::Daemon => RunTrigger::Daemon,
        }
    }
}

/// One completed (or attempted) watch run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchReport {
    pub runner: String,
    #[serde(default)]
    pub scenario: Option<String>,
    pub verdict: WatchVerdict,
    pub summary: String,
    #[serde(default)]
    pub details: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub started_at: String,
    pub finished_at: String,
    /// Fingerprint of the code the run looked at.
    pub fingerprint: String,
    /// Who started the run.
    #[serde(default)]
    pub trigger: RunTrigger,
    /// Per-check results (daihon-core runner).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<VerifySummary>,
    /// Set when the working folder changed while the watch ran: one line
    /// saying so, that the result is about the contents at the start (the
    /// copy, [`snapshot`]) and that the next watch checks again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_during: Option<String>,
}

/// The line of [`WatchReport::changed_during`] when the watch checked a copy.
pub const CHANGED_DURING_LINE: &str = "見張りの最中に作業中のフォルダが変わりました。結果は始めた時点の中身（写し）を確かめたものです。最中に変わった分は次の見張りで確かめ直します";
/// The same, when the watch worked in the working folder (no copy).
pub const CHANGED_DURING_IN_PLACE_LINE: &str = "見張りの最中に作業中のフォルダが変わりました（写しを使わなかったため、結果は最中の中身を確かめたものかもしれません）。次の見張りで確かめ直します";

/// Result of one [`Watcher::tick`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum TickOutcome {
    Ran { report: WatchReport },
    /// The code is unchanged since the last completed run of this target.
    SkippedUnchanged {
        fingerprint: String,
        #[serde(default)]
        last_run_at: Option<String>,
    },
    /// Another process is running a watch on this repository right now.
    SkippedLocked {
        #[serde(default)]
        holder_pid: Option<u32>,
    },
}

impl TickOutcome {
    pub fn summary_ja(&self) -> String {
        match self {
            TickOutcome::Ran { report } => format!("{}: {}", report.verdict.label_ja(), report.summary),
            TickOutcome::SkippedUnchanged { .. } => "前回の見張りからコードが変わっていないため飛ばしました".into(),
            TickOutcome::SkippedLocked { holder_pid } => format!(
                "別の見張りが実行中のため飛ばしました{}",
                holder_pid.map(|p| format!("（pid {p}）")).unwrap_or_default()
            ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetState {
    #[serde(default)]
    pub scenario: Option<String>,
    #[serde(default)]
    pub last_report: Option<WatchReport>,
    /// Fingerprint of the last *completed* run (passed or failed).
    #[serde(default)]
    pub last_fingerprint: Option<String>,
    #[serde(default)]
    pub last_skipped_at: Option<String>,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub skips: u64,
    /// Last time the watch of this target was carried out — a full run or a
    /// skip because the code was unchanged — and by whom.
    #[serde(default)]
    pub last_tick_at: Option<String>,
    #[serde(default)]
    pub last_tick_by: Option<RunTrigger>,
    #[serde(default)]
    pub last_tick_outcome: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchState {
    pub version: u32,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetState>,
}

impl Default for WatchState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            targets: BTreeMap::new(),
        }
    }
}

fn watch_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("watch")
}

fn state_file(state_dir: &Path) -> PathBuf {
    watch_dir(state_dir).join("state.json")
}

fn run_lock_file(state_dir: &Path) -> PathBuf {
    watch_dir(state_dir).join("watch.lock")
}

fn schedules_dir(state_dir: &Path) -> PathBuf {
    watch_dir(state_dir).join("schedules")
}

pub fn load_state(state_dir: &Path) -> WatchState {
    std::fs::read_to_string(state_file(state_dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), WatchError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let body = serde_json::to_string_pretty(value).unwrap_or_default();
    std::fs::write(&tmp, body + "\n").map_err(io_err(&tmp))?;
    std::fs::rename(&tmp, path).map_err(io_err(path))
}

/// Create `<root>/.kantoku/` with a self-ignoring `.gitignore`.
pub fn ensure_state_dir(state_dir: &Path) -> Result<(), WatchError> {
    std::fs::create_dir_all(watch_dir(state_dir)).map_err(io_err(state_dir))?;
    let gi = state_dir.join(".gitignore");
    if !gi.exists() {
        std::fs::write(&gi, "# Kantoku watch state (machine-local)\n*\n").map_err(io_err(&gi))?;
    }
    Ok(())
}

fn record_history(state_dir: &Path, key: &str, report: &WatchReport) {
    let dir = watch_dir(state_dir).join("runs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let _ = write_json_atomic(&dir.join(format!("{stamp}-{key}.json")), report);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut files: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        let excess = files.len().saturating_sub(RUN_HISTORY);
        for p in files.into_iter().take(excess) {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ---------------------------------------------------------------------------
// Schedules (who runs the periodic loop of a target)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleOwner {
    /// A foreground `kantoku watch --interval` process.
    Foreground,
    /// The Kantoku daemon.
    Daemon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleInfo {
    pub owner: ScheduleOwner,
    pub pid: u32,
    pub interval_secs: u64,
    #[serde(default)]
    pub scenario: Option<String>,
    pub started_at: String,
    #[serde(default)]
    pub last_tick_at: Option<String>,
    #[serde(default)]
    pub last_outcome: Option<String>,
    #[serde(default)]
    pub next_run_at: Option<String>,
}

fn schedule_paths(state_dir: &Path, key: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = schedules_dir(state_dir);
    (
        dir.join(format!("{key}.json")),
        dir.join(format!("{key}.lock")),
        dir.join(format!("{key}.stop")),
    )
}

/// Holds the scheduler lock of one target for as long as it lives.
pub struct ScheduleGuard {
    _lock: FileLock,
    info_path: PathBuf,
    stop_path: PathBuf,
    info: ScheduleInfo,
}

impl ScheduleGuard {
    pub fn info(&self) -> &ScheduleInfo {
        &self.info
    }

    fn save(&self) {
        let _ = write_json_atomic(&self.info_path, &self.info);
    }

    /// True (once) when `kantoku watch --stop` asked this loop to end.
    fn stop_requested(&self) -> bool {
        if self.stop_path.exists() {
            let _ = std::fs::remove_file(&self.stop_path);
            return true;
        }
        false
    }
}

impl Drop for ScheduleGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.info_path);
    }
}

/// Ask whoever runs the periodic loop of `target` to stop (foreground
/// loops poll the stop file; the daemon is asked over its socket by the
/// caller). Returns true when a scheduler was running.
pub fn request_stop(target: &WatchTarget) -> Result<bool, WatchError> {
    let state_dir = state_dir_for(&target.root);
    let (_, lock_path, stop_path) = schedule_paths(&state_dir, &target.key());
    if lock::holder(&lock_path).is_none() {
        return Ok(false);
    }
    std::fs::write(&stop_path, now_rfc3339()).map_err(io_err(&stop_path))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------

/// Runs the watch of one [`WatchTarget`] once ([`Self::tick`]) or on an
/// interval ([`Self::run_scheduled`]).
pub struct Watcher {
    target: WatchTarget,
    state_dir: PathBuf,
    runner: Arc<dyn WatchRunner>,
    skip_unchanged: bool,
    ignore_dependencies: bool,
}

impl Watcher {
    pub fn new(target: WatchTarget, runner: Arc<dyn WatchRunner>) -> Self {
        let state_dir = state_dir_for(&target.root);
        Self {
            target,
            state_dir,
            runner,
            skip_unchanged: true,
            ignore_dependencies: false,
        }
    }

    /// Verify scenarios whose dependencies are not met too (default off).
    pub fn ignore_dependencies(mut self, on: bool) -> Self {
        self.ignore_dependencies = on;
        self
    }

    /// Run even when the code is unchanged since the last completed run.
    pub fn skip_unchanged(mut self, on: bool) -> Self {
        self.skip_unchanged = on;
        self
    }

    pub fn target(&self) -> &WatchTarget {
        &self.target
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// One watch: take the repository lock, skip if unchanged, otherwise run
    /// the runner and record the report.
    pub fn tick(&self, progress: &(dyn Fn(&str) + Sync)) -> Result<TickOutcome, WatchError> {
        self.tick_as(RunTrigger::Once, progress)
    }

    /// [`Self::tick`], recording who started it.
    pub fn tick_as(&self, trigger: RunTrigger, progress: &(dyn Fn(&str) + Sync)) -> Result<TickOutcome, WatchError> {
        if !self.target.root.is_dir() {
            return Err(WatchError::MissingRoot(self.target.root.clone()));
        }
        ensure_state_dir(&self.state_dir)?;
        let lock_path = run_lock_file(&self.state_dir);
        let Some(_lock) = FileLock::try_acquire(&lock_path).map_err(io_err(&lock_path))? else {
            return Ok(TickOutcome::SkippedLocked {
                holder_pid: lock::holder(&lock_path).flatten(),
            });
        };
        let key = self.target.key();
        let mut state = load_state(&self.state_dir);
        let fp = fingerprint::compute(&self.target.root, Some(&self.state_dir));
        let entry = state.targets.entry(key.clone()).or_default();
        entry.scenario = self.target.scenario.clone();
        if self.skip_unchanged && entry.last_fingerprint.as_deref() == Some(fp.value.as_str()) {
            let now = now_rfc3339();
            entry.last_skipped_at = Some(now.clone());
            entry.last_tick_at = Some(now);
            entry.last_tick_by = Some(trigger);
            entry.last_tick_outcome = Some("skipped_unchanged".into());
            entry.skips += 1;
            let last_run_at = entry.last_report.as_ref().map(|r| r.finished_at.clone());
            write_json_atomic(&state_file(&self.state_dir), &state)?;
            return Ok(TickOutcome::SkippedUnchanged {
                fingerprint: fp.value,
                last_run_at,
            });
        }

        let started_at = now_rfc3339();
        let out = self.runner.run_once(&WatchRequest {
            root: &self.target.root,
            scenario: self.target.scenario.as_deref(),
            state_dir: &self.state_dir,
            progress,
            ignore_dependencies: self.ignore_dependencies,
        });
        // Changed while the watch ran (code, script content, notes…; not the
        // state Kantoku writes)? The start fingerprint is kept below, so the
        // next watch does not skip what changed.
        let fp_end = fingerprint::compute(&self.target.root, Some(&self.state_dir));
        let changed_during = (fp_end.value != fp.value).then(|| {
            let line = if out.verify.as_ref().is_some_and(|v| v.snapshot) {
                CHANGED_DURING_LINE
            } else {
                CHANGED_DURING_IN_PLACE_LINE
            };
            progress(line);
            line.to_string()
        });
        let report = WatchReport {
            changed_during,
            runner: self.runner.name().to_string(),
            scenario: self.target.scenario.clone(),
            verdict: out.verdict,
            summary: out.summary,
            details: out.details,
            exit_code: out.exit_code,
            started_at,
            finished_at: now_rfc3339(),
            fingerprint: fp.value.clone(),
            trigger,
            verify: out.verify,
        };
        // Re-read: another target's run may have written meanwhile (we hold
        // the repository lock, so only stale reads before it are possible).
        let mut state = load_state(&self.state_dir);
        let entry = state.targets.entry(key.clone()).or_default();
        entry.scenario = self.target.scenario.clone();
        entry.runs += 1;
        entry.last_tick_at = Some(report.finished_at.clone());
        entry.last_tick_by = Some(trigger);
        entry.last_tick_outcome = Some("ran".into());
        // 名指ししたシナリオを依存のせいで 1 つも確かめなかったときは、確かめたことにしない
        // （次の見張り・依存を無視した見張りを「変わっていない」で飛ばさない）。
        let examined_nothing =
            report.scenario.is_some() && report.verify.as_ref().is_some_and(|v| v.skipped_for_dependencies());
        if report.verdict.completed() && !examined_nothing {
            entry.last_fingerprint = Some(fp.value);
        }
        entry.last_report = Some(report.clone());
        write_json_atomic(&state_file(&self.state_dir), &state)?;
        record_history(&self.state_dir, &key, &report);
        Ok(TickOutcome::Ran { report })
    }

    /// Take the scheduler lock of this target (fails if a foreground loop or
    /// the daemon already schedules it).
    pub fn acquire_schedule(&self, owner: ScheduleOwner, interval: Duration) -> Result<ScheduleGuard, WatchError> {
        if !self.target.root.is_dir() {
            return Err(WatchError::MissingRoot(self.target.root.clone()));
        }
        ensure_state_dir(&self.state_dir)?;
        let key = self.target.key();
        let (info_path, lock_path, stop_path) = schedule_paths(&self.state_dir, &key);
        let Some(lock) = FileLock::try_acquire(&lock_path).map_err(io_err(&lock_path))? else {
            return Err(WatchError::AlreadyScheduled {
                key,
                pid: lock::holder(&lock_path).flatten(),
            });
        };
        let _ = std::fs::remove_file(&stop_path);
        let guard = ScheduleGuard {
            _lock: lock,
            info_path,
            stop_path,
            info: ScheduleInfo {
                owner,
                pid: std::process::id(),
                interval_secs: interval.as_secs().max(1),
                scenario: self.target.scenario.clone(),
                started_at: now_rfc3339(),
                last_tick_at: None,
                last_outcome: None,
                // The first tick runs right away.
                next_run_at: Some(now_rfc3339()),
            },
        };
        guard.save();
        Ok(guard)
    }

    /// Tick now and then every `interval` until `stop()` returns true or a
    /// stop request arrives. Ticks that fail (e.g. the repository vanished)
    /// are reported through `on_tick` and the loop keeps going.
    pub fn run_scheduled(
        &self,
        mut guard: ScheduleGuard,
        stop: &dyn Fn() -> bool,
        progress: &(dyn Fn(&str) + Sync),
        on_tick: &mut dyn FnMut(&Result<TickOutcome, WatchError>),
    ) {
        let interval = Duration::from_secs(guard.info.interval_secs.max(1));
        let should_stop = |g: &ScheduleGuard| stop() || g.stop_requested();
        let trigger = RunTrigger::from(guard.info.owner);
        loop {
            if should_stop(&guard) {
                break;
            }
            // Fixed rate: the next tick is due one interval after this one
            // started (immediately if this one took longer).
            let tick_started = Instant::now();
            let next = chrono::Utc::now() + chrono::Duration::from_std(interval).unwrap_or_default();
            guard.info.next_run_at = Some(next.to_rfc3339());
            guard.save();
            let result = self.tick_as(trigger, progress);
            guard.info.last_tick_at = Some(now_rfc3339());
            guard.info.last_outcome = Some(match &result {
                Ok(o) => o.summary_ja(),
                Err(e) => format!("エラー: {e}"),
            });
            guard.save();
            on_tick(&result);
            while tick_started.elapsed() < interval {
                if should_stop(&guard) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200).min(interval));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub key: String,
    #[serde(default)]
    pub scenario: Option<String>,
    #[serde(default)]
    pub last_report: Option<WatchReport>,
    #[serde(default)]
    pub last_skipped_at: Option<String>,
    pub runs: u64,
    pub skips: u64,
    /// `Some(true)` when the code changed since the last completed run
    /// (so the next tick will run), `None` when there was no completed run.
    #[serde(default)]
    pub changed_since_last_run: Option<bool>,
    /// The live scheduler of this target, if one runs.
    #[serde(default)]
    pub schedule: Option<ScheduleInfo>,
    /// Last time the watch was carried out (a run or an unchanged-skip).
    #[serde(default)]
    pub last_tick_at: Option<String>,
    #[serde(default)]
    pub last_tick_by: Option<RunTrigger>,
    #[serde(default)]
    pub last_tick_outcome: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchStatus {
    pub root: String,
    pub state_dir: String,
    /// False until the first `kantoku watch` on this repository.
    pub initialized: bool,
    /// PID of the process running a watch right now (`Some(None)` when the
    /// lock is held but the PID is unknown).
    #[serde(default)]
    pub running_now: Option<Option<u32>>,
    pub current_fingerprint: String,
    pub targets: Vec<TargetStatus>,
}

/// Read-only view of the watch state of `root` (never takes locks for long
/// and never runs a watch).
pub fn status(root: &Path) -> WatchStatus {
    let state_dir = state_dir_for(root);
    let state = load_state(&state_dir);
    let fp = fingerprint::compute(root, Some(&state_dir)).value;
    let mut keys: Vec<String> = state.targets.keys().cloned().collect();
    // Targets that are scheduled but never ran yet.
    if let Ok(rd) = std::fs::read_dir(schedules_dir(&state_dir)) {
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "lock") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if !keys.iter().any(|k| k == stem) {
                        keys.push(stem.to_string());
                    }
                }
            }
        }
    }
    keys.sort();
    let targets = keys
        .into_iter()
        .map(|key| {
            let t = state.targets.get(&key).cloned().unwrap_or_default();
            let (info_path, lock_path, _) = schedule_paths(&state_dir, &key);
            let schedule = lock::holder(&lock_path).and_then(|_| {
                std::fs::read_to_string(&info_path)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<ScheduleInfo>(&raw).ok())
            });
            TargetStatus {
                changed_since_last_run: t.last_fingerprint.as_ref().map(|f| f != &fp),
                scenario: t.scenario.clone().or_else(|| schedule.as_ref().and_then(|s| s.scenario.clone())),
                key,
                last_report: t.last_report,
                last_skipped_at: t.last_skipped_at,
                runs: t.runs,
                skips: t.skips,
                schedule,
                last_tick_at: t.last_tick_at,
                last_tick_by: t.last_tick_by,
                last_tick_outcome: t.last_tick_outcome,
            }
        })
        .collect();
    WatchStatus {
        root: root.to_string_lossy().into_owned(),
        initialized: watch_dir(&state_dir).is_dir(),
        state_dir: state_dir.to_string_lossy().into_owned(),
        running_now: lock::holder(&run_lock_file(&state_dir)),
        current_fingerprint: fp,
        targets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting {
        calls: AtomicUsize,
        verdict: WatchVerdict,
    }

    impl WatchRunner for Counting {
        fn name(&self) -> &str {
            "counting"
        }
        fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (req.progress)("running");
            RunnerOutput::new(self.verdict, "ok")
        }
    }

    fn counting(verdict: WatchVerdict) -> Arc<Counting> {
        Arc::new(Counting {
            calls: AtomicUsize::new(0),
            verdict,
        })
    }

    #[test]
    fn parses_and_formats_intervals() {
        assert_eq!(parse_interval("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_interval("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_interval("45").unwrap(), Duration::from_secs(45));
        assert!(parse_interval("0s").is_err());
        assert!(parse_interval("soon").is_err());
        assert_eq!(format_interval(Duration::from_secs(900)), "15m");
        assert_eq!(format_interval(Duration::from_secs(90)), "90s");
    }

    #[test]
    fn target_key_is_file_safe() {
        assert_eq!(WatchTarget::new("/r", None).key(), "all");
        assert_eq!(WatchTarget::new("/r", Some("p0/hello world".into())).key(), "p0_hello_world");
        assert_eq!(WatchTarget::new("/r", Some(" ".into())).scenario, None);
    }

    #[test]
    fn tick_runs_then_skips_unchanged_then_runs_after_an_edit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        fingerprint::tests::git_init(&root);
        std::fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        let runner = counting(WatchVerdict::Passed);
        let w = Watcher::new(WatchTarget::new(&root, None), runner.clone());

        let first = w.tick(&|_| {}).unwrap();
        assert!(matches!(&first, TickOutcome::Ran { report } if report.verdict == WatchVerdict::Passed));
        assert_eq!(std::fs::read_to_string(root.join(".kantoku/.gitignore")).unwrap().lines().last(), Some("*"));

        let second = w.tick(&|_| {}).unwrap();
        assert!(matches!(second, TickOutcome::SkippedUnchanged { .. }), "{second:?}");
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        std::fs::write(root.join("main.rs"), "fn main() { println!(\"x\"); }").unwrap();
        let third = w.tick(&|_| {}).unwrap();
        assert!(matches!(third, TickOutcome::Ran { .. }));
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2);

        let st = status(&root);
        assert!(st.initialized);
        assert_eq!(st.targets.len(), 1);
        assert_eq!(st.targets[0].runs, 2);
        assert_eq!(st.targets[0].skips, 1);
        assert_eq!(st.targets[0].changed_since_last_run, Some(false));
        assert_eq!(st.running_now, None);
    }

    #[test]
    fn not_connected_never_records_a_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let runner = counting(WatchVerdict::NotConnected);
        let w = Watcher::new(WatchTarget::new(dir.path(), None), runner.clone());
        w.tick(&|_| {}).unwrap();
        w.tick(&|_| {}).unwrap();
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2, "retried, not skipped");
        assert_eq!(load_state(&state_dir_for(dir.path())).targets["all"].last_fingerprint, None);
    }

    #[test]
    fn a_held_repository_lock_skips_the_tick() {
        let dir = tempfile::tempdir().unwrap();
        let runner = counting(WatchVerdict::Passed);
        let w = Watcher::new(WatchTarget::new(dir.path(), None), runner.clone());
        ensure_state_dir(w.state_dir()).unwrap();
        let _held = FileLock::try_acquire(&run_lock_file(w.state_dir())).unwrap().unwrap();
        let out = w.tick(&|_| {}).unwrap();
        assert_eq!(
            out,
            TickOutcome::SkippedLocked {
                holder_pid: Some(std::process::id())
            }
        );
        assert_eq!(runner.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn one_scheduler_per_target_and_stop_requests_end_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let runner = counting(WatchVerdict::Passed);
        let target = WatchTarget::new(dir.path(), None);
        let w = Watcher::new(target.clone(), runner.clone()).skip_unchanged(false);
        let guard = w.acquire_schedule(ScheduleOwner::Foreground, Duration::from_secs(1)).unwrap();
        assert!(matches!(
            w.acquire_schedule(ScheduleOwner::Daemon, Duration::from_secs(1)),
            Err(WatchError::AlreadyScheduled { .. })
        ));
        let st = status(dir.path());
        assert_eq!(st.targets[0].schedule.as_ref().map(|s| s.owner), Some(ScheduleOwner::Foreground));

        let handle = {
            let target = target.clone();
            std::thread::spawn(move || {
                // Ask to stop once the first tick has happened.
                let started = Instant::now();
                while load_state(&state_dir_for(&target.root)).targets.is_empty()
                    && started.elapsed() < Duration::from_secs(5)
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert!(request_stop(&target).unwrap());
            })
        };
        let mut ticks = 0;
        w.run_scheduled(guard, &|| false, &|_| {}, &mut |_| ticks += 1);
        handle.join().unwrap();
        assert!(ticks >= 1);
        assert!(!request_stop(&target).unwrap(), "no scheduler left");
        assert!(status(dir.path()).targets[0].schedule.is_none());
    }
}
