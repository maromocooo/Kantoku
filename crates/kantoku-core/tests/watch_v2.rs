//! The daihon-core watch runner end to end on small v2 / v1 scripts, with a
//! mock strong model (no real model is ever called).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use kantoku_core::watch::strong::{StrongPurpose, StrongReply, StrongVerdict};
use kantoku_core::watch::{
    CheckResult, CoreWatchRunner, MockStrongModel, TickOutcome, VerifySummary, WatchTarget, Watcher,
};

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

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

const HELLO: &str = "---\nid: hello\n---\n\n## 概要\nあいさつを出す。\n\n## 要件\n- r1: 出る\n- r2: 見える\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `echo hi` を実行する → `hi` と出る\n  - covers: r1\n- [manual:visual] s1-c2: 画面を見る → 読める\n  - covers: r2\n\n### Step 2: 気持ち\n- [auto] s2-c1: `hello` の出力を読む → 親しみがある\n  - covers: r1\n";

/// A v2 script in its own git repository.
fn v2_repo(parent: &Path) -> PathBuf {
    let root = parent.join("repo");
    write(&root, "daihon/spec.md", "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n");
    write(
        &root,
        "daihon/personas/dev.md",
        "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
    );
    write(
        &root,
        "daihon/scenarios.md",
        "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n- `later` [P1] @dev: あとで\n  - after: hello\n\n## 見送り\n- `nope`: やらない\n  - reason: 要らない\n",
    );
    write(&root, "daihon/scenarios/hello.md", HELLO);
    write(&root, "src/main.rs", "fn main() {}\n");
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    root
}

fn tick(root: &Path, runner: CoreWatchRunner) -> VerifySummary {
    let w = Watcher::new(WatchTarget::new(root, None), Arc::new(runner)).skip_unchanged(false);
    match w.tick(&|_| {}).unwrap() {
        TickOutcome::Ran { report } => report.verify.expect("daihon-core runner reports checks"),
        other => panic!("did not run: {other:?}"),
    }
}

fn result_of(s: &VerifySummary, check: &str) -> CheckResult {
    s.checks
        .iter()
        .find(|c| c.check == check)
        .unwrap_or_else(|| panic!("{check} not in {:?}", s.checks))
        .result
}

fn state_json(root: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap()).unwrap()
}

/// s1-c1 gets a script, s2-c1 cannot be scripted (the model's observation).
fn first_verify_mock() -> Arc<MockStrongModel> {
    Arc::new(MockStrongModel::new(|req| {
        Ok(match req.check.as_str() {
            "s1-c1" => StrongReply {
                actor: "mock-strong".into(),
                verdict: StrongVerdict::Passed,
                summary: "echo hi を実行し hi が出た".into(),
                // No header on purpose: Kantoku adds it.
                script: Some("#!/usr/bin/env bash\nset -euo pipefail\nout=\"$(echo hi)\"\ntest \"$out\" = hi\necho \"$out\"\n".into()),
            },
            _ => StrongReply {
                actor: "mock-strong".into(),
                verdict: StrongVerdict::Passed,
                summary: "出力は親しみのある言い回しだった".into(),
                script: None,
            },
        })
    }))
}

#[test]
fn first_run_scripts_with_the_strong_model_and_the_second_needs_no_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = first_verify_mock();

    let first = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(first.script_version, "v2");
    assert_eq!(result_of(&first, "s1-c1"), CheckResult::Passed);
    assert_eq!(result_of(&first, "s2-c1"), CheckResult::Passed);
    assert!(first.checks.iter().all(|c| c.check != "s1-c2"), "manual checks are not verified by the watch");
    assert_eq!(first.strong_calls, 2);
    assert_eq!(first.model_calls, 2, "heuristic judge calls are not model calls");
    assert!(first.not_verified.iter().any(|n| n.scenario == "later"), "{:?}", first.not_verified);
    assert!(mock.seen().iter().all(|r| r.purpose == StrongPurpose::FirstVerify));

    // Kantoku wrote the script (with the header) and ran it itself.
    let script = root.join("daihon/state/scripts/hello/s1-c1.sh");
    let body = std::fs::read_to_string(&script).unwrap();
    assert!(body.lines().nth(1).unwrap().starts_with("# daihon-check: hello/s1-c1"), "{body}");
    assert!(body.contains("# def-hash: sha256:"), "{body}");
    let st = state_json(&root);
    let r1 = &st["checks"]["s1-c1"]["result"];
    assert_eq!(r1["state"], "passed");
    assert_eq!(r1["by"], "script");
    assert_eq!(r1["actor"], "mock-strong");
    assert_eq!(r1["evidence"]["exit_code"], 0);
    assert_eq!(r1["evidence"]["script"], "daihon/state/scripts/hello/s1-c1.sh");
    assert_eq!(r1["evidence"]["log"], "hi");
    let r2 = &st["checks"]["s2-c1"]["result"];
    assert_eq!(r2["by"], "model");
    assert_eq!(r2["actor"], "mock-strong");
    assert_eq!(r2["evidence"]["summary"], "出力は親しみのある言い回しだった");
    assert!(st["checks"].get("s1-c2").is_none(), "the manual check is untouched");

    // Second run: the script is re-run without any model; s2-c1 (no script,
    // passed, nothing changed) is kept by the judge.
    let second = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(second.model_calls, 0, "{second:?}");
    assert_eq!(mock.calls(), 2, "the strong model is not called again");
    assert_eq!(result_of(&second, "s1-c1"), CheckResult::Passed);
    assert_eq!(second.checks[0].recorded_by.as_deref(), Some("script"));
    assert_eq!(result_of(&second, "s2-c1"), CheckResult::Kept);
    let st = state_json(&root);
    assert_eq!(st["checks"]["s1-c1"]["history"].as_array().unwrap().len(), 1, "the previous result moved to history");

    // Only state/ and .kantoku/ were written; .kantoku ignores itself.
    let porcelain = Command::new("git").args(["status", "--porcelain"]).current_dir(&root).output().unwrap();
    let text = String::from_utf8_lossy(&porcelain.stdout);
    assert!(text.lines().all(|l| l[3..].starts_with("daihon/state/")), "{text}");
}

#[test]
fn no_model_reports_needs_model_and_leaves_the_state_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = first_verify_mock();
    let s = tick(&root, CoreWatchRunner::new().no_model(true).with_strong(mock.clone()));
    assert!(s.no_model);
    assert_eq!(s.model_calls, 0);
    assert_eq!(mock.calls(), 0, "--no-model never calls the strong model");
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::NeedsModel);
    assert_eq!(result_of(&s, "s2-c1"), CheckResult::NeedsModel);
    assert!(!root.join("daihon/state/scenarios/hello.json").exists());
}

#[test]
fn stale_scripts_are_not_used_and_are_regenerated_by_the_strong_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    tick(&root, CoreWatchRunner::new().with_strong(first_verify_mock()));
    // The check's steps change: the old script is for another definition.
    write(&root, "daihon/scenarios/hello.md", &HELLO.replace("`hi` と出る", "1 行目に `hi` と出る"));
    let before = std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap();

    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::StaleScript);
    assert_eq!(
        std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap(),
        before,
        "nothing recorded from a stale script"
    );

    let regen = Arc::new(MockStrongModel::scripting("echo hi | head -n 1 | grep -qx hi", StrongVerdict::Passed));
    let s = tick(&root, CoreWatchRunner::new().with_strong(regen.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(regen.seen()[0].purpose, StrongPurpose::Regenerate);
    let st = state_json(&root);
    assert_eq!(st["checks"]["s1-c1"]["result"]["by"], "script");
}

#[test]
fn failing_and_unrunnable_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    tick(&root, CoreWatchRunner::new().with_strong(first_verify_mock()));
    let script = root.join("daihon/state/scripts/hello/s1-c1.sh");
    let header: String = std::fs::read_to_string(&script).unwrap().lines().take(3).collect::<Vec<_>>().join("\n");

    // A failure is recorded with its exit code and reason, and diagnosed once.
    std::fs::write(&script, format!("{header}\necho 'no greeting' >&2\nexit 3\n")).unwrap();
    let diag = Arc::new(MockStrongModel::new(|req| {
        assert_eq!(req.purpose, StrongPurpose::Diagnose);
        assert!(req.previous_log.as_deref().unwrap_or("").contains("no greeting"));
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Failed,
            summary: "echo が消えている".into(),
            script: None,
        })
    }));
    let s = tick(&root, CoreWatchRunner::new().with_strong(diag.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed);
    assert_eq!(c.exit_code, Some(3));
    assert_eq!(c.diagnosis.as_deref(), Some("echo が消えている"));
    let r = &state_json(&root)["checks"]["s1-c1"]["result"];
    assert_eq!(r["state"], "failed");
    assert_eq!(r["by"], "script");
    assert_eq!(r["evidence"]["exit_code"], 3);
    assert!(r["evidence"]["summary"].as_str().unwrap().contains("no greeting"), "{r}");
    let s = tick(&root, CoreWatchRunner::new().with_strong(diag.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Failed);
    assert_eq!(diag.calls(), 1, "the same failure is not diagnosed again");

    // Exit 77: cannot run here, nothing recorded.
    std::fs::write(&script, format!("{header}\nexit 77\n")).unwrap();
    let before = std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap();
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Skipped);
    assert_eq!(std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap(), before);
}

#[test]
fn v1_scripts_are_verified_and_written_back_into_the_scenario_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("v1");
    write(
        &root,
        "scenarios/01-greet.md",
        "---\nid: greet\ntitle: \"あいさつ\"\npriority: P0\nstatus: pending\nlast_checked_at: null\nlast_checked_by: null\ntags: []\n---\n\n## 概要\nあいさつ。\n\n## ステップ\n\n### Step 1: 出す\n- status: pending\n\n- [ ] [auto] s1-c1: `echo hi` で hi が出る\n- [ ] [manual] s1-c2: 目で見る\n",
    );
    git(&root, &["init", "-q"]);
    let mock = Arc::new(MockStrongModel::scripting("echo hi | grep -qx hi", StrongVerdict::Passed));
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(s.script_version, "v1");
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    let text = std::fs::read_to_string(root.join("scenarios/01-greet.md")).unwrap();
    assert!(text.contains("- [x] [auto] s1-c1:"), "{text}");
    assert!(text.contains("- [ ] [manual] s1-c2:"), "{text}");
    // The second run re-runs the script without the model.
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(s.model_calls, 0);
    assert_eq!(mock.calls(), 1);
}
