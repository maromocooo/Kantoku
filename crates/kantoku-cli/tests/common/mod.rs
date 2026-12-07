//! Sandbox for driving the real `kantoku` binary: every path it could touch
//! (HOME, database, daemon state dir, LaunchAgents dir, launchctl) points
//! into a temp dir, so tests never reach the user's real Kantoku.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

pub struct Sandbox {
    pub dir: tempfile::TempDir,
    pub home: PathBuf,
    pub db: PathBuf,
    pub state: PathBuf,
    pub agents: PathBuf,
    /// PIDs of daemons this test started (killed on drop if still alive).
    pub started: std::cell::RefCell<Vec<u32>>,
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("kc").tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self {
            db: dir.path().join("k.db"),
            state: dir.path().join("s"),
            agents: dir.path().join("agents"),
            home,
            dir,
            started: Default::default(),
        }
    }

    /// `kantoku` with a sandboxed environment.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_kantoku"));
        c.env("HOME", &self.home)
            .env("KANTOKU_DB_PATH", &self.db)
            .env("KANTOKU_STATE_DIR", &self.state)
            .env("KANTOKU_LAUNCH_AGENTS_DIR", &self.agents)
            .env("KANTOKU_LAUNCHD_LABEL", "com.kantoku.test")
            .env("KANTOKU_LAUNCHCTL", "none")
            // Never reach a real model from tests (tier 3 of the watch).
            .env("KANTOKU_STRONG_MODEL", "none")
            .env_remove("DAIHON_NTFY_TOPIC")
            .env_remove("KANTOKU_NTFY_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            // The tests themselves may run inside a fix loop (a developer runs them); the
            // inside-run mark of that loop is not part of what the tests look at.
            .env_remove("GEKIDAN_INSIDE_RUN");
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    pub fn status_json(&self) -> serde_json::Value {
        let out = self.run(&["daemon", "status", "--json"]);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "status --json is not JSON ({e}): {}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// Poll `daemon status` until `running == want` (or time out).
    pub fn wait_running(&self, want: bool, timeout: Duration) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let v = self.status_json();
            if v["running"].as_bool() == Some(want) || started.elapsed() > timeout {
                return v;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn remember_pid(&self, pid: u32) {
        self.started.borrow_mut().push(pid);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Ask politely first, then terminate only the daemons this test started.
        let _ = self.run(&["daemon", "stop"]);
        for pid in self.started.borrow().iter() {
            if pid_alive(*pid) {
                let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
            }
        }
    }
}

pub fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Kills (only) the child it owns if the test ends early.
pub struct ChildGuard(pub Option<Child>);

impl ChildGuard {
    pub fn wait_timeout(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let child = self.0.as_mut()?;
        let started = Instant::now();
        while started.elapsed() < timeout {
            if let Ok(Some(st)) = child.try_wait() {
                self.0 = None;
                return Some(st);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(c) = self.0.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

pub fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
