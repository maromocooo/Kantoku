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
    // 名義は自分で渡す。使う人の git の設定（CI の機械には無い）に頼らない。
    let ok = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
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
            assert!(!cfg.no_model);
            m.clone() as Arc<dyn WatchRunner>
        })
    });

    let (code, out, err) = run_cli(&["watch", "--root", repo_s, "--once"], &deps);
    assert_eq!(code, EXIT_OK, "{out}{err}");
    assert!(out.contains("合格: mock: 3/3 scenarios passed"), "{out}");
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

/// The real binary on a repository without a Daihon script: a clear "not
/// connected" result, exit 4, recorded in the repository state, still no
/// database (and no `daihon` executable is needed).
#[test]
fn watch_once_without_a_script_reports_not_connected() {
    let sb = Sandbox::new();
    let repo = temp_repo(sb.dir.path());
    let out = sb.run(&[
        "watch",
        "--root",
        repo.to_str().unwrap(),
        "--once",
        "--no-model",
    ]);
    assert_eq!(out.status.code(), Some(EXIT_NOT_CONNECTED), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("台本が見つかりません"), "{}", stdout(&out));

    let st = sb.run(&["status", "--root", repo.to_str().unwrap(), "--json"]);
    assert!(st.status.success());
    let v: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(v["targets"][0]["last_report"]["verdict"], "not_connected");
    assert_eq!(v["targets"][0]["last_report"]["runner"], "daihon-core");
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
        .args([
            "watch",
            "--root",
            repo_s,
            "--interval",
            "1m",
            "--no-model",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = ChildGuard(Some(child));

    let v = wait_status(&sb, &repo, "the first foreground tick", |v| {
        v["targets"][0]["runs"].as_u64().unwrap_or(0) >= 1
    });
    assert_eq!(v["targets"][0]["schedule"]["owner"], "foreground", "{v}");
    assert_eq!(v["targets"][0]["schedule"]["interval_secs"], 60);
    assert_eq!(v["targets"][0]["last_tick_by"], "foreground", "{v}");
    assert_eq!(v["periodic"]["registered"], true, "{v}");
    assert_eq!(v["periodic"]["watches"][0]["interval"], "1m", "{v}");
    assert!(v["periodic"]["watches"][0]["next_run_at"].is_string(), "{v}");

    // Intervals under a minute are refused.
    let short = sb.run(&["watch", "--root", repo_s, "--interval", "30s", "--foreground"]);
    assert_eq!(short.status.code(), Some(2), "{}", stderr(&short));
    assert!(stderr(&short).contains("短すぎます"), "{}", stderr(&short));

    // A second scheduler for the same target is refused.
    let dup = sb.run(&["watch", "--root", repo_s, "--interval", "1m", "--foreground"]);
    assert_eq!(dup.status.code(), Some(1));
    assert!(stderr(&dup).contains("すでに動いています"), "{}", stderr(&dup));

    let stop = sb.run(&["watch", "--root", repo_s, "--stop"]);
    assert!(stop.status.success());
    assert!(stdout(&stop).contains("停止しました"), "{}", stdout(&stop));
    let exit = guard.wait_timeout(Duration::from_secs(10)).expect("loop exits after --stop");
    assert!(exit.success());
    let v = status_json(&sb, &repo);
    assert!(v["targets"][0]["schedule"].is_null(), "{v}");
    assert_eq!(v["periodic"]["registered"], false, "{v}");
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

    let add = sb.run(&[
        "watch",
        "--root",
        repo_s,
        "--interval",
        "1h",
        "--no-model",
    ]);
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
    assert_eq!(v["periodic"]["registered"], true, "{v}");
    let w = &v["periodic"]["watches"][0];
    assert_eq!(w["owner"], "daemon", "{v}");
    assert_eq!(w["interval"], "1h", "{v}");
    assert_eq!(w["no_model"], true, "{v}");
    assert!(w["next_run_at"].is_string(), "{v}");
    assert_eq!(w["last_run_by"], "daemon", "{v}");

    let stop = sb.run(&["watch", "--root", repo_s, "--stop"]);
    assert!(stop.status.success());
    assert!(stdout(&stop).contains("デーモン"), "{}", stdout(&stop));
    assert_eq!(sb.status_json()["watches"].as_array().map(|a| a.len()), Some(0));
    let v = wait_status(&sb, &repo, "schedule released", |v| v["targets"][0]["schedule"].is_null());
    assert_eq!(v["periodic"]["registered"], false, "{v}");

    let stopped = sb.run(&["daemon", "stop"]);
    assert!(stopped.status.success(), "{}", stderr(&stopped));
}

/// The default runner is the daihon-core one: `--no-model --json` re-runs the
/// script, reports per-check results and `model_calls`, and an unchanged
/// repository is skipped (`skipped_run: true`).
#[test]
fn watch_v2_no_model_json_reports_checks_and_skips_unchanged_code() {
    let sb = Sandbox::new();
    let root = sb.dir.path().join("v2");
    let w = |rel: &str, body: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w("daihon/spec.md", "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n");
    w(
        "daihon/personas/dev.md",
        "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
    );
    w("daihon/scenarios.md", "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n");
    w(
        "daihon/scenarios/hello.md",
        "---\nid: hello\n---\n\n## 概要\nあいさつ。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `echo hi` を実行する → `hi` と出る\n  - covers: r1\n- [auto] s1-c2: `hello` を読む → 親しみがある\n  - covers: r1\n",
    );
    let project = kantoku_core::daihon::daihon_core::Project::open(&root).unwrap();
    let hash = project.script.scenario("hello").unwrap().check("s1-c1").unwrap().def_hash.clone();
    w(
        "daihon/state/scripts/hello/s1-c1.sh",
        &format!("#!/usr/bin/env bash\n# daihon-check: hello/s1-c1\n# def-hash: {hash}\nset -euo pipefail\ntest \"$(echo hi)\" = hi\n"),
    );
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let root_s = root.to_str().unwrap();

    let out = sb.cmd().env("KANTOKU_STRONG_MODEL", "none").args(["watch", "--root", root_s, "--once", "--no-model", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["skipped_run"], false, "{v}");
    assert_eq!(v["model_calls"], 0, "{v}");
    assert_eq!(v["report"]["runner"], "daihon-core", "{v}");
    let results: Vec<(String, String)> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["check"].as_str().unwrap().to_string(), c["result"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(
        results,
        vec![("s1-c1".to_string(), "passed".to_string()), ("s1-c2".to_string(), "needs_model".to_string())]
    );
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap()).unwrap();
    assert_eq!(state["checks"]["s1-c1"]["result"]["by"], "script");

    // The state file changed, the code did not: the next watch is skipped.
    let again = sb.cmd().env("KANTOKU_STRONG_MODEL", "none").args(["watch", "--root", root_s, "--once", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(v["skipped_run"], true, "{v}");
    assert_eq!(v["model_calls"], 0, "{v}");

    // Editing the script's content (a check's steps) counts as a change.
    w(
        "daihon/scenarios/hello.md",
        &std::fs::read_to_string(root.join("daihon/scenarios/hello.md")).unwrap().replace("親しみがある", "やさしい"),
    );
    let edited = sb.cmd().env("KANTOKU_STRONG_MODEL", "none").args(["watch", "--root", root_s, "--once", "--no-model", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&edited.stdout).unwrap();
    assert_eq!(v["skipped_run"], false, "{v}");
}

/// `--ignore-dependencies` verifies a scenario whose `after:` dependency is
/// not met yet (here: the dependency has a check that needs a model), instead
/// of reporting it as not verified. Without the flag it stays unverified.
#[test]
fn watch_ignore_dependencies_verifies_blocked_scenarios_too() {
    let sb = Sandbox::new();
    let root = sb.dir.path().join("v2dep");
    let w = |rel: &str, body: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w("daihon/spec.md", "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n");
    w(
        "daihon/personas/dev.md",
        "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
    );
    w(
        "daihon/scenarios.md",
        "# シナリオ一覧\n\n## シナリオ\n- `first` [P0] @dev: 先に作る\n- `second` [P0] @dev: あとで作る\n  - after: first\n",
    );
    w(
        "daihon/scenarios/first.md",
        "---\nid: first\n---\n\n## 概要\n先。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `first` を読む → 親しみがある\n  - covers: r1\n",
    );
    w(
        "daihon/scenarios/second.md",
        "---\nid: second\n---\n\n## 概要\nあと。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `false` を実行する → 終了コード 0\n  - covers: r1\n",
    );
    let project = kantoku_core::daihon::daihon_core::Project::open(&root).unwrap();
    let hash = project.script.scenario("second").unwrap().check("s1-c1").unwrap().def_hash.clone();
    w(
        "daihon/state/scripts/second/s1-c1.sh",
        &format!("#!/usr/bin/env bash\n# daihon-check: second/s1-c1\n# def-hash: {hash}\nset -euo pipefail\nfalse\n"),
    );
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let root_s = root.to_str().unwrap();
    let checks = |v: &serde_json::Value| -> Vec<(String, String, String)> {
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["scenario"].as_str().unwrap_or_default().to_string(),
                    c["check"].as_str().unwrap().to_string(),
                    c["result"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };

    let plain = sb
        .cmd()
        .env("KANTOKU_STRONG_MODEL", "none")
        .args(["watch", "--root", root_s, "--once", "--no-model", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(checks(&v), vec![("first".into(), "s1-c1".into(), "needs_model".into())], "{v}");

    let all = sb
        .cmd()
        .env("KANTOKU_STRONG_MODEL", "none")
        .args(["watch", "--root", root_s, "--once", "--no-model", "--force", "--ignore-dependencies", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(
        checks(&v),
        vec![
            ("first".into(), "s1-c1".into(), "needs_model".into()),
            ("second".into(), "s1-c1".into(), "failed".into()),
        ],
        "{v}"
    );
    assert_eq!(v["model_calls"], 0, "{v}");

    // Only for a one-off watch.
    let bad = sb.cmd().args(["watch", "--root", root_s, "--interval", "1m", "--ignore-dependencies"]).output().unwrap();
    assert_ne!(bad.status.code(), Some(EXIT_OK));
}
