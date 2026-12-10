//! Child-process execution with timeout, optional stdin and process-group
//! cleanup (agent CLIs spawn their own children; killing only the direct
//! child would leave the pipes open and hang the readers).

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const PATH_START_MARKER: &str = "__KANTOKU_PATH_START__";
const PATH_END_MARKER: &str = "__KANTOKU_PATH_END__";
const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

static RUNTIME_PATH: OnceLock<String> = OnceLock::new();

/// Return an enriched `PATH` suitable for spawning user-installed CLIs
/// (`claude`, `codex`, `agy`, `daihon`, `uv`, `node`, `cargo`, `git`, …) even
/// when `Kantoku.app` is launched from Finder / Spotlight / Dock with macOS's
/// bare launchd `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`).
///
/// Computed once per process by merging:
/// 1. The user's login+interactive shell `PATH` (`$SHELL -lic`, falling back to
///    `-lc`) so entries configured in `~/.zshrc` / `~/.zprofile` (such as
///    `nvm`, `~/.local/bin`, `~/.cargo/bin`, Homebrew) are discovered.
/// 2. Well-known local toolchain directories that exist on disk.
/// 3. The current process `PATH`.
pub fn runtime_path() -> &'static str {
    RUNTIME_PATH.get_or_init(compute_runtime_path).as_str()
}

fn compute_runtime_path() -> String {
    let current = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let shell_path = probe_login_shell_path();
    let well_known = discover_well_known_bin_dirs(home.as_deref());
    merge_runtime_path(&current, shell_path.as_deref(), &well_known)
}

fn is_system_path_dir(p: &str) -> bool {
    matches!(
        p.trim(),
        "/usr/bin" | "/bin" | "/usr/sbin" | "/sbin" | "/usr/local/bin" | "/Library/Apple/usr/bin"
    )
}

fn is_minimal_system_path(path_env: &str) -> bool {
    let parts: Vec<&str> = path_env
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    parts.is_empty() || parts.iter().all(|p| is_system_path_dir(p))
}

fn merge_runtime_path(current: &str, shell_path: Option<&str>, well_known: &[PathBuf]) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        let p = p.trim();
        if !p.is_empty() && !entries.iter().any(|e| e == p) {
            entries.push(p.to_string());
        }
    };

    // When launched from Finder/Dock/launchd on macOS, current PATH only has
    // bare `/usr/bin:/bin:/usr/sbin:/sbin`. Put the user's shell PATH first so
    // Homebrew / nvm / ~/.local/bin take precedence just like in their terminal.
    // When launched from a terminal or test harness with a richer PATH, keep
    // current PATH first so explicit overrides win.
    let minimal_gui = is_minimal_system_path(current);
    if !minimal_gui {
        for part in current.split(':') {
            push(part);
        }
    }
    if let Some(sp) = shell_path {
        for part in sp.split(':').filter(|p| !is_system_path_dir(p)) {
            push(part);
        }
    }
    for dir in well_known {
        if let Some(s) = dir.to_str() {
            push(s);
        }
    }
    if let Some(sp) = shell_path {
        for part in sp.split(':') {
            push(part);
        }
    }
    if minimal_gui {
        for part in current.split(':') {
            push(part);
        }
    }
    for std_dir in [
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ] {
        push(std_dir);
    }
    entries.join(":")
}

fn extract_delimited_path(raw: &str) -> Option<String> {
    let start = raw.rfind(PATH_START_MARKER)? + PATH_START_MARKER.len();
    let rest = &raw[start..];
    let end = rest.find(PATH_END_MARKER)?;
    let extracted = rest[..end].trim();
    (!extracted.is_empty()).then(|| extracted.to_string())
}

fn probe_login_shell_path() -> Option<String> {
    #[cfg(not(unix))]
    {
        return None;
    }
    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
            .unwrap_or_else(|| "/bin/zsh".to_string());
        let cmd_str = format!("printf '{PATH_START_MARKER}%s{PATH_END_MARKER}' \"$PATH\"");
        // Try interactive login shell first (loads ~/.zprofile AND ~/.zshrc
        // where nvm / ~/.local/bin / ~/.cargo/bin usually live), then fall back
        // to non-interactive login shell.
        for flags in ["-lic", "-lc"] {
            if let Some(found) = run_shell_probe(&shell, flags, &cmd_str) {
                return Some(found);
            }
        }
        None
    }
}

#[cfg(unix)]
fn run_shell_probe(shell: &str, flags: &str, script: &str) -> Option<String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(shell);
    cmd.args([flags, script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("TERM", "dumb");
    cmd.process_group(0);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() >= SHELL_PROBE_TIMEOUT => {
                kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => return None,
        }
    }
    let out = reader.join().ok()?;
    extract_delimited_path(&out)
}

fn discover_well_known_bin_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Some(home) = home else {
        return dirs;
    };
    for rel in [
        ".local/bin",
        ".cargo/bin",
        ".claude/local",
        ".bun/bin",
        ".npm-global/bin",
        ".volta/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        ".gemini/antigravity-cli/bin",
        ".antigravity/antigravity/bin",
    ] {
        let p = home.join(rel);
        if p.is_dir() {
            dirs.push(p);
        }
    }
    // Include nvm-managed Node bin directories (newest version first) so
    // globally installed npm CLIs like `codex` are always discoverable.
    let nvm_versions = home.join(".nvm/versions/node");
    if let Ok(rd) = std::fs::read_dir(&nvm_versions) {
        let mut bins: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path().join("bin"))
            .filter(|p| p.is_dir())
            .collect();
        bins.sort();
        bins.reverse();
        dirs.extend(bins);
    }
    dirs
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve `program` against `path_env` (expanding a leading `~/` and
/// searching `path_env` when `program` is a bare binary name like `claude`).
pub fn resolve_program(program: &str, path_env: &str) -> PathBuf {
    let trimmed = program.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    let as_path = Path::new(trimmed);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return as_path.to_path_buf();
    }
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return candidate;
        }
    }
    as_path.to_path_buf()
}

/// Tracks process-group leader PIDs currently managed by this process, so
/// shutdown can terminate them cleanly without leaving orphan agent CLIs.
struct GroupRegistry {
    active: Mutex<HashSet<u32>>,
}

impl GroupRegistry {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashSet::new()),
        }
    }

    fn register(&self, pid: u32) -> ActiveGroupGuard<'_> {
        if let Ok(mut set) = self.active.lock() {
            set.insert(pid);
        }
        ActiveGroupGuard { registry: self, pid }
    }

    fn count(&self) -> usize {
        self.active.lock().map(|s| s.len()).unwrap_or(0)
    }

    fn kill_all(&self) -> usize {
        let pids: Vec<u32> = self
            .active
            .lock()
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        for pid in &pids {
            kill_group(*pid);
        }
        pids.len()
    }
}

struct ActiveGroupGuard<'a> {
    registry: &'a GroupRegistry,
    pid: u32,
}

impl Drop for ActiveGroupGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut set) = self.registry.active.lock() {
            set.remove(&self.pid);
        }
    }
}

static ACTIVE_GROUPS: LazyLock<GroupRegistry> = LazyLock::new(GroupRegistry::new);

/// Number of child process groups currently running inside this process.
pub fn active_child_count() -> usize {
    ACTIVE_GROUPS.count()
}

/// Terminate every live child process group spawned by this process.
/// Used on desktop app exit (in-app mode) and daemon shutdown to prevent
/// orphaned worker CLIs.
pub fn kill_all_active_children() -> usize {
    ACTIVE_GROUPS.kill_all()
}

/// A fully described command line, kept as data so it can be logged,
/// persisted and asserted on in tests before anything is executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    /// Environment variables not to pass on from this process (e.g. the developer's mark).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_remove: Vec<String>,
    pub stdin: Option<String>,
    /// When the program itself exits, kill what is left of its process group
    /// (background children that would otherwise hold the output pipes open).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kill_leftovers: bool,
    /// When starting the program is refused with "Text file busy" (ETXTBSY:
    /// a file written a moment ago, still open for writing in a process
    /// forked by another thread), wait a little and try again
    /// ([`spawn_retrying_busy`]). Only the watcher's re-run scripts set this;
    /// other programs (agent CLIs) start exactly once as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retry_busy_spawn: bool,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            stdin: None,
            kill_leftovers: false,
            retry_busy_spawn: false,
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.insert(k.into(), v.into());
        self
    }

    /// Do not pass `k` on from this process's environment (an explicit `env` still wins).
    pub fn env_remove(mut self, k: impl Into<String>) -> Self {
        let k = k.into();
        if !self.env_remove.contains(&k) {
            self.env_remove.push(k);
        }
        self
    }

    pub fn stdin(mut self, input: impl Into<String>) -> Self {
        self.stdin = Some(input.into());
        self
    }

    /// Once the program exits, kill the rest of its process group: the run is
    /// over when the program is, even if a background child still holds the
    /// output pipes (re-run scripts).
    pub fn kill_leftovers(mut self, on: bool) -> Self {
        self.kill_leftovers = on;
        self
    }

    /// Retry starting the program while it is refused with "Text file busy"
    /// (see [`spawn_retrying_busy`]). Only the start is retried, never the run.
    pub fn retry_busy_spawn(mut self, on: bool) -> Self {
        self.retry_busy_spawn = on;
        self
    }

    /// Shell-like rendering for logs. Long arguments (prompts) are abbreviated.
    pub fn display(&self) -> String {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().map(|a| display_arg(a)))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub(crate) fn display_arg(a: &str) -> String {
    let short: String = if a.chars().count() > 80 {
        format!("{}…", a.chars().take(77).collect::<String>())
    } else {
        a.to_string()
    };
    if short.chars().all(|c| c.is_ascii_alphanumeric() || "-_=./:@,+".contains(c)) && !short.is_empty() {
        short
    } else {
        format!("'{}'", short.replace('\'', "'\\''").replace('\n', "⏎"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u64,
    /// With [`CommandSpec::kill_leftovers`]: processes of the group were still
    /// there when the program itself ended (they were killed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub leftovers: bool,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("failed to launch `{program}`: {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
    /// Starting the program was refused with "Text file busy" on every try
    /// ([`CommandSpec::retry_busy_spawn`]).
    #[error("failed to launch `{program}`: Text file busy（{attempts} 回試したが、起動が断られ続けた）: {source}")]
    SpawnBusy {
        program: String,
        attempts: u32,
        source: std::io::Error,
    },
}

/// How many times starting is retried after a "Text file busy" refusal.
pub const BUSY_SPAWN_RETRIES: u32 = 5;
/// The waits before each retry (50 + 100 + 200 + 400 + 800 = 1.55 s in total,
/// within 2 s).
const BUSY_SPAWN_WAITS_MS: [u64; BUSY_SPAWN_RETRIES as usize] = [50, 100, 200, 400, 800];
/// The OS error number of "Text file busy" (ETXTBSY; 26 on Linux and macOS).
#[cfg(unix)]
const ETXTBSY: i32 = 26;

/// Whether starting a program was refused because its file is busy
/// ("Text file busy": `ErrorKind::ExecutableFileBusy` / ETXTBSY).
pub fn is_text_file_busy(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::ExecutableFileBusy {
        return true;
    }
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Start something with `spawn`; when it is refused with "Text file busy",
/// call `sleep` with a short wait and try again, at most
/// [`BUSY_SPAWN_RETRIES`] times (waits under 2 s in total). Any other error
/// is returned at once without retrying. On failure the error comes with the
/// number of tries made. `spawn` and `sleep` are passed in so tests can play
/// the OS (a fake starter that refuses a few times).
pub fn spawn_retrying_busy<T>(
    mut spawn: impl FnMut() -> std::io::Result<T>,
    sleep: &mut dyn FnMut(Duration),
) -> Result<T, (std::io::Error, u32)> {
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        match spawn() {
            Ok(v) => return Ok(v),
            Err(e) if is_text_file_busy(&e) && attempts <= BUSY_SPAWN_RETRIES => {
                sleep(Duration::from_millis(BUSY_SPAWN_WAITS_MS[(attempts - 1) as usize]));
            }
            Err(e) => return Err((e, attempts)),
        }
    }
}

/// Live notification while a process started by [`run_with_progress`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessProgress {
    /// Still running; emitted every `heartbeat` interval.
    Heartbeat { elapsed: Duration },
    /// One line written to stdout (without the trailing newline).
    Stdout { line: String, elapsed: Duration },
    /// One line written to stderr (without the trailing newline).
    Stderr { line: String, elapsed: Duration },
}

/// Run `spec`, killing the whole process group after `timeout`.
/// A timeout is reported in [`ProcessOutput::timed_out`], not as an error.
pub fn run(spec: &CommandSpec, timeout: Duration) -> Result<ProcessOutput, ProcessError> {
    run_with_progress(spec, timeout, None, &mut |_| {})
}

#[derive(Debug, Clone, Copy)]
enum TimeoutPolicy {
    /// Kill after a fixed total wall-clock duration regardless of activity.
    WallClock(Duration),
    /// Kill only if no stdout/stderr activity arrives for the given idle
    /// window (`None` disables timeouts completely). Active processes that keep
    /// emitting output are never killed for wall-clock duration.
    Idle(Option<Duration>),
}

/// Like [`run`], but reports a [`ProcessProgress::Heartbeat`] every
/// `heartbeat` (if given) and each stdout / stderr line as soon as it is written.
/// `on_progress` is called on the calling thread; the returned output is
/// identical to [`run`] (stdout and stderr are still collected in full).
pub fn run_with_progress(
    spec: &CommandSpec,
    timeout: Duration,
    heartbeat: Option<Duration>,
    on_progress: &mut dyn FnMut(ProcessProgress),
) -> Result<ProcessOutput, ProcessError> {
    run_with_policy(spec, TimeoutPolicy::WallClock(timeout), heartbeat, None, on_progress)
}

/// Like [`run`], but also stops the program (and its whole process group) as soon as
/// `cancel` becomes `true`. A cancelled run is reported like a timed-out one
/// (`timed_out: true`); the caller tells them apart by looking at `cancel`.
pub fn run_cancellable(
    spec: &CommandSpec,
    timeout: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ProcessOutput, ProcessError> {
    run_with_policy(spec, TimeoutPolicy::WallClock(timeout), None, Some(cancel), &mut |_| {})
}

/// Like [`run_with_progress`], but uses an **activity-based idle timeout**
/// instead of a hard wall-clock limit: every stdout/stderr line resets the
/// inactivity timer, so a long-running coding agent that is actively making
/// progress is never killed mid-flight. Pass `None` for completely unlimited
/// execution.
pub fn run_with_idle_timeout(
    spec: &CommandSpec,
    idle_timeout: Option<Duration>,
    heartbeat: Option<Duration>,
    on_progress: &mut dyn FnMut(ProcessProgress),
) -> Result<ProcessOutput, ProcessError> {
    run_with_policy(spec, TimeoutPolicy::Idle(idle_timeout), heartbeat, None, on_progress)
}

fn run_with_policy(
    spec: &CommandSpec,
    timeout_policy: TimeoutPolicy,
    heartbeat: Option<Duration>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: &mut dyn FnMut(ProcessProgress),
) -> Result<ProcessOutput, ProcessError> {
    let effective_path: &str = match spec.env.get("PATH") {
        Some(p) => p.as_str(),
        None => runtime_path(),
    };
    let resolved_program = resolve_program(&spec.program, effective_path);
    let mut cmd = Command::new(&resolved_program);
    cmd.args(&spec.args)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", effective_path);
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    for k in &spec.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let started = Instant::now();
    let mut child = if spec.retry_busy_spawn {
        spawn_retrying_busy(|| cmd.spawn(), &mut std::thread::sleep).map_err(|(source, attempts)| {
            if is_text_file_busy(&source) {
                ProcessError::SpawnBusy {
                    program: spec.program.clone(),
                    attempts,
                    source,
                }
            } else {
                ProcessError::Spawn {
                    program: spec.program.clone(),
                    source,
                }
            }
        })?
    } else {
        cmd.spawn().map_err(|source| ProcessError::Spawn {
            program: spec.program.clone(),
            source,
        })?
    };
    let _active_guard = ACTIVE_GROUPS.register(child.id());
    if let (Some(input), Some(mut pipe)) = (spec.stdin.clone(), child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (line_tx, line_rx) = std::sync::mpsc::channel::<(bool, String)>();
    let out_tx = line_tx.clone();
    let out_reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut all = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    all.extend_from_slice(&line);
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim_end_matches(['\n', '\r']);
                    if !text.trim().is_empty() {
                        let _ = out_tx.send((false, text.to_string()));
                    }
                }
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    let err_reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut all = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    all.extend_from_slice(&line);
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim_end_matches(['\n', '\r']);
                    if !text.trim().is_empty() {
                        let _ = line_tx.send((true, text.to_string()));
                    }
                }
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    });

    let mut next_beat = heartbeat.map(|h| h.max(Duration::from_millis(10)));
    let mut last_activity = started;
    let drain = |on_progress: &mut dyn FnMut(ProcessProgress), last_activity: &mut Instant| {
        while let Ok((is_stderr, line)) = line_rx.try_recv() {
            *last_activity = Instant::now();
            let elapsed = started.elapsed();
            if is_stderr {
                on_progress(ProcessProgress::Stderr { line, elapsed });
            } else {
                on_progress(ProcessProgress::Stdout { line, elapsed });
            }
        }
    };
    let mut timed_out = false;
    let status = loop {
        drain(on_progress, &mut last_activity);
        if let (Some(due), Some(every)) = (next_beat, heartbeat) {
            let elapsed = started.elapsed();
            if elapsed >= due {
                on_progress(ProcessProgress::Heartbeat { elapsed });
                next_beat = Some(due + every.max(Duration::from_millis(10)));
            }
        }
        let exceeded = match timeout_policy {
            TimeoutPolicy::WallClock(limit) => started.elapsed() >= limit,
            TimeoutPolicy::Idle(Some(limit)) => last_activity.elapsed() >= limit,
            TimeoutPolicy::Idle(None) => false,
        } || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst));
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if exceeded => {
                timed_out = true;
                kill_group(child.id());
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    let body_elapsed = started.elapsed();
    let leftovers = !timed_out && spec.kill_leftovers && group_alive(child.id());
    if timed_out || spec.kill_leftovers {
        // Grandchildren may still hold the pipes; make sure they are gone.
        kill_group(child.id());
    }
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    drain(on_progress, &mut last_activity);
    Ok(ProcessOutput {
        exit_code: if timed_out { None } else { status.and_then(|s| s.code()) },
        stdout,
        stderr,
        timed_out,
        duration_ms: if spec.kill_leftovers { body_elapsed } else { started.elapsed() }.as_millis() as u64,
        leftovers,
    })
}

/// The OS `kill(2)` call, used directly so the answer does not depend on
/// which external `kill` program comes first on `PATH` (procps, BusyBox and
/// the BSD one read their arguments differently).
#[cfg(unix)]
mod os {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    /// `SIGKILL` is 9 on every Unix Kantoku runs on (Linux, macOS, the BSDs).
    pub const SIGKILL: i32 = 9;
    /// `EPERM` is 1 on Linux, macOS and the BSDs.
    const EPERM: i32 = 1;

    /// Send `sig` to the process group `pgid` (`kill(-pgid, sig)`).
    /// `Ok(())` when at least one process got it (or exists but is not ours:
    /// `EPERM`), `Err(())` otherwise (`ESRCH`: no such group).
    pub fn signal_group(pgid: u32, sig: i32) -> Result<(), ()> {
        let Ok(pgid) = i32::try_from(pgid) else { return Err(()) };
        if pgid <= 1 {
            // Never signal "every process" (-1) or our own group (0).
            return Err(());
        }
        // SAFETY: kill(2) takes two integers and touches no memory of ours.
        let rc = unsafe { kill(-pgid, sig) };
        if rc == 0 {
            return Ok(());
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(EPERM) => Ok(()),
            _ => Err(()),
        }
    }
}

/// Whether any process of the group `pgid` is still there (the leader has
/// already been reaped). Asks the OS directly with signal 0.
fn group_alive(pgid: u32) -> bool {
    #[cfg(unix)]
    {
        os::signal_group(pgid, 0).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
        false
    }
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = os::signal_group(pid, os::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// Run a shell command line (`sh -c`) in `cwd`.
pub fn run_shell(command: &str, cwd: &Path, timeout: Duration) -> Result<ProcessOutput, ProcessError> {
    run(&CommandSpec::new("sh").arg("-c").arg(command).cwd(cwd), timeout)
}

/// Last `max_lines` non-empty lines of `s`.
pub fn tail_lines(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy_error() -> std::io::Error {
        std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy)
    }

    #[test]
    fn text_file_busy_start_is_retried_until_the_fake_starter_lets_it_start() {
        let mut calls = 0u32;
        let mut waited = Vec::new();
        let got = spawn_retrying_busy(
            || {
                calls += 1;
                if calls <= 3 { Err(busy_error()) } else { Ok("started") }
            },
            &mut |d| waited.push(d),
        );
        assert_eq!(got.unwrap(), "started");
        assert_eq!(calls, 4, "refused 3 times, started on the 4th try");
        assert_eq!(waited.len(), 3, "waited once before each retry");
        // The OS error number counts as busy too, not only the error kind.
        #[cfg(unix)]
        assert!(is_text_file_busy(&std::io::Error::from_raw_os_error(26)));
    }

    #[test]
    fn text_file_busy_forever_gives_up_after_5_retries_within_2_seconds() {
        let mut calls = 0u32;
        let mut total = Duration::ZERO;
        let got: Result<(), _> = spawn_retrying_busy(
            || {
                calls += 1;
                Err(busy_error())
            },
            &mut |d| total += d,
        );
        let (err, attempts) = got.unwrap_err();
        assert!(is_text_file_busy(&err));
        assert_eq!(attempts, 1 + BUSY_SPAWN_RETRIES);
        assert_eq!(calls, 1 + BUSY_SPAWN_RETRIES, "at most 5 retries");
        assert!(total <= Duration::from_secs(2), "waited {total:?} in total");
        let msg = ProcessError::SpawnBusy { program: "s.sh".into(), attempts, source: err }.to_string();
        assert!(msg.contains("Text file busy"), "{msg}");
        assert!(msg.contains(&format!("{attempts} 回試した")), "{msg}");
    }

    #[test]
    fn text_file_busy_retry_does_not_retry_other_start_errors() {
        for kind in [std::io::ErrorKind::NotFound, std::io::ErrorKind::PermissionDenied] {
            let mut calls = 0u32;
            let mut waits = 0u32;
            let got: Result<(), _> = spawn_retrying_busy(
                || {
                    calls += 1;
                    Err(std::io::Error::from(kind))
                },
                &mut |_| waits += 1,
            );
            let (err, attempts) = got.unwrap_err();
            assert_eq!(err.kind(), kind);
            assert_eq!((calls, attempts, waits), (1, 1, 0), "{kind:?} is not retried");
        }
        // A missing program with the retry on is a plain start error, tried once.
        let spec = CommandSpec::new("/definitely/not/here/kantoku-xyz").retry_busy_spawn(true);
        match run(&spec, Duration::from_secs(5)) {
            Err(ProcessError::Spawn { .. }) => {}
            other => panic!("expected a plain spawn error, got {other:?}"),
        }
    }

    #[test]
    fn text_file_busy_retry_does_not_rerun_a_script_that_ran_and_failed() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let script = format!("echo x >> '{}'; exit 3", count.display());
        let spec = CommandSpec::new("sh").arg("-c").arg(script).retry_busy_spawn(true);
        let out = run(&spec, Duration::from_secs(5)).unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1, "ran exactly once");
    }

    /// On Linux, a file still open for writing cannot be executed (ETXTBSY).
    /// Close it while the start is being retried: the start then succeeds.
    #[cfg(target_os = "linux")]
    #[test]
    fn text_file_busy_on_linux_starts_once_the_writer_closes_the_file() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh.sh");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"#!/bin/sh\necho started\n").unwrap();
        file.flush().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Without the retry the start is refused while the file is open.
        let refused = Command::new(&path).stdout(Stdio::null()).spawn();
        match refused {
            Err(e) => assert!(is_text_file_busy(&e), "refused for another reason: {e}"),
            Ok(mut c) => {
                let _ = c.wait();
                panic!("a file open for writing was started");
            }
        }
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(file);
        });
        let spec = CommandSpec::new(path.to_string_lossy().into_owned()).retry_busy_spawn(true);
        let out = run(&spec, Duration::from_secs(10)).unwrap();
        closer.join().unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout.trim(), "started");
    }

    #[test]
    fn captures_output_exit_code_and_stdin() {
        let spec = CommandSpec::new("sh")
            .arg("-c")
            .arg("read x; echo \"got:$x\"; echo err >&2; exit 3")
            .stdin("hello\n");
        let out = run(&spec, Duration::from_secs(5)).unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(out.stdout.trim(), "got:hello");
        assert_eq!(out.stderr.trim(), "err");
        assert!(!out.success());
    }

    #[test]
    fn kill_leftovers_ends_the_run_when_the_program_exits() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; echo done", pid_file.display());
        let spec = CommandSpec::new("sh").arg("-c").arg(script).kill_leftovers(true);
        let started = Instant::now();
        let out = run(&spec, Duration::from_secs(20)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "did not wait for the background child");
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout.trim(), "done");
        assert!(out.leftovers, "the background child was reported as left over");
        let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        std::thread::sleep(Duration::from_millis(100));
        let alive = Command::new("kill").arg("-0").arg(&pid).stderr(Stdio::null()).status().unwrap().success();
        assert!(!alive, "background child {pid} was stopped");
    }

    #[test]
    fn no_leftovers_when_the_background_child_was_waited_for() {
        let spec = CommandSpec::new("sh").arg("-c").arg("sleep 0.1 & wait; echo done").kill_leftovers(true);
        let out = run(&spec, Duration::from_secs(20)).unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.leftovers);
    }

    #[test]
    fn timeout_kills_process_group() {
        let spec = CommandSpec::new("sh").arg("-c").arg("sleep 30 & sleep 30");
        let started = Instant::now();
        let out = run(&spec, Duration::from_millis(200)).unwrap();
        assert!(out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn idle_timeout_allows_long_active_process_but_kills_silent_hang() {
        // Active process runs ~500ms total (longer than the 250ms idle limit) while
        // printing a line every 100ms -> MUST succeed without being killed!
        let active_spec = CommandSpec::new("sh")
            .arg("-c")
            .arg("for i in 1 2 3 4 5; do echo tick-$i; sleep 0.1; done");
        let active_out =
            run_with_idle_timeout(&active_spec, Some(Duration::from_millis(300)), None, &mut |_| {}).unwrap();
        assert!(active_out.success(), "active process must not be killed by idle timeout");
        assert!(!active_out.timed_out);
        assert!(active_out.stdout.contains("tick-5"));

        // Silent hung process produces no output -> killed promptly after the idle limit.
        let hung_spec = CommandSpec::new("sh").arg("-c").arg("echo started; sleep 30");
        let started = Instant::now();
        let hung_out =
            run_with_idle_timeout(&hung_spec, Some(Duration::from_millis(200)), None, &mut |_| {}).unwrap();
        assert!(hung_out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn missing_binary_is_spawn_error() {
        assert!(run(&CommandSpec::new("/nonexistent/kantoku-bin"), Duration::from_secs(1)).is_err());
    }

    #[test]
    fn run_with_progress_reports_heartbeats_and_stderr_lines() {
        let spec = CommandSpec::new("sh")
            .arg("-c")
            .arg("echo first >&2; sleep 0.35; echo second >&2; echo out");
        let mut events = Vec::new();
        let out = run_with_progress(&spec, Duration::from_secs(5), Some(Duration::from_millis(100)), &mut |p| {
            events.push(p)
        })
        .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "out");
        assert_eq!(out.stderr, "first\nsecond\n");
        let lines: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ProcessProgress::Stderr { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(lines, ["first", "second"]);
        let out_lines: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ProcessProgress::Stdout { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(out_lines, ["out"]);
        let beats: Vec<Duration> = events
            .iter()
            .filter_map(|e| match e {
                ProcessProgress::Heartbeat { elapsed } => Some(*elapsed),
                _ => None,
            })
            .collect();
        assert!(beats.len() >= 2, "expected heartbeats, got {events:?}");
        assert!(beats.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn run_with_progress_without_heartbeat_matches_run_on_timeout() {
        let spec = CommandSpec::new("sh").arg("-c").arg("sleep 30");
        let mut beats = 0;
        let out = run_with_progress(&spec, Duration::from_millis(150), None, &mut |p| {
            if matches!(p, ProcessProgress::Heartbeat { .. }) {
                beats += 1;
            }
        })
        .unwrap();
        assert!(out.timed_out);
        assert_eq!(beats, 0);
    }

    #[test]
    fn display_abbreviates_and_quotes() {
        let spec = CommandSpec::new("claude").arg("-p").arg("a b".repeat(50));
        let d = spec.display();
        assert!(d.starts_with("claude -p '"));
        assert!(d.contains('…'));
    }

    #[test]
    fn group_registry_tracks_and_kills_only_registered_children() {
        let registry = GroupRegistry::new();
        let started = Instant::now();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().unwrap();
        let guard = registry.register(child.id());
        assert_eq!(registry.count(), 1);
        assert_eq!(registry.kill_all(), 1);
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(guard);
        assert_eq!(registry.count(), 0);
    }

    #[test]
    fn extracts_delimited_shell_path_ignoring_motd_noise() {
        let noisy = "Welcome to zsh!\nsome plugin message\n__KANTOKU_PATH_START__/opt/homebrew/bin:/Users/demo/.local/bin:/usr/bin__KANTOKU_PATH_END__\nbye\n";
        assert_eq!(
            extract_delimited_path(noisy).as_deref(),
            Some("/opt/homebrew/bin:/Users/demo/.local/bin:/usr/bin")
        );
        assert_eq!(extract_delimited_path("no markers here"), None);
    }

    #[test]
    fn merge_runtime_path_prefers_shell_when_gui_path_is_minimal_and_keeps_custom_path_first() {
        let well_known = vec![PathBuf::from("/Users/demo/.local/bin")];
        // Finder / launchd bare GUI PATH → shell PATH goes before /usr/bin.
        let gui = merge_runtime_path(
            "/usr/bin:/bin:/usr/sbin:/sbin",
            Some("/Users/demo/.nvm/versions/node/v24/bin:/opt/homebrew/bin:/usr/bin"),
            &well_known,
        );
        let gui_parts: Vec<&str> = gui.split(':').collect();
        assert_eq!(gui_parts[0], "/Users/demo/.nvm/versions/node/v24/bin");
        assert!(gui_parts.contains(&"/Users/demo/.local/bin"));
        assert!(gui_parts.iter().position(|&p| p == "/Users/demo/.local/bin").unwrap()
            < gui_parts.iter().position(|&p| p == "/usr/bin").unwrap());

        // Custom terminal / test PATH → current PATH keeps top priority.
        let cli = merge_runtime_path(
            "/tmp/custom-test-bin:/usr/bin:/bin",
            Some("/opt/homebrew/bin:/usr/bin"),
            &well_known,
        );
        let cli_parts: Vec<&str> = cli.split(':').collect();
        assert_eq!(cli_parts[0], "/tmp/custom-test-bin");
        assert!(cli_parts.contains(&"/opt/homebrew/bin"));
        assert!(cli_parts.contains(&"/Users/demo/.local/bin"));
    }

    #[test]
    fn resolve_program_finds_executable_in_enriched_path() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("my-mock-claude");
        std::fs::write(&bin, "#!/bin/sh\necho ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms).unwrap();
        }
        let path_env = format!("{}:/usr/bin:/bin", dir.path().display());
        assert_eq!(resolve_program("my-mock-claude", &path_env), bin);

        // And `run` executes a bare binary name found via PATH override.
        let out = run(&CommandSpec::new("my-mock-claude").env("PATH", path_env), Duration::from_secs(5)).unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "ok");
    }
}
