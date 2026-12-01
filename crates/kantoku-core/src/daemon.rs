//! Optional background daemon (`kantoku --daemon`) and macOS `launchd`
//! service management.
//!
//! When `execution_mode = "daemon"`, autonomous plan loops run inside a
//! separate `kantoku --daemon` process communicating over a private Unix domain
//! socket (`<state_dir>/kantokud.sock`). Closing or crashing the desktop app
//! does not interrupt running workers; reopening the app reads the latest
//! persisted SQLite state and reconnects to live daemon events.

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

pub fn launchd_plist_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{LAUNCHD_LABEL}.plist"))
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn default_db_path() -> PathBuf {
    if let Some(p) = std::env::var_os("KANTOKU_DB_PATH") {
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
    std::env::temp_dir().join("kantoku").join("kantoku.db")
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
    let db = db.unwrap_or_else(default_db_path);
    let state_dir = state_dir.unwrap_or_else(|| {
        db.parent()
            .map(|p| p.join("state"))
            .unwrap_or_else(|| PathBuf::from("state"))
    });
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

#[cfg(unix)]
pub fn serve(db_path: &Path, state_dir: &Path, shutdown: Arc<AtomicBool>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
    let sock = socket_path(state_dir);
    let pid_file = pid_path(state_dir);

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

    let db_str = db_path.to_string_lossy().into_owned();
    let started_binary_mtime = current_binary_mtime_secs();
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
            Ok(DaemonRequest::Shutdown) => {
                shutdown.store(true, Ordering::SeqCst);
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

    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => handle_conn(stream),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }

    if !state.running_plans().is_empty() {
        process::kill_all_active_children();
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(&pid_file);
    eprintln!("[kantokud] stopped pid={}", std::process::id());
    Ok(())
}

#[cfg(not(unix))]
pub fn serve(_db_path: &Path, _state_dir: &Path, _shutdown: Arc<AtomicBool>) -> Result<(), String> {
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
        match self.send(&DaemonRequest::Ping)? {
            DaemonResponse::Pong {
                pid,
                running_plans,
                binary_mtime_secs,
                ..
            } => Ok((pid, running_plans, binary_mtime_secs)),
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

/// Capture a rich PATH (login+interactive shell + current process + standard
/// Homebrew / Cargo / nvm / Claude locations) so `launchd`-spawned agents can
/// locate `claude`, `codex`, `agy`, `daihon`, `uv`, `node`, `cargo`, etc.
pub fn capture_runtime_path() -> String {
    process::runtime_path().to_string()
}

/// Render a macOS `launchd` user agent plist for `kantoku --daemon`.
pub fn render_launchd_plist(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    path_env: &str,
    home_env: &str,
) -> String {
    let log = log_path(state_dir);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>--daemon</string>
    <string>--db</string>
    <string>{db}</string>
    <string>--state-dir</string>
    <string>{state}</string>
  </array>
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
        label = xml_escape(LAUNCHD_LABEL),
        bin = xml_escape(&binary.to_string_lossy()),
        db = xml_escape(&db_path.to_string_lossy()),
        state = xml_escape(&state_dir.to_string_lossy()),
        path = xml_escape(path_env),
        home = xml_escape(home_env),
        log = xml_escape(&log.to_string_lossy()),
    )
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
fn launchctl_bootout(plist: &Path) {
    if let Some(domain) = gui_domain() {
        let _ = Command::new("launchctl")
            .args(["bootout", &domain])
            .arg(plist)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = Command::new("launchctl")
        .args(["unload", "-w"])
        .arg(plist)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn launchctl_bootstrap(plist: &Path) -> Result<(), String> {
    if let Some(domain) = gui_domain() {
        let out = Command::new("launchctl")
            .args(["bootstrap", &domain])
            .arg(plist)
            .output()
            .map_err(|e| format!("launchctl bootstrap: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
    }
    let out = Command::new("launchctl")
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

pub fn inspect_status(state_dir: &Path, execution_mode: ExecutionMode) -> DaemonStatus {
    let plist = launchd_plist_path();
    let installed = plist.as_ref().is_some_and(|p| p.is_file());
    let binary_path = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let app_mtime = current_binary_mtime_secs();
    let (running, pid, running_plans, stale_binary, last_error) = match DaemonClient::new(state_dir).ping_detailed() {
        Ok((pid, plans, daemon_mtime)) => (
            true,
            Some(pid),
            plans,
            is_daemon_binary_stale(daemon_mtime, app_mtime),
            None,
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
        plist_path: plist.map(|p| p.to_string_lossy().into_owned()),
        log_path: log_path(state_dir).to_string_lossy().into_owned(),
        binary_path,
        running_plans,
        last_error,
        stale_binary,
    }
}

/// If a daemon is running from an older binary AND has zero active plans,
/// seamlessly restart it so newly built features (e.g. live raw logs, idle
/// timeout) take effect immediately. Never interrupts running plans.
pub fn restart_if_stale_and_idle(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> bool {
    let app_mtime = current_binary_mtime_secs();
    let Ok((_, running_plans, daemon_mtime)) = DaemonClient::new(state_dir).ping_detailed() else {
        return false;
    };
    if !is_daemon_binary_stale(daemon_mtime, app_mtime) || !running_plans.is_empty() {
        return false;
    }
    let _ = stop_daemon(state_dir, execution_mode);
    start_daemon(binary, db_path, state_dir, execution_mode).is_ok()
}

/// Spawn a detached `kantoku --daemon` process (independent of the desktop
/// app lifecycle, so quitting the desktop app does not kill it).
pub fn start_daemon(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> Result<DaemonStatus, String> {
    if DaemonClient::new(state_dir).ping().is_ok() {
        return Ok(inspect_status(state_dir, execution_mode));
    }
    std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;

    #[cfg(target_os = "macos")]
    if let Some(plist) = launchd_plist_path().filter(|p| p.is_file()) {
        if launchctl_bootstrap(&plist).is_ok() && wait_for_daemon(state_dir, Duration::from_secs(3)).is_ok() {
            return Ok(inspect_status(state_dir, execution_mode));
        }
    }

    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(state_dir))
        .map_err(|e| format!("open daemon log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| format!("clone daemon log: {e}"))?;

    let mut cmd = Command::new(binary);
    cmd.arg("--daemon")
        .arg("--db")
        .arg(db_path)
        .arg("--state-dir")
        .arg(state_dir)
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
        .map_err(|e| format!("デーモンを起動できません ({}): {e}", binary.display()))?;
    wait_for_daemon(state_dir, Duration::from_secs(4))
        .map_err(|e| format!("デーモンが応答しませんでした: {e}"))?;
    Ok(inspect_status(state_dir, execution_mode))
}

pub fn stop_daemon(state_dir: &Path, execution_mode: ExecutionMode) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    if let Some(plist) = launchd_plist_path().filter(|p| p.is_file()) {
        launchctl_bootout(&plist);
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
    Ok(inspect_status(state_dir, execution_mode))
}

pub fn install_daemon(
    binary: &Path,
    db_path: &Path,
    state_dir: &Path,
    execution_mode: ExecutionMode,
) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    {
        let plist = launchd_plist_path()
            .ok_or_else(|| "HOME 環境変数が取得できないため LaunchAgents に登録できません".to_string())?;
        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create LaunchAgents dir: {e}"))?;
        }
        std::fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
        let home = std::env::var("HOME").unwrap_or_default();
        let path_env = capture_runtime_path();
        let xml = render_launchd_plist(binary, db_path, state_dir, &path_env, &home);
        // Stop any previous standalone or launchd instance cleanly before reloading.
        launchctl_bootout(&plist);
        let _ = DaemonClient::new(state_dir).shutdown();
        std::thread::sleep(Duration::from_millis(120));
        std::fs::write(&plist, xml).map_err(|e| format!("write {}: {e}", plist.display()))?;
        launchctl_bootstrap(&plist)?;
        wait_for_daemon(state_dir, Duration::from_secs(4))
            .map_err(|e| format!("launchd 登録後にデーモンが応答しませんでした: {e}"))?;
        Ok(inspect_status(state_dir, execution_mode))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (binary, db_path, state_dir, execution_mode);
        Err("launchd インストールは macOS でのみ対応しています".into())
    }
}

pub fn uninstall_daemon(state_dir: &Path, execution_mode: ExecutionMode) -> Result<DaemonStatus, String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(plist) = launchd_plist_path() {
            if plist.is_file() {
                launchctl_bootout(&plist);
                let _ = std::fs::remove_file(&plist);
            }
        }
        let _ = DaemonClient::new(state_dir).shutdown();
        std::thread::sleep(Duration::from_millis(100));
        Ok(inspect_status(state_dir, execution_mode))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state_dir, execution_mode);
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
            Path::new("/Applications/Kantoku.app/Contents/MacOS/kantoku"),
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
}
