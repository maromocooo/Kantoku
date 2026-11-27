//! Child-process execution with timeout, optional stdin and process-group
//! cleanup (agent CLIs spawn their own children; killing only the direct
//! child would leave the pipes open and hang the readers).

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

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
    pub stdin: Option<String>,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            stdin: None,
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

    pub fn stdin(mut self, input: impl Into<String>) -> Self {
        self.stdin = Some(input.into());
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
}

/// Live notification while a process started by [`run_with_progress`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessProgress {
    /// Still running; emitted every `heartbeat` interval.
    Heartbeat { elapsed: Duration },
    /// One line written to stderr (without the trailing newline).
    Stderr { line: String, elapsed: Duration },
}

/// Run `spec`, killing the whole process group after `timeout`.
/// A timeout is reported in [`ProcessOutput::timed_out`], not as an error.
pub fn run(spec: &CommandSpec, timeout: Duration) -> Result<ProcessOutput, ProcessError> {
    run_with_progress(spec, timeout, None, &mut |_| {})
}

/// Like [`run`], but reports a [`ProcessProgress::Heartbeat`] every
/// `heartbeat` (if given) and each stderr line as soon as it is written.
/// `on_progress` is called on the calling thread; the returned output is
/// identical to [`run`] (stderr is still collected in full).
pub fn run_with_progress(
    spec: &CommandSpec,
    timeout: Duration,
    heartbeat: Option<Duration>,
    on_progress: &mut dyn FnMut(ProcessProgress),
) -> Result<ProcessOutput, ProcessError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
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
    let mut child = cmd.spawn().map_err(|source| ProcessError::Spawn {
        program: spec.program.clone(),
        source,
    })?;
    let _active_guard = ACTIVE_GROUPS.register(child.id());
    if let (Some(input), Some(mut pipe)) = (spec.stdin.clone(), child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    let mut stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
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
                        let _ = line_tx.send(text.to_string());
                    }
                }
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    });

    let mut next_beat = heartbeat.map(|h| h.max(Duration::from_millis(10)));
    let drain = |on_progress: &mut dyn FnMut(ProcessProgress)| {
        while let Ok(line) = line_rx.try_recv() {
            on_progress(ProcessProgress::Stderr {
                line,
                elapsed: started.elapsed(),
            });
        }
    };
    let mut timed_out = false;
    let status = loop {
        drain(on_progress);
        if let (Some(due), Some(every)) = (next_beat, heartbeat) {
            let elapsed = started.elapsed();
            if elapsed >= due {
                on_progress(ProcessProgress::Heartbeat { elapsed });
                next_beat = Some(due + every.max(Duration::from_millis(10)));
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                kill_group(child.id());
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    if timed_out {
        // Grandchildren may still hold the pipes; make sure they are gone.
        kill_group(child.id());
    }
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    drain(on_progress);
    Ok(ProcessOutput {
        exit_code: if timed_out { None } else { status.and_then(|s| s.code()) },
        stdout,
        stderr,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .arg("-KILL")
            .arg(format!("-{pid}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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
    fn timeout_kills_process_group() {
        let spec = CommandSpec::new("sh").arg("-c").arg("sleep 30 & sleep 30");
        let started = Instant::now();
        let out = run(&spec, Duration::from_millis(200)).unwrap();
        assert!(out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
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
}
