//! The desktop app's watch (`run_daihon_watch`) runs Kantoku's own
//! daihon-core runner in-process — no `daihon` executable — on Daihon's v2
//! example (`tests/fixtures/daihon/v2-example`, a copy of Daihon's
//! `examples/v2`) and on a v1 script, with a mock strong model (no real model
//! is ever called).

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use common::{copy_dir, daihon_fixture};
use kantoku_core::app_state::AppState;
use kantoku_core::memory::MemoryStore;
use kantoku_core::orchestrator::NullSink;
use kantoku_core::watch::strong::{StrongReply, StrongVerdict};
use kantoku_core::watch::{CheckResult, CoreWatchRunner, MockStrongModel, WatchVerdict};

fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn repo_from(fixture: &Path, parent: &Path) -> PathBuf {
    let root = parent.join("repo");
    copy_dir(fixture, &root);
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    root
}

fn app(root: &Path, state_dir: &Path, runner: CoreWatchRunner) -> AppState {
    let state = AppState::new(MemoryStore::open_in_memory().unwrap(), state_dir).with_watch_runner(Arc::new(runner));
    state
        .with_store(|s| s.upsert_project("demo", Some(&root.to_string_lossy()), None).map_err(|e| e.to_string()))
        .unwrap();
    state
}

#[test]
fn the_app_watch_records_script_results_in_the_v2_state_without_the_daihon_binary() {
    let dir = tempfile::tempdir().unwrap();
    let root = repo_from(&daihon_fixture("v2-example"), dir.path());
    // `s1-c3` has no result and no script yet: the strong model verifies it
    // first and leaves a script, which Kantoku runs and records `by: model`
    // (the model as the actor, the script run as the evidence).
    let mock = Arc::new(MockStrongModel::new(|req| {
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} を確かめた", req.check),
            script: Some("#!/usr/bin/env bash\nset -euo pipefail\nprintf 'newer\\nolder\\n'\n".into()),
            cause: None,
        })
    }));
    let state = app(&root, &dir.path().join("state"), CoreWatchRunner::new().with_strong(mock.clone()));

    let out = state
        .run_daihon_watch(&root.to_string_lossy(), Some("session-start".into()), Arc::new(NullSink))
        .unwrap();
    assert!(out.completed, "{out:?}");
    assert_eq!(out.runner, "daihon-core");
    assert_ne!(out.verdict, Some(WatchVerdict::NotConnected));
    let verify = out.report.as_ref().and_then(|r| r.verify.clone()).expect("per-check results");
    assert_eq!(verify.script_version, "v2");
    let c3 = verify.checks.iter().find(|c| c.check == "s1-c3").expect("s1-c3 verified");
    assert_eq!(c3.result, CheckResult::Passed, "{c3:?}");
    assert!(mock.calls() >= 1);
    assert!(out.changes.iter().any(|c| c.scenario_id == "session-start"), "{:?}", out.changes);

    // The result is in the script's state file, `by: model`, with today's time.
    let st: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("daihon/state/scenarios/session-start.json")).unwrap(),
    )
    .unwrap();
    let r = &st["checks"]["s1-c3"]["result"];
    assert_eq!(r["state"], "passed", "{st:#}");
    assert_eq!(r["by"], "model");
    assert_eq!(r["actor"], "mock-strong");
    assert_eq!(r["evidence"]["exit_code"], 0);
    assert_eq!(r["evidence"]["script"], "daihon/state/scripts/session-start/s1-c3.sh");
    assert!(r["at"].as_str().unwrap().starts_with(&chrono::Utc::now().format("%Y-").to_string()));
    assert!(root.join("daihon/state/scripts/session-start/s1-c3.sh").is_file());

    // The run is in the watch state like every other watch, started by the app.
    let status = kantoku_core::watch::status(&root);
    let target = status.targets.iter().find(|t| t.scenario.as_deref() == Some("session-start")).unwrap();
    assert_eq!(target.last_tick_by, Some(kantoku_core::watch::RunTrigger::App));

    // The snapshot the app shows reads the same results (through daihon-core).
    let snap = kantoku_core::daihon::DaihonClient::new(&root).snapshot().unwrap();
    let s = snap.scenario("session-start").unwrap();
    let check = s.steps.iter().flat_map(|st| &st.checks).find(|c| c.id == "s1-c3").unwrap();
    assert_eq!(check.state, kantoku_core::daihon::CheckState::Passed);
}

#[test]
fn the_app_watch_still_works_on_a_v1_script() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("scenarios")).unwrap();
    std::fs::write(
        src.join("scenarios/01-greet.md"),
        "---\nid: greet\ntitle: \"あいさつ\"\npriority: P0\nstatus: pending\nlast_checked_at: null\nlast_checked_by: null\ntags: []\n---\n\n## 概要\nあいさつ。\n\n## ステップ\n\n### Step 1: 出す\n- status: pending\n\n- [ ] [auto] s1-c1: `echo hi` で hi が出る\n",
    )
    .unwrap();
    let root = repo_from(&src, dir.path());
    let mock = Arc::new(MockStrongModel::scripting("echo hi | grep -qx hi", StrongVerdict::Passed));
    let state = app(&root, &dir.path().join("state"), CoreWatchRunner::new().with_strong(mock));

    let out = state.run_daihon_watch(&root.to_string_lossy(), None, Arc::new(NullSink)).unwrap();
    assert!(out.completed, "{out:?}");
    let text = std::fs::read_to_string(root.join("scenarios/01-greet.md")).unwrap();
    assert!(text.contains("- [x] [auto] s1-c1:"), "{text}");
    let greet = out.changes.iter().find(|c| c.scenario_id == "greet").expect("status change");
    assert_eq!(greet.from.as_deref(), Some("pending"));
    assert_eq!(greet.to, "passed");
    assert!(out.note().contains("greet: pending → passed"), "{}", out.note());
}
