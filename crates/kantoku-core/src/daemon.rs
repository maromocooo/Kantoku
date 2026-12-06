//! The one Kantoku background daemon and macOS `launchd` service management.
//!
//! There is a single implementation ([`serve`]) behind every entry point:
//! the headless CLI (`kantoku daemon run|start`), the desktop app binary
//! (`kantoku-app --daemon`, used when `execution_mode = "daemon"`) and the
//! `launchd` agent. Autonomous plan loops run inside the daemon process and
//! talk to clients over a private Unix domain socket
//! (`<state_dir>/kantokud.sock`). Closing or crashing the desktop app does
//! not interrupt running workers; reopening the app reads the latest
//! persisted SQLite state and reconnects to live daemon events.
//!
//! Every path the service manager touches can be redirected for tests and
//! sandboxes: `KANTOKU_LAUNCH_AGENTS_DIR` (plist directory),
//! `KANTOKU_LAUNCHCTL` (`launchctl` executable; `none` disables it) and
//! `KANTOKU_LAUNCHD_LABEL`. See [`LaunchdConfig`].

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::active_agents::{ActiveAgent, ActiveAgentRegistry};
use crate::app_state::{AppState, RunStarted};
use crate::memory::MemoryStore;
use crate::orchestrator::{InvestigationRequest, OrchestratorEvent, ProgressSink};
use crate::process;
use crate::runtime_log::RuntimeLogBuffer;
use crate::settings::ExecutionMode;
use crate::watch::host::{HostedWatchInfo, RunnerFactory, WatchHost, WatchSpec};
use crate::watch::TickOutcome;

pub const LAUNCHD_LABEL: &str = "com.kantoku.daemon";
pub const SOCKET_NAME: &str = "kantokud.sock";
pub const PID_NAME: &str = "kantokud.pid";
pub const LOG_NAME: &str = "kantokud.log";
const EVENT_BUFFER_CAPACITY: usize = 500;
const RPC_TIMEOUT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// Public DTOs & paths
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub execution_mode: ExecutionMode,
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub socket_path: String,
    pub plist_path: Option<String>,
    pub log_path: String,
    pub binary_path: Option<String>,
    pub running_plans: Vec<String>,
    pub last_error: Option<String>,
    /// True when the running daemon was launched from an older binary than the
    /// current desktop app (e.g. after rebuilding `Kantoku.app`).
    #[serde(default)]
    pub stale_binary: bool,
    /// Executable the running daemon was launched from (desktop app or CLI).
    #[serde(default)]
    pub daemon_binary_path: Option<String>,
    /// Periodic watches hosted by the running daemon.
    #[serde(default)]
    pub watches: Vec<HostedWatchInfo>,
    /// The automatic fix loop (daemon-auto-fix): limits, today's runs, stops
    /// and the enabled repositories. Read from the daemon when it runs,
    /// otherwise from the files in the state dir.
    #[serde(default)]
    pub auto_fix: Option<crate::auto_fix::AutoFixStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequencedEvent {
    pub id: u64,
    pub event: OrchestratorEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum DaemonRequest {
    Ping,
    Status,
    StartPlan { plan_id: String },
    StartInvestigation { request: InvestigationRequest },
    PollEvents { after_id: u64 },
    ListActiveAgents,
    NotifyPartDecision { plan_id: String, part_key: String },
    /// Host a periodic watch in this daemon (see [`crate::watch::host`]).
    WatchAdd { spec: WatchSpec },
    /// Stop hosting the periodic watch of `root` (+ `scenario`).
    WatchRemove {
        root: String,
        #[serde(default)]
        scenario: Option<String>,
    },
    WatchList,
    /// The automatic fix loop's status (see [`crate::auto_fix`]).
    AutoFixStatus,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong {
        pid: u32,
        version: String,
        db_path: String,
        running_plans: Vec<String>,
        #[serde(default)]
        binary_mtime_secs: Option<u64>,
        #[serde(default)]
        binary_path: Option<String>,
    },
    Status {
        pid: u32,
        running_plans: Vec<String>,
        last_event_id: u64,
    },
    Started(RunStarted),
    Events {
        pid: u32,
        events: Vec<SequencedEvent>,
        running_plans: Vec<String>,
        #[serde(default)]
        active_agents: Vec<ActiveAgent>,
    },
    ActiveAgents {
        agents: Vec<ActiveAgent>,
    },
    Watches {
        watches: Vec<HostedWatchInfo>,
    },
    WatchAdded {
        watch: HostedWatchInfo,
    },
    WatchRemoved {
        removed: bool,
    },
    AutoFix {
        status: crate::auto_fix::AutoFixStatus,
    },
    Ack,
    Error {
        message: String,
    },
}

pub fn socket_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SOCKET_NAME)
}

pub fn pid_path(state_dir: &Path) -> PathBuf {
    state_dir.join(PID_NAME)
}

pub fn log_path(state_dir: &Path) -> PathBuf {
    state_dir.join(LOG_NAME)
}

/// Modification timestamp (Unix seconds) of the current executable, captured at
/// process startup so a desktop app can detect when a running daemon came from
/// an older build.
pub fn current_binary_mtime_secs() -> Option<u64> {
    let exe = std::env::current_exe().ok()?;
    let mtime = std::fs::metadata(exe).ok()?.modified().ok()?;
    mtime.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

pub fn is_daemon_binary_stale(daemon_mtime: Option<u64>, app_mtime: Option<u64>) -> bool {
    match (daemon_mtime, app_mtime) {
        (Some(d), Some(a)) => d != a,
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Environment variable overriding the directory holding the `launchd` plist.
pub const LAUNCH_AGENTS_DIR_ENV: &str = "KANTOKU_LAUNCH_AGENTS_DIR";
/// Environment variable overriding the `launchctl` executable (`none` or an
/// empty value disables every `launchctl` call).
pub const LAUNCHCTL_ENV: &str = "KANTOKU_LAUNCHCTL";
/// Environment variable overriding the `launchd` label.
pub const LAUNCHD_LABEL_ENV: &str = "KANTOKU_LAUNCHD_LABEL";
/// Environment variable overriding the daemon state directory.
pub const STATE_DIR_ENV: &str = "KANTOKU_STATE_DIR";
/// Environment variable overriding the SQLite database path.
pub const DB_PATH_ENV: &str = "KANTOKU_DB_PATH";

/// Where and how the macOS `launchd` user agent is managed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchdConfig {
    pub label: String,
    /// The user agent plist (`None` where `launchd` is not available).
    pub plist_path: Option<PathBuf>,
    /// `launchctl` executable; `None` disables every `launchctl` call.
    pub launchctl: Option<PathBuf>,
}

impl LaunchdConfig {
    /// `~/Library/LaunchAgents/com.kantoku.daemon.plist` and the system
    /// `launchctl`, each overridable through [`LAUNCH_AGENTS_DIR_ENV`],
    /// [`LAUNCHCTL_ENV`] and [`LAUNCHD_LABEL_ENV`].
    pub fn from_env() -> Self {
        let label = std::env::var(LAUNCHD_LABEL_ENV)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| LAUNCHD_LABEL.to_string());
        let dir = std::env::var_os(LAUNCH_AGENTS_DIR_ENV)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(default_launch_agents_dir);
        let launchctl = match std::env::var(LAUNCHCTL_ENV) {
            Ok(v) if v.trim().is_empty() || v.trim().eq_ignore_ascii_case("none") => None,
            Ok(v) => Some(PathBuf::from(v)),
            Err(_) => cfg!(target_os = "macos").then(|| PathBuf::from("launchctl")),
        };
        Self {
            plist_path: dir.map(|d| d.join(format!("{label}.plist"))),
            label,
            launchctl,
        }
    }

    /// The installed plist, but only when it launches a daemon for
    /// `state_dir`. A plist written for another state dir (another install,
    /// another user's sandbox, a test) is never loaded, unloaded or removed.
    pub fn plist_for(&self, state_dir: &Path) -> Option<PathBuf> {
        let plist = self.plist_path.as_ref().filter(|p| p.is_file())?;
        let xml = std::fs::read_to_string(plist).ok()?;
        let target = plist_state_dir(&xml)?;
        same_path(&target, state_dir).then(|| plist.clone())
    }

    /// The state dir of an installed plist that belongs to a *different*
    /// state dir than `state_dir`.
    pub fn foreign_state_dir(&self, state_dir: &Path) -> Option<PathBuf> {
        let plist = self.plist_path.as_ref().filter(|p| p.is_file())?;
        let xml = std::fs::read_to_string(plist).ok()?;
        let target = plist_state_dir(&xml)?;
        (!same_path(&target, state_dir)).then_some(target)
    }
}

fn default_launch_agents_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("LaunchAgents"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn launchd_plist_path() -> Option<PathBuf> {
    LaunchdConfig::from_env().plist_path
}

/// How to launch the daemon process: the executable plus the arguments that
/// select daemon mode, followed by `--db <path> --state-dir <dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonLaunch {
    pub binary: PathBuf,
    pub mode_args: Vec<String>,
}

impl DaemonLaunch {
    /// The desktop app binary: `kantoku-app --daemon --db … --state-dir …`.
    pub fn app(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            mode_args: vec!["--daemon".into()],
        }
    }

    /// The headless CLI: `kantoku daemon run --db … --state-dir …`.
    pub fn cli(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            mode_args: vec!["daemon".into(), "run".into()],
        }
    }

    pub fn args(&self, db_path: &Path, state_dir: &Path) -> Vec<String> {
        let mut out = self.mode_args.clone();
        out.push("--db".into());
        out.push(db_path.to_string_lossy().into_owned());
        out.push("--state-dir".into());
        out.push(state_dir.to_string_lossy().into_owned());
        out
    }
}

/// Database location: `$KANTOKU_DB_PATH`; else the desktop app's data dir on
/// macOS (`~/Library/Application Support/com.kantoku.desktop/kantoku.db`, so
/// the CLI and the app share one daemon); else
/// `$XDG_DATA_HOME/kantoku/kantoku.db` (`~/.local/share/kantoku/…`).
pub fn default_db_path() -> PathBuf {
    if let Some(p) = std::env::var_os(DB_PATH_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h)
            .join("Library")
            .join("Application Support")
            .join("com.kantoku.desktop")
            .join("kantoku.db");
    }
    #[cfg(not(target_os = "macos"))]
    {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")));
        if let Some(d) = data_home {
            return d.join("kantoku").join("kantoku.db");
        }
    }
    std::env::temp_dir().join("kantoku").join("kantoku.db")
}

/// State directory for a database: `<db dir>/state` (what the desktop app uses).
pub fn state_dir_for_db(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .map(|p| p.join("state"))
        .unwrap_or_else(|| PathBuf::from("state"))
}

/// Resolve the daemon database and state directory from explicit flags, then
/// [`DB_PATH_ENV`] / [`STATE_DIR_ENV`], then the defaults.
pub fn resolve_daemon_paths(db: Option<PathBuf>, state_dir: Option<PathBuf>) -> (PathBuf, PathBuf) {
    let db = db.unwrap_or_else(default_db_path);
    let state_dir = state_dir
        .or_else(|| std::env::var_os(STATE_DIR_ENV).filter(|p| !p.is_empty()).map(PathBuf::from))
        .unwrap_or_else(|| state_dir_for_db(&db));
    (db, state_dir)
}

/// Details a running daemon reports in reply to `Ping`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingInfo {
    pub pid: u32,
    pub version: String,
    pub db_path: String,
    pub running_plans: Vec<String>,
    pub binary_mtime_secs: Option<u64>,
    pub binary_path: Option<String>,
}

// ---------------------------------------------------------------------------
// CLI entry point (`kantoku --daemon ...`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonArgs {
    pub db: PathBuf,
    pub state_dir: PathBuf,
}

pub fn parse_args(args: &[String]) -> Result<Option<DaemonArgs>, String> {
    if !args.iter().any(|a| a == "--daemon") {
        return Ok(None);
    }
    let mut db: Option<PathBuf> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} requires a value"));
        match a.as_str() {
            "--daemon" => {}
            "--db" => db = Some(PathBuf::from(value("--db")?)),
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            other => return Err(format!("unknown daemon flag: {other}")),
        }
    }
    let (db, state_dir) = resolve_daemon_paths(db, state_dir);
    Ok(Some(DaemonArgs { db, state_dir }))
}

/// Returns `Some(exit_code)` when `--daemon` was requested.
pub fn run_from_args(args: &[String]) -> Option<i32> {
    let parsed = match parse_args(args) {
        Ok(None) => return None,
        Ok(Some(a)) => a,
        Err(e) => {
            eprintln!("kantoku daemon error: {e}");
            return Some(2);
        }
    };
    let shutdown = Arc::new(AtomicBool::new(false));
    match serve(&parsed.db, &parsed.state_dir, shutdown) {
        Ok(()) => Some(0),
        Err(e) => {
            eprintln!("kantoku daemon error: {e}");
            Some(1)
        }
    }
}

// ---------------------------------------------------------------------------
// Event hub (ring buffer forwarded to GUI clients via `PollEvents`)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct EventHubInner {
    next_id: u64,
    events: VecDeque<SequencedEvent>,
}

#[derive(Clone, Default)]
pub struct DaemonEventHub {
    inner: Arc<Mutex<EventHubInner>>,
}

impl DaemonEventHub {
    pub fn push(&self, event: OrchestratorEvent) -> u64 {
        let Ok(mut g) = self.inner.lock() else {
            return 0;
        };
        g.next_id += 1;
        let id = g.next_id;
        g.events.push_back(SequencedEvent { id, event });
        while g.events.len() > EVENT_BUFFER_CAPACITY {
            g.events.pop_front();
        }
        id
    }

    pub fn since(&self, after_id: u64) -> Vec<SequencedEvent> {
        let Ok(g) = self.inner.lock() else {
            return Vec::new();
        };
        g.events.iter().filter(|e| e.id > after_id).cloned().collect()
    }

    pub fn last_id(&self) -> u64 {
        self.inner.lock().map(|g| g.next_id).unwrap_or(0)
    }
}

impl ProgressSink for DaemonEventHub {
    fn emit(&self, event: &OrchestratorEvent) {
        self.push(event.clone());
    }
}

// ---------------------------------------------------------------------------
// Unix socket server & client
// ---------------------------------------------------------------------------

/// Options for [`serve_with`].
#[derive(Clone)]
pub struct DaemonOptions {
    pub db_path: PathBuf,
    pub state_dir: PathBuf,
    /// Builds the runner of each hosted periodic watch. Default: the
    /// daihon-core runner ([`crate::watch::CoreWatchRunner`]).
    pub watch_runner: Option<RunnerFactory>,
    /// Executable that understands `fix` (the `kantoku` CLI), used by the
    /// automatic fix loop. Default: `kantoku` on `PATH`.
    pub fix_exe: Option<PathBuf>,
    /// When the daemon's own executable changes on disk, restart from the new
    /// executable between fix loops (never in the middle of one).
    pub restart_on_new_binary: bool,
}

impl DaemonOptions {
    pub fn new(db_path: impl Into<PathBuf>, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            state_dir: state_dir.into(),
            watch_runner: None,
            fix_exe: None,
            restart_on_new_binary: false,
        }
    }

    pub fn with_restart_on_new_binary(mut self, on: bool) -> Self {
        self.restart_on_new_binary = on;
        self
    }

    pub fn with_fix_exe(mut self, exe: impl Into<PathBuf>) -> Self {
        self.fix_exe = Some(exe.into());
        self
    }

    pub fn with_watch_runner(mut self, factory: RunnerFactory) -> Self {
        self.watch_runner = Some(factory);
        self
    }
}

/// Run the daemon until `shutdown` is set or a `Shutdown` request arrives.
pub fn serve(db_path: &Path, state_dir: &Path, shutdown: Arc<AtomicBool>) -> Result<(), String> {
    serve_with(DaemonOptions::new(db_path, state_dir), shutdown)
}

/// Default runner factory for hosted watches: the daihon-core runner with
/// the workers configured in the app's settings as the strong model.
fn default_watch_runner(state: Arc<AppState>) -> RunnerFactory {
    Arc::new(move |spec: &WatchSpec| {
        let workers = state.settings().map(|s| s.workers).unwrap_or_default();
        crate::watch::host::default_runner(spec, &workers)
    })
}

/// After a hosted watch ran: log it, and when it actually verified the
/// repository, reconcile plan capabilities of projects rooted there and tell
/// connected apps (same as the in-app watch). The runner has written its
/// results into the script, so the snapshot is read from the files (through
/// daihon-core).
fn on_hosted_tick(state: &AppState, hub: &Arc<DaemonEventHub>, spec: &WatchSpec, outcome: &TickOutcome) {
    let sink: Arc<dyn ProgressSink> = hub.clone();
    let logger = state.runtime_logger(sink.clone());
    logger.info("watch", format!("定期見張り（{}）: {}", spec.label(), outcome.summary_ja()));
    let TickOutcome::Ran { report } = outcome else {
        return;
    };
    if !report.verdict.completed() {
        return;
    }
    if let Ok(fresh) = crate::daihon::DaihonClient::new(&spec.root).snapshot() {
        let brief = crate::orchestrator::brief_from_snapshot(&fresh);
        sink.emit(&OrchestratorEvent::DaihonChecked {
            plan_id: String::new(),
            headline: brief.headline(),
            drift_warnings: fresh.drift_warnings.len(),
        });
        for plan in state.reconcile_root_capabilities(&spec.root, &fresh, Some(report.started_at.as_str())) {
            sink.emit(&OrchestratorEvent::PlanUpdated { plan });
        }
    }
}

#[cfg(unix)]
pub fn serve_with(opts: DaemonOptions, shutdown: Arc<AtomicBool>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    let db_path = opts.db_path.as_path();
    let state_dir = opts.state_dir.as_path();

    std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
    let sock = socket_path(state_dir);
    let pid_file = pid_path(state_dir);
    // `sockaddr_un.sun_path` holds 104 bytes on macOS (108 on Linux).
    if sock.as_os_str().len() >= 104 {
        return Err(format!(
            "ソケットのパスが長すぎます（{} バイト、上限 103）: {}。--state-dir を短いパスにしてください",
            sock.as_os_str().len(),
            sock.display()
        ));
    }

    // Do not clobber a live daemon already bound to this socket.
    if sock.exists() {
        if DaemonClient::new(state_dir).ping().is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&sock);
    }

    let store = MemoryStore::open(db_path).map_err(|e| format!("open db: {e}"))?;
    let state = Arc::new(AppState::new_with_mode(store, state_dir, "daemon").with_db_path(db_path));
    let hub = Arc::new(DaemonEventHub::default());
    let listener = UnixListener::bind(&sock).map_err(|e| format!("bind {}: {e}", sock.display()))?;
    let watch_shutdown = Arc::new(AtomicBool::new(false));
    let watches = {
        let factory = opts.watch_runner.clone().unwrap_or_else(|| default_watch_runner(state.clone()));
        let tick_state = state.clone();
        let tick_hub = hub.clone();
        let progress_logger = state.runtime_logger(hub.clone());
        WatchHost::new(state_dir, factory, watch_shutdown.clone())
            .with_tick_hook(Arc::new(move |spec, outcome| on_hosted_tick(&tick_state, &tick_hub, spec, outcome)))
            .with_progress_hook(Arc::new(move |spec, line| {
                progress_logger.info("watch", format!("[{}] {line}", spec.label()))
            }))
    };
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;
    let _ = std::fs::write(&pid_file, std::process::id().to_string());
    eprintln!(
        "[kantokud] started pid={} db={} sock={}",
        std::process::id(),
        db_path.display(),
        sock.display()
    );
    for (spec, e) in watches.restore() {
        eprintln!("[kantokud] could not resume watch {}: {e}", spec.id());
    }
    let auto_fix = crate::auto_fix::AutoFixHost::start(
        state_dir,
        opts.fix_exe.clone().unwrap_or_else(|| PathBuf::from("kantoku")),
    );

    let db_str = db_path.to_string_lossy().into_owned();
    let started_binary_mtime = current_binary_mtime_secs();
    let started_binary_path = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let handle_conn = |mut stream: UnixStream| {
        // On macOS/BSD, accepted streams inherit non-blocking mode from the
        // listener; switch back to blocking I/O (bounded by RPC_TIMEOUT) so
        // responses larger than the socket buffer (>8 KiB) are never truncated.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
        let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
        let mut line = String::new();
        let Ok(mut reader) = stream.try_clone().map(BufReader::new) else {
            return;
        };
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            return;
        }
        let resp = match serde_json::from_str::<DaemonRequest>(line.trim()) {
            Ok(DaemonRequest::Ping) => DaemonResponse::Pong {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").into(),
                db_path: db_str.clone(),
                running_plans: state.running_plans(),
                binary_mtime_secs: started_binary_mtime,
                binary_path: started_binary_path.clone(),
            },
            Ok(DaemonRequest::Status) => DaemonResponse::Status {
                pid: std::process::id(),
                running_plans: state.running_plans(),
                last_event_id: hub.last_id(),
            },
            Ok(DaemonRequest::StartPlan { plan_id }) => match state.spawn_run_local(&plan_id, hub.clone()) {
                Ok(started) => DaemonResponse::Started(started),
                Err(message) => DaemonResponse::Error { message },
            },
            Ok(DaemonRequest::StartInvestigation { request }) => {
                match state.spawn_investigation_local(request, hub.clone()) {
                    Ok(()) => DaemonResponse::Ack,
                    Err(message) => DaemonResponse::Error { message },
                }
            }
            Ok(DaemonRequest::PollEvents { after_id }) => DaemonResponse::Events {
                pid: std::process::id(),
                events: hub.since(after_id),
                running_plans: state.running_plans(),
                active_agents: state.active_agents.list(),
            },
            Ok(DaemonRequest::ListActiveAgents) => DaemonResponse::ActiveAgents {
                agents: state.active_agents.list(),
            },
            Ok(DaemonRequest::NotifyPartDecision { .. }) => {
                state.part_signal.notify();
                DaemonResponse::Ack
            }
            Ok(DaemonRequest::WatchAdd { spec }) => match watches.add(spec) {
                Ok(watch) => DaemonResponse::WatchAdded { watch },
                Err(message) => DaemonResponse::Error { message },
            },
            Ok(DaemonRequest::WatchRemove { root, scenario }) => {
                match watches.remove(Path::new(&root), scenario.as_deref()) {
                    Ok(removed) => DaemonResponse::WatchRemoved { removed },
                    Err(message) => DaemonResponse::Error { message },
                }
            }
            Ok(DaemonRequest::WatchList) => DaemonResponse::Watches {
                watches: watches.list(),
            },
            Ok(DaemonRequest::AutoFixStatus) => DaemonResponse::AutoFix {
                status: auto_fix.status(),
            },
            Ok(DaemonRequest::Shutdown) => {
                shutdown.store(true, Ordering::SeqCst);
                // Stop the running fix loop and its developer (no children left behind).
                auto_fix.request_stop();
                if !state.running_plans().is_empty() {
                    process::kill_all_active_children();
                }
                DaemonResponse::Ack
            }
            Err(e) => DaemonResponse::Error {
                message: format!("invalid request: {e}"),
            },
        };
        if let Ok(mut encoded) = serde_json::to_string(&resp) {
            encoded.push('\n');
            let _ = stream.write_all(encoded.as_bytes());
            let _ = stream.flush();
        }
    };

    let mut binary_watch = opts
        .restart_on_new_binary
        .then(|| std::env::current_exe().ok())
        .flatten()
        .map(BinaryWatch::new);
    let mut restart = false;
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => handle_conn(stream),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
        // A newer executable: restart from it between fix loops (and plans).
        if let Some(w) = binary_watch.as_mut() {
            if w.changed_and_settled() && state.running_plans().is_empty() && auto_fix.stop_if_idle() {
                eprintln!(
                    "[kantokud] the executable changed ({}); restarting from the new one",
                    w.path.display()
                );
                restart = true;
                break;
            }
        }
    }

    // Stop accepting first so clients see the daemon gone immediately, then
    // give hosted watch loops a moment to finish before killing children.
    auto_fix.shutdown(Duration::from_secs(3));
    drop(listener);
    let _ = std::fs::remove_file(&sock);
    let watch_busy = watches.shutdown(Duration::from_secs(2));
    if watch_busy || !state.running_plans().is_empty() {
        process::kill_all_active_children();
    }
    let _ = std::fs::remove_file(&pid_file);
    eprintln!("[kantokud] stopped pid={}", std::process::id());
    if restart {
        if let Some(w) = &binary_watch {
            restart_from(&w.path, state_dir);
        }
    }
    Ok(())
}

/// Watches the daemon's own executable for a newer build.
#[cfg(unix)]
struct BinaryWatch {
    path: PathBuf,
    started: Option<std::time::SystemTime>,
    /// The changed modification time last seen, and when it was first seen
    /// (restart only once it has stayed the same for a moment, so a build
    /// still being written is not started).
    seen: Option<(Option<std::time::SystemTime>, Instant)>,
    next_check: Instant,
}

#[cfg(unix)]
impl BinaryWatch {
    const INTERVAL: Duration = Duration::from_millis(500);
    const SETTLE: Duration = Duration::from_millis(1500);

    fn new(path: PathBuf) -> Self {
        let started = Self::mtime(&path);
        Self { path, started, seen: None, next_check: Instant::now() + Self::INTERVAL }
    }

    fn mtime(path: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(path).ok()?.modified().ok()
    }

    fn changed_and_settled(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next_check {
            return false;
        }
        self.next_check = now + Self::INTERVAL;
        let cur = Self::mtime(&self.path);
        // Missing (being replaced) or unchanged: nothing to do yet.
        if cur.is_none() || cur == self.started {
            self.seen = None;
            return false;
        }
        match self.seen {
            Some((m, since)) if m == cur => now.duration_since(since) >= Self::SETTLE,
            _ => {
                self.seen = Some((cur, now));
                false
            }
        }
    }
}

/// Start the daemon again from `exe` with the same arguments and environment,
/// detached (own process group), logging to `<state_dir>/kantokud.log`. Under
/// `launchd` (an agent installed for this state dir), leave the restart to it.
#[cfg(unix)]
fn restart_from(exe: &Path, state_dir: &Path) {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("XPC_SERVICE_NAME").is_some_and(|v| v != "0")
        && LaunchdConfig::from_env().plist_for(state_dir).is_some()
    {
        eprintln!("[kantokud] leaving the restart to launchd");
        return;
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path(state_dir));
    let (out, err) = match log.and_then(|f| f.try_clone().map(|g| (f, g))) {
        Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let mut cmd = Command::new(exe);
    cmd.args(std::env::args_os().skip(1)).stdin(Stdio::null()).stdout(out).stderr(err).process_group(0);
    match cmd.spawn() {
        Ok(child) => eprintln!("[kantokud] restarted as pid={}", child.id()),
        Err(e) => eprintln!("[kantokud] could not restart from {}: {e}", exe.display()),
    }
}

#[cfg(not(unix))]
pub fn serve_with(_opts: DaemonOptions, _shutdown: Arc<AtomicBool>) -> Result<(), String> {
    Err("background daemon is only supported on Unix/macOS".into())
}

#[derive(Debug, Clone)]
pub struct PolledEvents {
    pub pid: u32,
    pub events: Vec<SequencedEvent>,
    pub running_plans: Vec<String>,
    pub active_agents: Vec<ActiveAgent>,
}

#[derive(Debug, Clone)]
pub struct DaemonClient {
    socket: PathBuf,
}

impl DaemonClient {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            socket: socket_path(state_dir),
        }
    }

    #[cfg(unix)]
    pub fn send(&self, req: &DaemonRequest) -> Result<DaemonResponse, String> {
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(&self.socket)
            .map_err(|e| format!("デーモンへ接続できません ({}): {e}", self.socket.display()))?;
        let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
        let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
        let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
        payload.push('\n');
        stream
            .write_all(payload.as_bytes())
            .map_err(|e| format!("daemon write: {e}"))?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(|e| format!("daemon read: {e}"))?;
        serde_json::from_str(line.trim()).map_err(|e| format!("daemon response parse: {e}"))
    }

    #[cfg(not(unix))]
    pub fn send(&self, _req: &DaemonRequest) -> Result<DaemonResponse, String> {
        Err("background daemon is only supported on Unix/macOS".into())
    }

    pub fn ping(&self) -> Result<(u32, Vec<String>), String> {
        let (pid, plans, _) = self.ping_detailed()?;
        Ok((pid, plans))
    }

    pub fn ping_detailed(&self) -> Result<(u32, Vec<String>, Option<u64>), String> {
        let info = self.ping_info()?;
        Ok((info.pid, info.running_plans, info.binary_mtime_secs))
    }

    pub fn ping_info(&self) -> Result<PingInfo, String> {
        match self.send(&DaemonRequest::Ping)? {
            DaemonResponse::Pong {
                pid,
                version,
                db_path,
                running_plans,
                binary_mtime_secs,
                binary_path,
            } => Ok(PingInfo {
                pid,
                version,
                db_path,
                running_plans,
                binary_mtime_secs,
                binary_path,
            }),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn start_plan(&self, plan_id: &str) -> Result<RunStarted, String> {
        match self.send(&DaemonRequest::StartPlan {
            plan_id: plan_id.to_string(),
        })? {
            DaemonResponse::Started(r) => Ok(r),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn start_investigation(&self, request: InvestigationRequest) -> Result<(), String> {
        match self.send(&DaemonRequest::StartInvestigation { request })? {
            DaemonResponse::Ack => Ok(()),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn poll_events(&self, after_id: u64) -> Result<(u32, Vec<SequencedEvent>, Vec<String>), String> {
        let p = self.poll_events_with_agents(after_id)?;
        Ok((p.pid, p.events, p.running_plans))
    }

    pub fn poll_events_with_agents(&self, after_id: u64) -> Result<PolledEvents, String> {
        match self.send(&DaemonRequest::PollEvents { after_id })? {
            DaemonResponse::Events {
                pid,
                events,
                running_plans,
                active_agents,
            } => Ok(PolledEvents {
                pid,
                events,
                running_plans,
                active_agents,
            }),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn list_active_agents(&self) -> Result<Vec<ActiveAgent>, String> {
        match self.send(&DaemonRequest::ListActiveAgents)? {
            DaemonResponse::ActiveAgents { agents } => Ok(agents),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn notify_part_decision(&self, plan_id: &str, part_key: &str) -> Result<(), String> {
        match self.send(&DaemonRequest::NotifyPartDecision {
            plan_id: plan_id.to_string(),
            part_key: part_key.to_string(),
        })? {
            DaemonResponse::Ack => Ok(()),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn watch_add(&self, spec: WatchSpec) -> Result<HostedWatchInfo, String> {
        match self.send(&DaemonRequest::WatchAdd { spec })? {
            DaemonResponse::WatchAdded { watch } => Ok(watch),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn watch_remove(&self, root: &Path, scenario: Option<&str>) -> Result<bool, String> {
        match self.send(&DaemonRequest::WatchRemove {
            root: root.to_string_lossy().into_owned(),
            scenario: scenario.map(str::to_string),
        })? {
            DaemonResponse::WatchRemoved { removed } => Ok(removed),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn watch_list(&self) -> Result<Vec<HostedWatchInfo>, String> {
        match self.send(&DaemonRequest::WatchList)? {
            DaemonResponse::Watches { watches } => Ok(watches),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn auto_fix_status(&self) -> Result<crate::auto_fix::AutoFixStatus, String> {
        match self.send(&DaemonRequest::AutoFixStatus)? {
            DaemonResponse::AutoFix { status } => Ok(status),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }

    pub fn shutdown(&self) -> Result<(), String> {
        match self.send(&DaemonRequest::Shutdown)? {
            DaemonResponse::Ack => Ok(()),
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }
}

/// Background bridge that polls `kantokud.sock` (when present) and forwards
/// live [`OrchestratorEvent`]s and active daemon agents to `sink` (the
/// desktop app passes a sink that emits to the webview).
pub fn spawn_event_bridge(
    sink: Arc<dyn ProgressSink>,
    state_dir: PathBuf,
    runtime_logs: Arc<RuntimeLogBuffer>,
    local_agents: Arc<ActiveAgentRegistry>,
    daemon_agents: Arc<Mutex<Vec<ActiveAgent>>>,
) {
    std::thread::spawn(move || {
        let client = DaemonClient::new(&state_dir);
        let sock = socket_path(&state_dir);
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
                            sink.emit(&OrchestratorEvent::ActiveAgentsChanged { agents: merged });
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
                            sink.emit(&ev.event);
                        }
                    }
                    Err(_) => {
                        last_pid = None;
                        if !last_daemon_agents.is_empty() {
                            last_daemon_agents.clear();
                            if let Ok(mut g) = daemon_agents.lock() {
                                g.clear();
                            }
                            sink.emit(&OrchestratorEvent::ActiveAgentsChanged {
                                agents: local_agents.list(),
                            });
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
                    sink.emit(&OrchestratorEvent::ActiveAgentsChanged {
                                agents: local_agents.list(),
                            });
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
    });
}

// ---------------------------------------------------------------------------
// macOS launchd service & detached start/stop
// ---------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Capture a rich PATH (login+interactive shell + current process + standard
/// Homebrew / Cargo / nvm / Claude locations) so `launchd`-spawned agents can
/// locate `claude`, `codex`, `agy`, `daihon`, `uv`, `node`, `cargo`, etc.
pub fn capture_runtime_path() -> String {
    process::runtime_path().to_string()
}

/// Render a macOS `launchd` user agent plist for `kantoku-app --daemon`.
pub fn render_launchd_plist(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    path_env: &str,
    home_env: &str,
) -> String {
    render_launchd_plist_with(&DaemonLaunch::app(binary), LAUNCHD_LABEL, db_path, state_dir, path_env, home_env)
}

/// Render a macOS `launchd` user agent plist for any [`DaemonLaunch`]
/// (desktop app or headless CLI) under `label`.
pub fn render_launchd_plist_with(
    launch: &DaemonLaunch,
    label: &str,
    db_path: &Path,
    state_dir: &Path,
    path_env: &str,
    home_env: &str,
) -> String {
    let log = log_path(state_dir);
    let program_args: String = std::iter::once(launch.binary.to_string_lossy().into_owned())
        .chain(launch.args(db_path, state_dir))
        .map(|a| format!("    <string>{}</string>\n", xml_escape(&a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{program_args}  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{path}</string>
    <key>HOME</key>
    <string>{home}</string>
  </dict>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = xml_escape(label),
        path = xml_escape(path_env),
        home = xml_escape(home_env),
        log = xml_escape(&log.to_string_lossy()),
    )
}

/// The `--state-dir` a rendered plist launches the daemon with, if any.
pub fn plist_state_dir(plist_xml: &str) -> Option<PathBuf> {
    let mut strings = Vec::new();
    let mut rest = plist_xml;
    while let Some(start) = rest.find("<string>") {
        let after = &rest[start + "<string>".len()..];
        let Some(end) = after.find("</string>") else {
            break;
        };
        strings.push(xml_unescape(&after[..end]));
        rest = &after[end + "</string>".len()..];
    }
    let idx = strings.iter().position(|s| s == "--state-dir")?;
    strings.get(idx + 1).map(PathBuf::from)
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn gui_domain() -> Option<String> {
    let out = Command::new("id").arg("-u").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!uid.is_empty()).then(|| format!("gui/{uid}"))
}

#[cfg(target_os = "macos")]
fn launchctl_bootout(cfg: &LaunchdConfig, plist: &Path) {
    let Some(launchctl) = cfg.launchctl.as_deref() else {
        return;
    };
    if let Some(domain) = gui_domain() {
        let _ = Command::new(launchctl)
            .args(["bootout", &domain])
            .arg(plist)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = Command::new(launchctl)
        .args(["unload", "-w"])
        .arg(plist)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn launchctl_bootstrap(cfg: &LaunchdConfig, plist: &Path) -> Result<(), String> {
    let launchctl = cfg
        .launchctl
        .as_deref()
        .ok_or_else(|| format!("launchctl の呼び出しが無効化されています（{LAUNCHCTL_ENV}）"))?;
    if let Some(domain) = gui_domain() {
        let out = Command::new(launchctl)
            .args(["bootstrap", &domain])
            .arg(plist)
            .output()
            .map_err(|e| format!("launchctl bootstrap: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
    }
    let out = Command::new(launchctl)
        .args(["load", "-w"])
        .arg(plist)
        .output()
        .map_err(|e| format!("launchctl load: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        "launchctl でデーモンを読み込めませんでした".into()
    } else {
        format!("launchctl エラー: {stderr}")
    })
}

fn wait_for_daemon(state_dir: &Path, timeout: Duration) -> Result<(u32, Vec<String>), String> {
    let client = DaemonClient::new(state_dir);
    let started = Instant::now();
    let mut last_err = String::from("daemon did not respond");
    while started.elapsed() < timeout {
        match client.ping() {
            Ok(ok) => return Ok(ok),
            Err(e) => {
                last_err = e;
                std::thread::sleep(Duration::from_millis(80));
            }
        }
    }
    Err(last_err)
}

/// True when the daemon answering `info` should be restarted to pick up the
/// current executable: it runs the same binary path but from an older build.
/// A daemon launched from a *different* binary (e.g. the headless `kantoku`
/// CLI while this is the desktop app) is never considered stale, so the app
/// and the CLI do not keep restarting each other's daemon.
pub fn is_daemon_stale_for(info: &PingInfo, current_exe: Option<&Path>, current_mtime: Option<u64>) -> bool {
    if let (Some(daemon_bin), Some(exe)) = (info.binary_path.as_deref(), current_exe) {
        if !same_path(Path::new(daemon_bin), exe) {
            return false;
        }
    }
    is_daemon_binary_stale(info.binary_mtime_secs, current_mtime)
}

pub fn inspect_status(state_dir: &Path, execution_mode: ExecutionMode) -> DaemonStatus {
    inspect_status_with(state_dir, execution_mode, &LaunchdConfig::from_env())
}

pub fn inspect_status_with(state_dir: &Path, execution_mode: ExecutionMode, launchd: &LaunchdConfig) -> DaemonStatus {
    let installed = launchd.plist_for(state_dir).is_some();
    let exe = std::env::current_exe().ok();
    let binary_path = exe.as_ref().map(|p| p.to_string_lossy().into_owned());
    let app_mtime = current_binary_mtime_secs();
    let client = DaemonClient::new(state_dir);
    let (running, pid, running_plans, stale_binary, daemon_binary_path) =
        match client.ping_info() {
            Ok(info) => (
                true,
                Some(info.pid),
                info.running_plans.clone(),
                is_daemon_stale_for(&info, exe.as_deref(), app_mtime),
                info.binary_path.clone(),
            ),
            Err(_) => (false, None, Vec::new(), false, None),
        };
    DaemonStatus {
        execution_mode,
        supported: cfg!(unix),
        installed,
        running,
        pid,
        socket_path: socket_path(state_dir).to_string_lossy().into_owned(),
        plist_path: launchd.plist_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        log_path: log_path(state_dir).to_string_lossy().into_owned(),
        binary_path,
        running_plans,
        last_error: None,
        stale_binary,
        daemon_binary_path,
        // Older daemons answer `WatchList` with an error: treat as none.
        watches: if running { client.watch_list().unwrap_or_default() } else { Vec::new() },
        auto_fix: Some(if running {
            client
                .auto_fix_status()
                .unwrap_or_else(|_| crate::auto_fix::offline_status(state_dir))
        } else {
            crate::auto_fix::offline_status(state_dir)
        }),
    }
}

/// If a daemon is running from an older build of this binary AND has zero
/// active plans, seamlessly restart it so newly built features (e.g. live raw
/// logs, idle timeout) take effect immediately. Never interrupts running
/// plans, and never replaces a daemon launched from another binary.
pub fn restart_if_stale_and_idle(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> bool {
    let app_mtime = current_binary_mtime_secs();
    let Ok(info) = DaemonClient::new(state_dir).ping_info() else {
        return false;
    };
    if !is_daemon_stale_for(&info, Some(binary), app_mtime) || !info.running_plans.is_empty() {
        return false;
    }
    let _ = stop_daemon(state_dir, execution_mode);
    start_daemon(binary, db_path, state_dir, execution_mode).is_ok()
}

/// Spawn a detached `kantoku-app --daemon` process (independent of the
/// desktop app lifecycle, so quitting the desktop app does not kill it).
pub fn start_daemon(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> Result<DaemonStatus, String> {
    start_daemon_with(
        &DaemonLaunch::app(binary),
        db_path,
        state_dir,
        execution_mode,
        &LaunchdConfig::from_env(),
    )
}

/// Start the daemon described by `launch` unless one already answers on
/// `state_dir`. Uses the `launchd` agent when one is installed for this
/// `state_dir`, otherwise spawns a detached process (own process group) that
/// logs to `<state_dir>/kantokud.log`.
pub fn start_daemon_with(
    launch: &DaemonLaunch,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
    launchd: &LaunchdConfig,
) -> Result<DaemonStatus, String> {
    if DaemonClient::new(state_dir).ping().is_ok() {
        return Ok(inspect_status_with(state_dir, execution_mode, launchd));
    }
    std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;

    #[cfg(target_os = "macos")]
    if let Some(plist) = launchd.plist_for(state_dir) {
        if launchctl_bootstrap(launchd, &plist).is_ok() && wait_for_daemon(state_dir, Duration::from_secs(3)).is_ok() {
            return Ok(inspect_status_with(state_dir, execution_mode, launchd));
        }
    }

    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(state_dir))
        .map_err(|e| format!("open daemon log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| format!("clone daemon log: {e}"))?;

    let mut cmd = Command::new(&launch.binary);
    cmd.args(launch.args(db_path, state_dir))
        .env("PATH", capture_runtime_path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map_err(|e| format!("デーモンを起動できません ({}): {e}", launch.binary.display()))?;
    wait_for_daemon(state_dir, Duration::from_secs(4)).map_err(|e| format!("デーモンが応答しませんでした: {e}"))?;
    Ok(inspect_status_with(state_dir, execution_mode, launchd))
}

pub fn stop_daemon(state_dir: &Path, execution_mode: ExecutionMode) -> Result<DaemonStatus, String> {
    stop_daemon_with(state_dir, execution_mode, &LaunchdConfig::from_env())
}

/// Ask the daemon on `state_dir` to shut down (over its socket). When a
/// `launchd` agent is installed *for this state dir* it is booted out first so
/// `KeepAlive` does not respawn it; agents for other state dirs are left alone.
pub fn stop_daemon_with(
    state_dir: &Path,
    execution_mode: ExecutionMode,
    launchd: &LaunchdConfig,
) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    if let Some(plist) = launchd.plist_for(state_dir) {
        launchctl_bootout(launchd, &plist);
    }
    let client = DaemonClient::new(state_dir);
    let _ = client.shutdown();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        if client.ping().is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    Ok(inspect_status_with(state_dir, execution_mode, launchd))
}

pub fn install_daemon(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> Result<DaemonStatus, String> {
    install_daemon_with(
        &DaemonLaunch::app(binary),
        db_path,
        state_dir,
        execution_mode,
        &LaunchdConfig::from_env(),
    )
}

/// Write the `launchd` user agent plist for `launch` and load it (macOS).
/// Refuses to overwrite a plist that launches a daemon for another state dir.
pub fn install_daemon_with(
    launch: &DaemonLaunch,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
    launchd: &LaunchdConfig,
) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    {
        let plist = launchd
            .plist_path
            .clone()
            .ok_or_else(|| "HOME 環境変数が取得できないため LaunchAgents に登録できません".to_string())?;
        if let Some(other) = launchd.foreign_state_dir(state_dir) {
            return Err(format!(
                "{} は別の状態フォルダ（{}）のデーモン用です。上書きしません",
                plist.display(),
                other.display()
            ));
        }
        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create LaunchAgents dir: {e}"))?;
        }
        std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
        let home = std::env::var("HOME").unwrap_or_default();
        let path_env = capture_runtime_path();
        let xml = render_launchd_plist_with(launch, &launchd.label, db_path, state_dir, &path_env, &home);
        // Stop any previous standalone or launchd instance cleanly before reloading.
        if plist.is_file() {
            launchctl_bootout(launchd, &plist);
        }
        let _ = DaemonClient::new(state_dir).shutdown();
        std::thread::sleep(Duration::from_millis(120));
        std::fs::write(&plist, xml).map_err(|e| format!("write {}: {e}", plist.display()))?;
        launchctl_bootstrap(launchd, &plist)?;
        wait_for_daemon(state_dir, Duration::from_secs(4))
            .map_err(|e| format!("launchd 登録後にデーモンが応答しませんでした: {e}"))?;
        Ok(inspect_status_with(state_dir, execution_mode, launchd))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (launch, db_path, state_dir, execution_mode, launchd);
        Err("launchd インストールは macOS でのみ対応しています".into())
    }
}

pub fn uninstall_daemon(state_dir: &Path, execution_mode: ExecutionMode) -> Result<DaemonStatus, String> {
    uninstall_daemon_with(state_dir, execution_mode, &LaunchdConfig::from_env())
}

/// Unload and remove the `launchd` agent installed for `state_dir` (macOS),
/// then stop the daemon. A plist belonging to another state dir is left alone.
pub fn uninstall_daemon_with(
    state_dir: &Path,
    execution_mode: ExecutionMode,
    launchd: &LaunchdConfig,
) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(plist) = launchd.plist_for(state_dir) {
            launchctl_bootout(launchd, &plist);
            let _ = std::fs::remove_file(&plist);
        }
        let _ = DaemonClient::new(state_dir).shutdown();
        std::thread::sleep(Duration::from_millis(100));
        let mut status = inspect_status_with(state_dir, execution_mode, launchd);
        if let Some(other) = launchd.foreign_state_dir(state_dir) {
            status.last_error = Some(format!(
                "LaunchAgents の plist は別の状態フォルダ（{}）用なので残しました",
                other.display()
            ));
        }
        Ok(status)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state_dir, execution_mode, launchd);
        Err("launchd アンインストールは macOS でのみ対応しています".into())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daemon_cli_flags() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_args(&s(&["kantoku"])).unwrap(), None);
        let a = parse_args(&s(&[
            "kantoku",
            "--daemon",
            "--db",
            "/tmp/k.db",
            "--state-dir",
            "/tmp/state",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(a.db, PathBuf::from("/tmp/k.db"));
        assert_eq!(a.state_dir, PathBuf::from("/tmp/state"));
        assert!(parse_args(&s(&["kantoku", "--daemon", "--bogus"])).is_err());
    }

    #[test]
    fn renders_valid_launchd_plist_with_escaped_paths_and_env() {
        let xml = render_launchd_plist(
            Path::new("/Applications/Kantoku.app/Contents/MacOS/kantoku-app"),
            Path::new("/Users/test/Library/Application Support/Kantoku & Co/kantoku.db"),
            Path::new("/Users/test/Library/Application Support/Kantoku & Co/state"),
            "/opt/homebrew/bin:/usr/bin",
            "/Users/test",
        );
        assert!(xml.contains("<string>com.kantoku.daemon</string>"));
        assert!(xml.contains("<string>--daemon</string>"));
        assert!(xml.contains("Kantoku &amp; Co/kantoku.db"));
        assert!(xml.contains("<key>RunAtLoad</key>"));
        assert!(xml.contains("<key>KeepAlive</key>"));
        assert!(xml.contains("<string>/opt/homebrew/bin:/usr/bin</string>"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_server_ping_poll_and_shutdown_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kantoku.db");
        let state = dir.path().join("state");
        let shutdown = Arc::new(AtomicBool::new(false));
        let s_db = db.clone();
        let s_state = state.clone();
        let s_flag = shutdown.clone();
        let handle = std::thread::spawn(move || serve(&s_db, &s_state, s_flag).unwrap());

        let (pid, plans) = wait_for_daemon(&state, Duration::from_secs(3)).unwrap();
        assert_eq!(pid, std::process::id());
        assert!(plans.is_empty());

        let client = DaemonClient::new(&state);
        let (ep, evs, running) = client.poll_events(0).unwrap();
        assert_eq!(ep, pid);
        assert!(evs.is_empty());
        assert!(running.is_empty());

        client.shutdown().unwrap();
        handle.join().unwrap();
        assert!(!socket_path(&state).exists(), "socket is removed on clean shutdown");
    }

    #[test]
    fn stale_binary_detection_flags_older_or_legacy_daemons() {
        assert!(!is_daemon_binary_stale(Some(1000), Some(1000)));
        assert!(is_daemon_binary_stale(Some(1000), Some(2000)));
        assert!(is_daemon_binary_stale(None, Some(2000)));
        assert!(!is_daemon_binary_stale(None, None));
    }

    #[test]
    fn cli_launch_and_plist_round_trip_the_state_dir() {
        let launch = DaemonLaunch::cli("/usr/local/bin/kantoku");
        assert_eq!(
            launch.args(Path::new("/d/k.db"), Path::new("/s & t")),
            vec!["daemon", "run", "--db", "/d/k.db", "--state-dir", "/s & t"]
        );
        let xml = render_launchd_plist_with(
            &launch,
            "com.example.test",
            Path::new("/d/k.db"),
            Path::new("/s & t"),
            "/usr/bin",
            "/home/x",
        );
        assert!(xml.contains("<string>com.example.test</string>"));
        assert!(xml.contains("<string>daemon</string>\n    <string>run</string>"));
        assert_eq!(plist_state_dir(&xml), Some(PathBuf::from("/s & t")));
        let app_xml = render_launchd_plist(
            Path::new("/A/kantoku-app"),
            Path::new("/d/k.db"),
            Path::new("/state"),
            "/usr/bin",
            "/home/x",
        );
        assert_eq!(plist_state_dir(&app_xml), Some(PathBuf::from("/state")));
    }

    #[test]
    fn launchd_config_only_claims_its_own_state_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        let other = dir.path().join("other");
        let cfg = LaunchdConfig {
            label: "com.example.test".into(),
            plist_path: Some(dir.path().join("agents/com.example.test.plist")),
            launchctl: None,
        };
        assert_eq!(cfg.plist_for(&mine), None, "no plist yet");
        std::fs::create_dir_all(dir.path().join("agents")).unwrap();
        let xml = render_launchd_plist_with(
            &DaemonLaunch::cli("/bin/kantoku"),
            &cfg.label,
            Path::new("/d/k.db"),
            &other,
            "/usr/bin",
            "/home/x",
        );
        std::fs::write(cfg.plist_path.as_ref().unwrap(), xml).unwrap();
        assert_eq!(cfg.plist_for(&mine), None, "a plist for another state dir is not ours");
        assert_eq!(cfg.foreign_state_dir(&mine), Some(other.clone()));
        assert_eq!(cfg.plist_for(&other), cfg.plist_path.clone());
        assert_eq!(cfg.foreign_state_dir(&other), None);
    }

    #[test]
    fn a_daemon_from_another_binary_is_never_stale() {
        let info = PingInfo {
            pid: 1,
            version: "0".into(),
            db_path: String::new(),
            running_plans: Vec::new(),
            binary_mtime_secs: Some(1000),
            binary_path: Some("/somewhere/kantoku".into()),
        };
        assert!(!is_daemon_stale_for(&info, Some(Path::new("/elsewhere/kantoku-app")), Some(2000)));
        assert!(is_daemon_stale_for(&info, Some(Path::new("/somewhere/kantoku")), Some(2000)));
        let legacy = PingInfo {
            binary_path: None,
            ..info
        };
        assert!(is_daemon_stale_for(&legacy, Some(Path::new("/elsewhere/kantoku-app")), Some(2000)));
    }
}
