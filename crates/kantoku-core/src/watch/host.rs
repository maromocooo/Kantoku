//! Periodic watches hosted by the Kantoku daemon, so one `kantoku daemon`
//! process carries both autonomous plan runs and the watcher.
//!
//! Each hosted watch is a [`Watcher`] loop on its own thread holding the
//! target's scheduler lock (so a foreground `kantoku watch --interval` and
//! the daemon never schedule the same target twice). The list of hosted
//! watches is persisted in `<daemon state dir>/watches.json` and restored
//! when the daemon starts again (e.g. after a launchd restart).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    format_interval, AgentCliStrongModel, CoreWatchRunner, ScheduleOwner, StrongModel,
    TickOutcome, WatchRunner, WatchTarget, Watcher,
};
use crate::settings::WorkerSettings;
use crate::workers::{parse_agent_choice, AgentChoice, WorkerKind, CMD_PREFIX};

pub const WATCHES_FILE: &str = "watches.json";

/// A periodic watch registered with the daemon. (`watches.json` files
/// written by older versions may carry `daihon_bin` / `runner`; those keys are
/// ignored — every watch runs the daihon-core runner.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchSpec {
    pub root: PathBuf,
    #[serde(default)]
    pub scenario: Option<String>,
    pub interval_secs: u64,
    #[serde(default = "default_true")]
    pub skip_unchanged: bool,
    /// `--no-model`: call no model (older `watches.json` files lack it).
    #[serde(default)]
    pub no_model: bool,
    /// `--rehearse`: run a Yakusha rehearsal after the checks when a scenario's
    /// auto checks all passed (otherwise `.kantoku/rehearse.json` decides).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rehearse: bool,
}

fn default_true() -> bool {
    true
}

/// Environment variable choosing the strong model of the daihon-core runner:
/// `claude` (default), `codex`, `agy`, `none` (no tier 3), or
/// `cmd:<command line>` (an external command in place of a model; see
/// [`crate::workers::CommandWorkerRunner`]).
pub const STRONG_MODEL_ENV: &str = "KANTOKU_STRONG_MODEL";

/// The agent CLI named by [`STRONG_MODEL_ENV`] (`None` for `none`, `cmd:…`
/// or an unknown value).
pub fn strong_kind_from_env() -> Option<WorkerKind> {
    match strong_choice_from_env() {
        Ok(Some(AgentChoice::Cli(k))) => Some(k),
        _ => None,
    }
}

/// What [`STRONG_MODEL_ENV`] chooses: `Ok(None)` for `none` or an unknown
/// value (no strong model, as before); `Err` for a `cmd:` line that cannot be read.
pub fn strong_choice_from_env() -> Result<Option<AgentChoice>, String> {
    let raw = std::env::var(STRONG_MODEL_ENV).unwrap_or_default();
    if raw.trim().is_empty() {
        return Ok(Some(AgentChoice::Cli(WorkerKind::Claude)));
    }
    match parse_agent_choice(&raw) {
        Ok(c) => Ok(c),
        Err(e) if raw.trim().starts_with(CMD_PREFIX) => Err(format!("{STRONG_MODEL_ENV}: {e}")),
        Err(_) => Ok(None), // anything unknown: no strong model
    }
}

/// The strong model named by [`STRONG_MODEL_ENV`] (agent CLIs from `workers`,
/// or the `cmd:` command).
pub fn strong_model_from_env(workers: &WorkerSettings) -> Option<Arc<dyn StrongModel>> {
    let runner = strong_worker_from_env(workers)?;
    Some(Arc::new(AgentCliStrongModel::new(runner, agent_timeout(workers))) as Arc<dyn StrongModel>)
}

/// The same agent as a plain worker (Yakusha rehearsals and spike runs).
/// A `cmd:` line that cannot be read is reported on stderr and gives `None`.
pub fn strong_worker_from_env(workers: &WorkerSettings) -> Option<Arc<dyn crate::workers::WorkerRunner>> {
    match strong_choice_from_env() {
        Ok(choice) => choice?.runner(workers).ok(),
        Err(e) => {
            eprintln!("kantoku: {e}");
            None
        }
    }
}

/// Timeout for the agent runs (Yakusha, spikes, the developer of `fix`).
pub fn agent_timeout(workers: &WorkerSettings) -> Duration {
    Duration::from_secs(workers.timeout_secs.max(60))
}

/// The runner for `spec`: the daihon-core runner (honouring `no_model` and
/// `rehearse`, with the strong model from [`strong_model_from_env`]).
pub fn default_runner(spec: &WatchSpec, workers: &WorkerSettings) -> Arc<dyn WatchRunner> {
    core_runner(workers, spec.no_model, spec.rehearse)
}

/// The daihon-core runner as the CLI, the daemon and the app use it: the
/// strong model (and Yakusha) from [`STRONG_MODEL_ENV`] with the agent CLIs
/// of `workers`, unless `no_model`.
pub fn core_runner(workers: &WorkerSettings, no_model: bool, rehearse: bool) -> Arc<dyn WatchRunner> {
    let mut r = CoreWatchRunner::new().no_model(no_model);
    if !no_model {
        if let Some(m) = strong_model_from_env(workers) {
            r = r.with_strong(m);
        }
        if let Some(w) = strong_worker_from_env(workers) {
            r = r.with_rehearser(w, agent_timeout(workers));
        }
        if rehearse {
            r = r.auto_rehearse(Some(true));
        }
    }
    Arc::new(r)
}

impl WatchSpec {
    pub fn target(&self) -> WatchTarget {
        WatchTarget::new(&self.root, self.scenario.clone())
    }

    /// Identity of a hosted watch: repository + target key.
    pub fn id(&self) -> String {
        format!("{}#{}", self.root.display(), self.target().key())
    }

    pub fn label(&self) -> String {
        format!(
            "{}{}",
            self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            self.scenario.as_deref().map(|s| format!(" / {s}")).unwrap_or_default()
        )
    }
}

/// Live view of a hosted watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedWatchInfo {
    pub spec: WatchSpec,
    /// True while its loop thread runs.
    pub active: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub last_tick_at: Option<String>,
    #[serde(default)]
    pub last_outcome: Option<String>,
    #[serde(default)]
    pub next_run_at: Option<String>,
}

pub type RunnerFactory = Arc<dyn Fn(&WatchSpec) -> Arc<dyn WatchRunner> + Send + Sync>;
pub type TickHook = Arc<dyn Fn(&WatchSpec, &TickOutcome) + Send + Sync>;
pub type ProgressHook = Arc<dyn Fn(&WatchSpec, &str) + Send + Sync>;

struct Hosted {
    stop: Arc<AtomicBool>,
    info: Arc<Mutex<HostedWatchInfo>>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Persisted {
    #[serde(default)]
    watches: Vec<WatchSpec>,
}

pub struct WatchHost {
    persist_path: PathBuf,
    factory: RunnerFactory,
    on_tick: Option<TickHook>,
    on_progress: Option<ProgressHook>,
    shutdown: Arc<AtomicBool>,
    hosted: Mutex<BTreeMap<String, Hosted>>,
}

impl WatchHost {
    /// `daemon_state_dir` holds `watches.json`; `shutdown` ends every loop.
    pub fn new(daemon_state_dir: &Path, factory: RunnerFactory, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            persist_path: daemon_state_dir.join(WATCHES_FILE),
            factory,
            on_tick: None,
            on_progress: None,
            shutdown,
            hosted: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn with_tick_hook(mut self, hook: TickHook) -> Self {
        self.on_tick = Some(hook);
        self
    }

    pub fn with_progress_hook(mut self, hook: ProgressHook) -> Self {
        self.on_progress = Some(hook);
        self
    }

    fn persisted(&self) -> Vec<WatchSpec> {
        std::fs::read_to_string(&self.persist_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Persisted>(&raw).ok())
            .map(|p| p.watches)
            .unwrap_or_default()
    }

    fn save(&self, specs: Vec<WatchSpec>) -> Result<(), String> {
        super::write_json_atomic(&self.persist_path, &Persisted { watches: specs }).map_err(|e| e.to_string())
    }

    /// Start every persisted watch. Returns `(spec, error)` for the ones that
    /// could not start (they stay persisted and are listed as inactive).
    pub fn restore(&self) -> Vec<(WatchSpec, String)> {
        let mut failed = Vec::new();
        for spec in self.persisted() {
            if let Err(e) = self.start(spec.clone()) {
                self.record_inactive(spec.clone(), e.clone());
                failed.push((spec, e));
            }
        }
        failed
    }

    fn record_inactive(&self, spec: WatchSpec, error: String) {
        if let Ok(mut map) = self.hosted.lock() {
            map.insert(
                spec.id(),
                Hosted {
                    stop: Arc::new(AtomicBool::new(true)),
                    info: Arc::new(Mutex::new(HostedWatchInfo {
                        spec,
                        active: false,
                        error: Some(error),
                        last_tick_at: None,
                        last_outcome: None,
                        next_run_at: None,
                    })),
                    handle: None,
                },
            );
        }
    }

    /// Register (and persist) a periodic watch, starting its loop now.
    /// Re-adding an identical active watch is a no-op.
    pub fn add(&self, mut spec: WatchSpec) -> Result<HostedWatchInfo, String> {
        let root = crate::normalize_dir_path(&spec.root.to_string_lossy())
            .ok_or_else(|| format!("見張り対象のフォルダがありません: {}", spec.root.display()))?;
        spec.root = root;
        spec.interval_secs = spec.interval_secs.max(1);
        let info = self.start(spec.clone())?;
        let mut specs: Vec<WatchSpec> = self.persisted().into_iter().filter(|s| s.id() != spec.id()).collect();
        specs.push(spec);
        self.save(specs)?;
        Ok(info)
    }

    fn start(&self, spec: WatchSpec) -> Result<HostedWatchInfo, String> {
        let id = spec.id();
        let mut map = self.hosted.lock().map_err(|_| "watch host lock poisoned".to_string())?;
        if let Some(existing) = map.get(&id) {
            let info = existing.info.lock().map(|i| i.clone()).map_err(|_| "poisoned".to_string())?;
            if info.active {
                if info.spec == spec {
                    return Ok(info);
                }
                return Err(format!(
                    "この対象はすでにデーモンが {} ごとに見張っています。変えるには先に `kantoku watch --stop` してください",
                    format_interval(Duration::from_secs(info.spec.interval_secs))
                ));
            }
        }
        let runner = (self.factory)(&spec);
        let watcher = Watcher::new(spec.target(), runner).skip_unchanged(spec.skip_unchanged);
        let guard = watcher
            .acquire_schedule(ScheduleOwner::Daemon, Duration::from_secs(spec.interval_secs))
            .map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let info = Arc::new(Mutex::new(HostedWatchInfo {
            spec: spec.clone(),
            active: true,
            error: None,
            last_tick_at: None,
            last_outcome: None,
            // The first tick runs right away.
            next_run_at: guard.info().next_run_at.clone(),
        }));
        let handle = {
            let stop = stop.clone();
            let shutdown = self.shutdown.clone();
            let info = info.clone();
            let on_tick = self.on_tick.clone();
            let on_progress = self.on_progress.clone();
            let spec = spec.clone();
            std::thread::Builder::new()
                .name(format!("kantoku-watch {}", spec.label()))
                .spawn(move || {
                    let progress = |line: &str| {
                        if let Some(h) = &on_progress {
                            h(&spec, line);
                        }
                    };
                    let stop_fn = || stop.load(Ordering::SeqCst) || shutdown.load(Ordering::SeqCst);
                    watcher.run_scheduled(guard, &stop_fn, &progress, &mut |result| {
                        if let Ok(mut i) = info.lock() {
                            i.last_tick_at = Some(chrono::Utc::now().to_rfc3339());
                            i.next_run_at = Some(
                                (chrono::Utc::now() + chrono::Duration::seconds(spec.interval_secs as i64)).to_rfc3339(),
                            );
                            match result {
                                Ok(o) => {
                                    i.last_outcome = Some(o.summary_ja());
                                    i.error = None;
                                }
                                Err(e) => i.error = Some(e.to_string()),
                            }
                        }
                        if let (Some(h), Ok(o)) = (&on_tick, result) {
                            h(&spec, o);
                        }
                    });
                    if let Ok(mut i) = info.lock() {
                        i.active = false;
                        i.next_run_at = None;
                    }
                })
                .map_err(|e| format!("見張りスレッドを起動できません: {e}"))?
        };
        let snapshot = info.lock().map(|i| i.clone()).map_err(|_| "poisoned".to_string())?;
        map.insert(
            id,
            Hosted {
                stop,
                info,
                handle: Some(handle),
            },
        );
        Ok(snapshot)
    }

    /// Stop and forget the watch of `root` (+ `scenario`). The loop ends
    /// after its current run. Returns false when it was not hosted.
    pub fn remove(&self, root: &Path, scenario: Option<&str>) -> Result<bool, String> {
        let root = crate::normalize_dir_path(&root.to_string_lossy()).unwrap_or_else(|| root.to_path_buf());
        let probe = WatchSpec {
            root,
            scenario: scenario.map(str::to_string),
            interval_secs: 1,
            skip_unchanged: true,
            no_model: false,
            rehearse: false,
        };
        let id = probe.id();
        let removed = {
            let mut map = self.hosted.lock().map_err(|_| "watch host lock poisoned".to_string())?;
            map.remove(&id)
        };
        let removed = match removed {
            Some(mut h) => {
                h.stop.store(true, Ordering::SeqCst);
                // Give an idle loop a moment to end, so its scheduler lock
                // is released when we answer (a running watch finishes on
                // its own afterwards).
                if let Some(handle) = h.handle.take() {
                    let started = Instant::now();
                    while !handle.is_finished() && started.elapsed() < Duration::from_secs(3) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if handle.is_finished() {
                        let _ = handle.join();
                    }
                }
                true
            }
            None => false,
        };
        let before = self.persisted();
        let after: Vec<WatchSpec> = before.iter().filter(|s| s.id() != id).cloned().collect();
        let was_persisted = after.len() != before.len();
        if was_persisted {
            self.save(after)?;
        }
        Ok(removed || was_persisted)
    }

    pub fn list(&self) -> Vec<HostedWatchInfo> {
        self.hosted
            .lock()
            .map(|m| m.values().filter_map(|h| h.info.lock().ok().map(|i| i.clone())).collect())
            .unwrap_or_default()
    }

    /// Signal every loop to stop and wait (briefly) for them. Returns true
    /// when some loop was still busy (e.g. mid-run) after the grace period.
    pub fn shutdown(&self, grace: Duration) -> bool {
        self.shutdown.store(true, Ordering::SeqCst);
        let handles: Vec<JoinHandle<()>> = self
            .hosted
            .lock()
            .map(|mut m| {
                m.values_mut()
                    .filter_map(|h| {
                        h.stop.store(true, Ordering::SeqCst);
                        h.handle.take()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let started = Instant::now();
        while started.elapsed() < grace && handles.iter().any(|h| !h.is_finished()) {
            std::thread::sleep(Duration::from_millis(25));
        }
        let busy = handles.iter().any(|h| !h.is_finished());
        for h in handles.into_iter().filter(|h| h.is_finished()) {
            let _ = h.join();
        }
        busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{RunnerOutput, WatchRequest, WatchVerdict};
    use std::sync::atomic::AtomicUsize;

    struct Counting(AtomicUsize);

    impl WatchRunner for Counting {
        fn name(&self) -> &str {
            "counting"
        }
        fn run_once(&self, _req: &WatchRequest<'_>) -> RunnerOutput {
            self.0.fetch_add(1, Ordering::SeqCst);
            RunnerOutput::new(WatchVerdict::Passed, "ok")
        }
    }

    #[test]
    fn older_watches_json_with_the_v1_runner_still_loads() {
        let raw = r#"{"watches":[{"root":"/tmp/x","interval_secs":60,"daihon_bin":"/opt/daihon","runner":"daihon-cli"}]}"#;
        let p: Persisted = serde_json::from_str(raw).unwrap();
        assert_eq!(p.watches.len(), 1);
        assert_eq!(p.watches[0].interval_secs, 60);
        assert!(p.watches[0].skip_unchanged);
        let again = serde_json::to_string(&p).unwrap();
        assert!(!again.contains("daihon"), "{again}");
    }

    #[test]
    fn add_persist_restore_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let daemon_state = dir.path().join("state");
        let runner = Arc::new(Counting(AtomicUsize::new(0)));
        let factory: RunnerFactory = {
            let r = runner.clone();
            Arc::new(move |_| r.clone() as Arc<dyn WatchRunner>)
        };
        let ticks = Arc::new(AtomicUsize::new(0));
        let hook: TickHook = {
            let t = ticks.clone();
            Arc::new(move |_, _| {
                t.fetch_add(1, Ordering::SeqCst);
            })
        };
        let spec = WatchSpec {
            root: repo.clone(),
            scenario: None,
            interval_secs: 3600,
            skip_unchanged: true,
            no_model: false,
            rehearse: false,
        };

        let host = WatchHost::new(&daemon_state, factory.clone(), Arc::new(AtomicBool::new(false)))
            .with_tick_hook(hook);
        let info = host.add(spec.clone()).unwrap();
        assert!(info.active);
        assert!(host.add(spec.clone()).unwrap().active, "identical re-add is a no-op");
        let other_interval = WatchSpec {
            interval_secs: 60,
            ..spec.clone()
        };
        assert!(host.add(other_interval).is_err(), "changing the interval needs a stop first");
        let started = Instant::now();
        while ticks.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(runner.0.load(Ordering::SeqCst), 1, "first tick runs immediately");
        assert!(daemon_state.join(WATCHES_FILE).is_file());
        assert!(!host.shutdown(Duration::from_secs(2)), "idle loops stop promptly");

        // A new daemon restores the persisted watch.
        let host2 = WatchHost::new(&daemon_state, factory, Arc::new(AtomicBool::new(false)));
        assert!(host2.restore().is_empty());
        assert_eq!(host2.list().len(), 1);
        assert!(host2.remove(&repo, None).unwrap());
        assert!(!host2.remove(&repo, None).unwrap());
        assert!(host2.list().is_empty());
        host2.shutdown(Duration::from_secs(2));
        let persisted: Persisted =
            serde_json::from_str(&std::fs::read_to_string(daemon_state.join(WATCHES_FILE)).unwrap()).unwrap();
        assert!(persisted.watches.is_empty());
    }
}
