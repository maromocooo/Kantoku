//! `kantoku watch` / `kantoku status` on a bare repository: no database, no
//! project registration, no app.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{stderr, stdout, ChildGuard, Sandbox};
use kantoku_cli::{CliDeps, RunnerConfig, EXIT_NOT_CONNECTED, EXIT_OK};
use kantoku_core::watch::{RunnerOutput, WatchRequest, WatchRunner, WatchVerdict};

struct MockRunner {
    calls: AtomicUsize,
}

impl WatchRunner for MockRunner {
    fn name(&self) -> &str {
        "mock"
    }
    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(req.state_dir.ends_with(".kantoku"));
        RunnerOutput::new(WatchVerdict::Passed, "mock: 3/3 scenarios passed")
    }
}

fn git(root: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A throwaway Git repository with one source file.
fn temp_repo(parent: &Path) -> std::path::PathBuf {
    let root = parent.join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    git(&root, &["init", "-q"]);
    root
}

fn run_cli(args: &[&str], deps: &CliDeps) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut argv = vec!["kantoku"];
    argv.extend_from_slice(args);
    let code = kantoku_cli::run(argv, deps, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn find_db_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "db") {
                found.push(p);
            }
        }
    }
    found
}

/// `kantoku watch --root <repo> --once` with a mock WatchRunner: runs, then
/// skips while the code is unchanged, runs again with --force and after an
/// edit — all without a database.
#[test]
fn watch_once_runs_without_a_database_and_skips_unchanged_code() {
    let dir = tempfile::Builder::new().prefix("kw").tempdir().unwrap();
    let repo = temp_repo(dir.path());
    let repo_s = repo.to_str().unwrap();
    let daemon_state = dir.path().join("no-daemon");
    let daemon_s = daemon_state.to_str().unwrap();
    let mock = Arc::new(MockRunner {
        calls: AtomicUsize::new(0),
    });
    let deps = CliDeps::with_runner({
        let m = mock.clone();
        Arc::new(move |cfg: &RunnerConfig| {
            assert_eq!(cfg.daihon_bin, "daihon");
            m.clone() as Arc<dyn WatchRunner>
        })
    });

    let (code, out, err) = run_cli(&["watch", "--root", repo_s, "--once"], &deps);
    assert_eq!(code, EXIT_OK, "{out}{err}");
    assert!(out.contains("合格（mock）: mock: 3/3 scenarios passed"), "{out}");
    assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
    assert!(repo.join(".kantoku/watch/state.json").is_file());
    assert_eq!(
        std::fs::read_to_string(repo.join(".kantoku/.gitignore")).unwrap().lines().last(),
        Some("*"),
        ".kantoku ignores itself"
    );

    let (code, out, _) = run_cli(&["watch", "--root", repo_s, "--once", "--json"], &deps);
    assert_eq!(code, EXIT_OK);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["outcome"], "skipped_unchanged", "{out}");
    assert_eq!(mock.calls.load(Ordering::SeqCst), 1, "unchanged code is not re-watched");

    let (code, _, _) = run_cli(&["watch", "--root", repo_s, "--once", "--force"], &deps);
    assert_eq!(code, EXIT_OK);
    assert_eq!(mock.calls.load(Ordering::SeqCst), 2, "--force runs anyway");

    std::fs::write(repo.join("src/main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
    let (code, out, _) = run_cli(&["watch", "--root", repo_s, "--once"], &deps);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("合格"), "{out}");
    assert_eq!(mock.calls.load(Ordering::SeqCst), 3, "an edit triggers a new watch");

    let (code, out, _) = run_cli(
        &["status", "--root", repo_s, "--json", "--daemon-state-dir", daemon_s],
        &deps,
    );
    assert_eq!(code, EXIT_OK);
    let st: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(st["initialized"], true);
    assert_eq!(st["targets"][0]["key"], "all");
    assert_eq!(st["targets"][0]["runs"], 3);
    assert_eq!(st["targets"][0]["skips"], 1);
    assert_eq!(st["targets"][0]["changed_since_last_run"], false);
    assert_eq!(st["targets"][0]["last_report"]["runner"], "mock");
    assert_eq!(st["daemon_pid"], serde_json::Value::Null);

    let (code, text, _) = run_cli(&["status", "--root", repo_s, "--daemon-state-dir", daemon_s], &deps);
    assert_eq!(code, EXIT_OK);
    assert!(text.contains("前回からのコード変更: なし"), "{text}");
    assert!(text.contains("デーモン: 停止中"), "{text}");

    assert!(find_db_files(dir.path()).is_empty(), "no database is created");
}

/// The real binary without `daihon`: a clear "not connected" result, exit 4,
/// recorded in the repository state, still no database.
#[test]
fn watch_once_without_daihon_reports_not_connected() {
    let sb = Sandbox::new();
    let repo = temp_repo(sb.dir.path());
    let out = sb.run(&[
        "watch",
        "--root",
        repo.to_str().unwrap(),
        "--once",
        "--daihon-bin",
        "/nonexistent/daihon",
    ]);
    assert_eq!(out.status.code(), Some(EXIT_NOT_CONNECTED), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("見張りの本体は未接続です"), "{}", stdout(&out));

    let st = sb.run(&["status", "--root", repo.to_str().unwrap(), "--json"]);
    assert!(st.status.success());
    let v: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(v["targets"][0]["last_report"]["verdict"], "not_connected");
    assert_eq!(v["targets"][0]["last_report"]["runner"], "daihon-cli");
    assert_eq!(v["targets"][0]["changed_since_last_run"], serde_json::Value::Null);
    assert!(!sb.db.exists(), "watch does not create the database");
}

fn status_json(sb: &Sandbox, repo: &Path) -> serde_json::Value {
    let out = sb.run(&["status", "--root", repo.to_str().unwrap(), "--json"]);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn wait_status(sb: &Sandbox, repo: &Path, what: &str, f: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let v = status_json(sb, repo);
        if f(&v) {
            return v;
        }
        assert!(started.elapsed() < Duration::from_secs(15), "timed out waiting for {what}: {v}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// No daemon: `--interval` runs a foreground loop (one scheduler per
/// target) until `kantoku watch --stop`.
#[test]
fn foreground_interval_loop_runs_until_stopped() {
    let sb = Sandbox::new();
    let repo = temp_repo(sb.dir.path());
    let repo_s = repo.to_str().unwrap();
    let child = sb
        .cmd()
        .args(["watch", "--root", repo_s, "--interval", "1s", "--daihon-bin", "/nonexistent/daihon"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = ChildGuard(Some(child));

    let v = wait_status(&sb, &repo, "two foreground ticks", |v| {
        v["targets"][0]["runs"].as_u64().unwrap_or(0) >= 2
    });
    assert_eq!(v["targets"][0]["schedule"]["owner"], "foreground", "{v}");
    assert_eq!(v["targets"][0]["schedule"]["interval_secs"], 1);

    // A second scheduler for the same target is refused.
    let dup = sb.run(&["watch", "--root", repo_s, "--interval", "1s", "--foreground"]);
    assert_eq!(dup.status.code(), Some(1));
    assert!(stderr(&dup).contains("すでに動いています"), "{}", stderr(&dup));

    let stop = sb.run(&["watch", "--root", repo_s, "--stop"]);
    assert!(stop.status.success());
    assert!(stdout(&stop).contains("停止しました"), "{}", stdout(&stop));
    let exit = guard.wait_timeout(Duration::from_secs(10)).expect("loop exits after --stop");
    assert!(exit.success());
    let v = status_json(&sb, &repo);
    assert!(v["targets"][0]["schedule"].is_null(), "{v}");
}

/// With a daemon running, `--interval` hands the periodic watch to the
/// daemon (one daemon for plans and watches); `--stop` takes it back.
#[test]
fn interval_watch_is_taken_over_by_a_running_daemon() {
    let sb = Sandbox::new();
    let repo = temp_repo(sb.dir.path());
    let repo_s = repo.to_str().unwrap();
    let start = sb.run(&["daemon", "start", "--json"]);
    assert!(start.status.success(), "{}", stderr(&start));
    let d: serde_json::Value = serde_json::from_slice(&start.stdout).unwrap();
    let pid = d["pid"].as_u64().unwrap();
    sb.remember_pid(pid as u32);

    let add = sb.run(&["watch", "--root", repo_s, "--interval", "1h", "--daihon-bin", "/nonexistent/daihon"]);
    assert!(add.status.success(), "{}", stderr(&add));
    assert!(stdout(&add).contains(&format!("デーモン（pid {pid}）が定期見張りを引き受けました")), "{}", stdout(&add));

    let ds = sb.status_json();
    assert_eq!(ds["watches"].as_array().map(|a| a.len()), Some(1), "{ds}");
    assert_eq!(ds["watches"][0]["spec"]["interval_secs"], 3600);

    let v = wait_status(&sb, &repo, "the daemon's first tick", |v| {
        !v["targets"][0]["last_report"].is_null()
    });
    assert_eq!(v["targets"][0]["schedule"]["owner"], "daemon", "{v}");
    assert_eq!(v["targets"][0]["schedule"]["pid"].as_u64(), Some(pid));
    assert_eq!(v["targets"][0]["last_report"]["verdict"], "not_connected");
    assert_eq!(v["daemon_pid"].as_u64(), Some(pid));

    let stop = sb.run(&["watch", "--root", repo_s, "--stop"]);
    assert!(stop.status.success());
    assert!(stdout(&stop).contains("デーモン"), "{}", stdout(&stop));
    assert_eq!(sb.status_json()["watches"].as_array().map(|a| a.len()), Some(0));
    wait_status(&sb, &repo, "schedule released", |v| v["targets"][0]["schedule"].is_null());

    let stopped = sb.run(&["daemon", "stop"]);
    assert!(stopped.status.success(), "{}", stderr(&stopped));
}
