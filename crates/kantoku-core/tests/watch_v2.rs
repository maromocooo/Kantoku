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
                cause: None,
            },
            _ => StrongReply {
                actor: "mock-strong".into(),
                verdict: StrongVerdict::Passed,
                summary: "出力は親しみのある言い回しだった".into(),
                script: None,
                cause: None,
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
    // The strong model verified it; the evidence is Kantoku's run of its script.
    assert_eq!(r1["by"], "model");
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
    assert_eq!(st["checks"]["s1-c1"]["result"]["by"], "model");
    assert_eq!(st["checks"]["s1-c1"]["result"]["evidence"]["exit_code"], 0);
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
            cause: None,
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

// ---------------------------------------------------------------------------
// A re-run script stricter than its definition: diagnosis and rebuild
// ---------------------------------------------------------------------------

/// s1-c1: "a line of the output has `demo`" (the definition does not ask for
/// the whole line to be `demo`); s1-c2: each line shows a date.
const LIST: &str = "---\nid: hello\n---\n\n## 概要\n一覧を出す。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 一覧\n- [auto] s1-c1: `cat list.txt` を実行する → 出力の行に `demo` がある\n  - covers: r1\n- [auto] s1-c2: `cat list.txt` を実行する → 各行に作成日時（`2026-`）が出る\n  - covers: r1\n";

/// The script written before the dates came: `grep -qx` (whole line).
const STRICT: &str = "cat list.txt | grep -qx 'demo'";
/// What a correct script checks: a line has `demo`.
const LOOSE: &str = "cat list.txt | grep -qw 'demo'";

fn def_hash(root: &Path, check: &str) -> String {
    let p = kantoku_core::notice::daihon_core::Project::open(root).unwrap();
    p.script.scenario("hello").unwrap().check(check).unwrap().def_hash.clone()
}

fn put_script(root: &Path, check: &str, body: &str) -> PathBuf {
    let hash = def_hash(root, check);
    let p = root.join(format!("daihon/state/scripts/hello/{check}.sh"));
    write(root, &format!("daihon/state/scripts/hello/{check}.sh"), &format!("#!/usr/bin/env bash\n# daihon-check: hello/{check}\n# def-hash: {hash}\nset -euo pipefail\n{body}\n"));
    p
}

/// `list.txt` says `demo`; s1-c1 has the strict script (passing for now),
/// s1-c2 checks for a date (failing). One watch without a model records both.
fn strict_repo(parent: &Path) -> PathBuf {
    let root = v2_repo(parent);
    write(&root, "daihon/scenarios/hello.md", LIST);
    write(&root, "list.txt", "demo\n");
    put_script(&root, "s1-c1", STRICT);
    put_script(&root, "s1-c2", "cat list.txt | grep -q '2026-'");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "list"]);
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(result_of(&s, "s1-c2"), CheckResult::Failed);
    root
}

/// The feature lands: each line now carries a date.
fn add_dates(root: &Path) {
    write(root, "list.txt", "demo  2026-12-02T01:00:00\n");
}

/// A strong model that blames the script and leaves `rewrite` as its rewrite.
fn blames_the_script(rewrite: &'static str) -> Arc<MockStrongModel> {
    Arc::new(MockStrongModel::new(move |req| {
        assert_eq!(req.purpose, StrongPurpose::Diagnose, "{req:?}");
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: "行全体が demo と一致することは定義にない（行に demo があればよい）".into(),
            script: Some(format!("#!/usr/bin/env bash\nset -euo pipefail\n{rewrite}\n")),
            cause: Some(kantoku_core::watch::strong::FailureCause::Script),
        })
    }))
}

fn s1c1(root: &Path) -> String {
    std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap()
}

fn record(root: &Path, check: &str) -> serde_json::Value {
    state_json(root)["checks"][check]["result"].clone()
}

#[test]
fn a_script_stricter_than_its_definition_is_rebuilt_when_the_rewrite_passes() {
    let dir = tempfile::tempdir().unwrap();
    let root = strict_repo(dir.path());
    add_dates(&root);
    let model = blames_the_script(LOOSE);
    let s = tick(&root, CoreWatchRunner::new().with_strong(model.clone()));

    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    assert_eq!(c.recorded_by.as_deref(), Some("script"));
    let rep = c.repair.as_ref().expect("marked as rebuilt");
    assert_eq!(rep.outcome, kantoku_core::watch::RepairOutcome::Replaced);
    assert!(rep.why.contains("定義にない"), "{rep:?}");
    assert!(c.summary.as_deref().unwrap().contains("スクリプトを作り直した"), "{c:?}");
    assert_eq!(result_of(&s, "s1-c2"), CheckResult::Passed);

    // The model saw the definition, the failing script, its output and exit code.
    let req = &model.seen()[0];
    assert_eq!(req.check, "s1-c1");
    assert!(req.expect.contains("`demo` がある"), "{req:?}");
    assert!(req.previous_script.as_deref().unwrap().contains("grep -qx"), "{req:?}");
    assert_eq!(req.previous_exit_code, Some(1));

    // The new script (with the header) replaced the old one, which was moved under .kantoku/.
    let body = s1c1(&root);
    assert!(body.contains("grep -qw 'demo'") && body.contains("# daihon-check: hello/s1-c1"), "{body}");
    let previous = rep.previous.clone().unwrap();
    assert!(previous.starts_with(".kantoku/watch/replaced-scripts/hello/s1-c1-"), "{previous}");
    assert!(std::fs::read_to_string(root.join(&previous)).unwrap().contains("grep -qx"));

    // The state says passed by script, with the rebuild marked in the evidence.
    let r = record(&root, "s1-c1");
    assert_eq!(r["state"], "passed");
    assert_eq!(r["by"], "script");
    assert!(r["evidence"]["summary"].as_str().unwrap().contains("スクリプトを作り直した"), "{r}");
    assert_eq!(r["evidence"]["x-kantoku-script-repair"]["previous"], previous.as_str(), "{r}");
    assert!(r["evidence"]["x-kantoku-script-repair"]["why"].as_str().unwrap().contains("定義にない"));
    let p = kantoku_core::notice::daihon_core::Project::open(&root).unwrap();
    assert_eq!(p.report.errors(), 0, "the unknown evidence key is valid");

    // .kantoku/ keeps the log of the rebuild.
    let mem: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".kantoku/watch/repairs.json")).unwrap()).unwrap();
    assert_eq!(mem["checks"]["hello/s1-c1"]["log"][0]["outcome"], "replaced", "{mem}");

    // The next watch re-runs the new script without a model.
    let s = tick(&root, CoreWatchRunner::new().with_strong(model.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(model.calls(), 1);
}

#[test]
fn a_rewrite_that_does_not_pass_replaces_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = strict_repo(dir.path());
    add_dates(&root);
    let s = tick(&root, CoreWatchRunner::new().with_strong(blames_the_script("cat list.txt | grep -qx 'demo 2026'")));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed, "{c:?}");
    assert_eq!(c.repair.as_ref().unwrap().outcome, kantoku_core::watch::RepairOutcome::RewriteFailed);
    assert!(s1c1(&root).contains(STRICT), "the old script stays");
    let r = record(&root, "s1-c1");
    assert_eq!(r["state"], "failed");
    assert!(r["evidence"]["summary"].as_str().unwrap().contains("スクリプトの作り直しを試したが通らなかった"), "{r}");
    assert!(r["evidence"].get("x-kantoku-script-repair").is_none());
    assert!(!root.join(".kantoku/watch/replaced-scripts").exists());
}

#[test]
fn a_product_at_fault_is_failed_as_before_and_no_model_rebuilds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = strict_repo(dir.path());
    // The product breaks for real: `demo` is gone from the list.
    write(&root, "list.txt", "2026-12-02\n");

    // --no-model: no diagnosis, no rebuild.
    let model = blames_the_script(LOOSE);
    let s = tick(&root, CoreWatchRunner::new().no_model(true).with_strong(model.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed);
    assert!(c.repair.is_none() && c.diagnosis.is_none(), "{c:?}");
    assert_eq!(model.calls(), 0);
    assert!(s1c1(&root).contains(STRICT));

    // A new failure (exit code changes) with a model that blames the product.
    put_script(&root, "s1-c1", &format!("{STRICT} || exit 4"));
    let product = Arc::new(MockStrongModel::new(|req| {
        assert_eq!(req.purpose, StrongPurpose::Diagnose);
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Failed,
            summary: "一覧に demo の行がない".into(),
            script: Some("#!/usr/bin/env bash\nexit 0\n".into()),
            cause: Some(kantoku_core::watch::strong::FailureCause::Product),
        })
    }));
    let s = tick(&root, CoreWatchRunner::new().with_strong(product.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed);
    assert_eq!(c.diagnosis.as_deref(), Some("一覧に demo の行がない"));
    assert!(c.repair.is_none());
    assert!(s1c1(&root).contains(STRICT), "a product failure never touches the script");
    let r = record(&root, "s1-c1");
    assert_eq!(r["state"], "failed");
    assert!(r["evidence"]["summary"].as_str().unwrap().contains("診断: 一覧に demo の行がない"), "{r}");
}

#[test]
fn rebuilding_the_same_definition_again_soon_is_refused_and_raises_a_stuck_notice() {
    let dir = tempfile::tempdir().unwrap();
    let root = strict_repo(dir.path());
    add_dates(&root);
    let model = blames_the_script(LOOSE);
    let s = tick(&root, CoreWatchRunner::new().with_strong(model.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);

    // The rebuilt script turns out wrong again in the next watch.
    put_script(&root, "s1-c1", "cat list.txt | grep -qx 'demo  2026-12-01T01:00:00'");
    let s = tick(&root, CoreWatchRunner::new().with_strong(model.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed, "{c:?}");
    let rep = c.repair.as_ref().unwrap();
    assert_eq!(rep.outcome, kantoku_core::watch::RepairOutcome::Limited);
    assert_eq!(rep.recent_repairs, 1);
    assert!(c.summary.as_deref().unwrap().contains("作り直しが続いている"), "{c:?}");
    assert!(s1c1(&root).contains("2026-12-01"), "not rebuilt");
    assert_eq!(model.calls(), 2);
    assert!(!s.stuck_notices.is_empty(), "a stuck notice right away: {s:?}");
    let notices = std::fs::read_to_string(root.join(".kantoku/notifications.jsonl")).unwrap();
    assert!(notices.contains("作り直しが続いた"), "{notices}");
}

#[test]
fn the_fix_loop_rebuilds_a_script_broken_by_the_new_feature() {
    use kantoku_core::agent_runs::fix::{run_fix, FixOptions, FixOutcome};
    use kantoku_core::workers::{MockResponse, MockWorkerRunner, WorkerKind};

    let dir = tempfile::tempdir().unwrap();
    let root = strict_repo(dir.path());
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "watched"]);
    // The developer adds the dates (s1-c2), which breaks the strict s1-c1 script.
    let dev = MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
        stdout: "KANTOKU_SUMMARY: 一覧の各行に作成日時を出した\n".into(),
        writes: vec![("list.txt".into(), "demo  2026-12-02T01:00:00\n".into())],
        ..Default::default()
    });
    let model = blames_the_script(LOOSE);
    let watch = Arc::new(CoreWatchRunner::new().with_strong(model.clone()));
    let opts = FixOptions {
        scenario: Some("hello".into()),
        dry_run: false,
        yes: true,
        max_retries: 2,
        timeout: std::time::Duration::from_secs(30),
        pending_blocker: None,
    };
    let out = run_fix(&root, &dev, watch, &opts, &mut |_| true, &|_| {}).unwrap();
    match out {
        FixOutcome::Resolved { attempts, .. } => {
            assert_eq!(attempts.len(), 1, "{attempts:?}");
            assert_eq!(attempts[0].repaired_scripts.len(), 1, "{attempts:?}");
            assert!(attempts[0].repaired_scripts[0].starts_with("s1-c1: "), "{attempts:?}");
        }
        other => panic!("not resolved: {other:?}"),
    }
    assert_eq!(record(&root, "s1-c1")["state"], "passed");
    assert_eq!(record(&root, "s1-c2")["state"], "passed");
    assert!(s1c1(&root).contains(LOOSE));
}

// --- The model-free check of scripts written by the strong model ------------

/// `x=ok; echo "「$x」"` (bad) or `echo "「${x}」"` (good), built so this file
/// itself does not carry the bad form literally.
fn kagi_body(good: bool) -> String {
    let d = '$';
    let var = if good { format!("{d}{{x}}") } else { format!("{d}x") };
    format!("#!/usr/bin/env bash\nset -euo pipefail\nx=ok\necho \"「{var}」\"\n")
}

/// Writes the bad form for the first `bad` calls per check, then the good one.
fn lint_mock(bad: usize, purpose: StrongPurpose) -> Arc<MockStrongModel> {
    let seen = std::sync::Mutex::new(std::collections::HashMap::<String, usize>::new());
    Arc::new(MockStrongModel::new(move |req| {
        let n = {
            let mut m = seen.lock().unwrap();
            let e = m.entry(req.check.clone()).or_default();
            *e += 1;
            *e
        };
        assert_eq!(req.purpose, purpose);
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} の {n} 回目", req.check),
            script: Some(kagi_body(n > bad)),
            cause: (purpose == StrongPurpose::Diagnose).then_some(kantoku_core::watch::strong::FailureCause::Script),
        })
    }))
}

#[test]
fn a_script_failing_the_lint_is_rewritten_before_it_is_placed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = lint_mock(1, StrongPurpose::FirstVerify);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("検査に引っかかった") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 2);
    assert!(s1[0].lint_feedback.is_none());
    let fb = s1[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains(kagi_body(false).lines().nth(3).unwrap()) && fb.contains("${名前}"), "{fb}");
    let body = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(body.contains(kagi_body(true).lines().nth(3).unwrap()), "{body}");
    assert_eq!(s.strong_calls, 4, "two checks, one rewrite each");
}

#[test]
fn a_script_that_keeps_failing_the_lint_is_given_up_and_never_passed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = lint_mock(usize::MAX, StrongPurpose::FirstVerify);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_ne!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("検査に通らなかった") && summary.contains(kagi_body(false).lines().nth(3).unwrap()), "{summary}");
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c1").count(), 1 + kantoku_core::watch::verify::LINT_REWRITE_LIMIT);
    assert!(!root.join("daihon/state/scripts/hello/s1-c1.sh").exists());
    let state = root.join("daihon/state/scenarios/hello.json");
    assert!(!state.exists() || state_json(&root)["checks"]["s1-c1"]["result"].is_null(), "nothing recorded");
    // Given up: raised as stuck (notice and finding), once per check.
    let ex = c.rewrites_exhausted.as_ref().expect("exhausted");
    assert_eq!(ex.reason, kantoku_core::watch::RewriteReason::Lint);
    assert_eq!(ex.drafts.len(), 1 + kantoku_core::watch::verify::LINT_REWRITE_LIMIT);
    assert_stuck_for(&root, "s1-c1", &["書き直", "検査に通らなかった", kagi_body(false).lines().nth(3).unwrap()]);
}

/// A stuck notice (`.kantoku/notifications.jsonl`) whose body has `words`,
/// and a stuck finding for `check`.
fn assert_stuck_for(root: &Path, check: &str, words: &[&str]) {
    let notices = std::fs::read_to_string(root.join(".kantoku/notifications.jsonl")).expect("notifications.jsonl");
    let found = notices.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).any(|n| {
        let body = n["body"].as_str().unwrap_or_default();
        n["kind"] == "stuck" && body.contains(check) && words.iter().all(|w| body.contains(w))
    });
    assert!(found, "{notices}");
    let findings = root.join("daihon/state/findings");
    let ok = std::fs::read_dir(&findings).unwrap().flatten().any(|e| {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(e.path()).unwrap()).unwrap();
        v["kind"] == "stuck" && v["check"] == check
    });
    assert!(ok, "no stuck finding for {check}");
}

/// A script that relies on what the previous run left (`mkdir` of a fixed
/// folder) for the first `once` calls per check, then one with a new
/// temporary folder each run.
fn residue_mock(once: usize, residue: PathBuf) -> Arc<MockStrongModel> {
    let seen = std::sync::Mutex::new(std::collections::HashMap::<String, usize>::new());
    Arc::new(MockStrongModel::new(move |req| {
        let n = {
            let mut m = seen.lock().unwrap();
            let e = m.entry(req.check.clone()).or_default();
            *e += 1;
            *e
        };
        let body = if n <= once {
            format!("set -euo pipefail\nmkdir {}/{}-{n}\necho ok\n", residue.display(), req.check)
        } else {
            "set -euo pipefail\nd=\"$(mktemp -d)\"\ntrap 'rm -rf \"${d}\"' EXIT\nmkdir \"${d}/work\"\necho ok\n".into()
        };
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} の {n} 回目", req.check),
            script: Some(format!("#!/usr/bin/env bash\n{body}")),
            cause: None,
        })
    }))
}

#[test]
fn a_script_whose_two_runs_differ_is_rewritten_before_it_is_placed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let residue = tempfile::tempdir().unwrap();
    let mock = residue_mock(1, residue.path().to_path_buf());
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("2 回走らせた結果が違った") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 2);
    assert!(kantoku_core::watch::strong::agent_prompt(&s1[0]).contains("残りに頼らない"));
    let fb = s1[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("終了コード 0") && fb.contains("終了コード 1") && fb.contains("File exists"), "{fb}");
    let body = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(body.contains("mktemp -d") && !body.contains("mkdir /"), "{body}");
}

#[test]
fn a_script_whose_two_runs_keep_differing_is_given_up_and_raised_as_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let residue = tempfile::tempdir().unwrap();
    let mock = residue_mock(usize::MAX, residue.path().to_path_buf());
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_ne!(c.result, CheckResult::Passed, "{c:?}");
    assert!(c.summary.as_deref().unwrap().contains("同じにならなかった"), "{c:?}");
    assert_eq!(c.rewrites_exhausted.as_ref().unwrap().reason, kantoku_core::watch::RewriteReason::Rerun);
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c1").count(), 1 + kantoku_core::watch::verify::LINT_REWRITE_LIMIT);
    assert!(!root.join("daihon/state/scripts/hello/s1-c1.sh").exists());
    assert_stuck_for(&root, "s1-c1", &["書き直", "続けて 2 回走らせた結果が同じにならなかった"]);
}

#[test]
fn a_diagnosis_rewrite_is_linted_too_and_a_new_reason_is_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    tick(&root, CoreWatchRunner::new().with_strong(first_verify_mock()));
    let script = root.join("daihon/state/scripts/hello/s1-c1.sh");
    let header: String = std::fs::read_to_string(&script).unwrap().lines().take(3).collect::<Vec<_>>().join("\n");

    // Same exit code, different reason: diagnosed again.
    let unknown = Arc::new(MockStrongModel::new(|_| {
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Failed,
            summary: "判断できない".into(),
            script: None,
            cause: Some(kantoku_core::watch::strong::FailureCause::Unknown),
        })
    }));
    std::fs::write(&script, format!("{header}\necho 'まだ作っていない' >&2\nexit 1\n")).unwrap();
    tick(&root, CoreWatchRunner::new().with_strong(unknown.clone()));
    tick(&root, CoreWatchRunner::new().with_strong(unknown.clone()));
    assert_eq!(unknown.calls(), 1, "same code and reason: not diagnosed again");
    std::fs::write(&script, format!("{header}\necho 'x: unbound variable' >&2\nexit 1\n")).unwrap();
    let s = tick(&root, CoreWatchRunner::new().with_strong(unknown.clone()));
    assert_eq!(unknown.calls(), 2, "same code, new reason: diagnosed");
    assert!(unknown.seen()[1].previous_log.as_deref().unwrap().contains("unbound variable"));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Failed);

    // The rewrite from a diagnosis goes through the lint as well.
    std::fs::write(&script, format!("{header}\necho 'もう一度落とす' >&2\nexit 1\n")).unwrap();
    let mock = lint_mock(1, StrongPurpose::Diagnose);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    assert!(c.summary.as_deref().unwrap().contains("書き直させた"), "{c:?}");
    assert_eq!(mock.calls(), 2);
    let body = std::fs::read_to_string(&script).unwrap();
    assert!(body.contains(kagi_body(true).lines().nth(3).unwrap()), "{body}");
}

/// The strong model writes, for s1-c1, the body `bodies[n-1]` on its n-th
/// call (the last one from then on); other checks get no script.
fn bodies_mock(bodies: Vec<String>) -> Arc<MockStrongModel> {
    let seen = std::sync::Mutex::new(0usize);
    Arc::new(MockStrongModel::new(move |req| {
        let script = (req.check == "s1-c1").then(|| {
            let mut n = seen.lock().unwrap();
            *n += 1;
            format!("#!/usr/bin/env bash\n{}\n", bodies[(*n - 1).min(bodies.len() - 1)])
        });
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} を確かめた", req.check),
            script,
            cause: None,
        })
    }))
}

#[test]
fn a_script_slower_than_the_limit_before_placing_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    write(&root, ".kantoku/scripts.json", "{\"pre_place_timeout_secs\": 1}\n");
    let mock = bodies_mock(vec!["set -euo pipefail\nsleep 2\necho ok".into(), "set -euo pipefail\necho ok".into()]);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("時間が上限を超えた") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 2);
    let prompt = kantoku_core::watch::strong::agent_prompt(&s1[0]);
    for w in ["出力の口", "見張り番", kantoku_core::watch::limits::REAL_MODEL_MARK] {
        assert!(prompt.contains(w), "{w}");
    }
    let fb = s1[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("上限: 1 秒") && fb.contains("2.0 秒") && fb.contains("出力の口"), "{fb}");
    let body = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(!body.contains("sleep"), "{body}");
}

#[test]
fn a_script_over_the_per_script_limit_is_stopped_and_failed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    tick(&root, CoreWatchRunner::new().with_strong(first_verify_mock()));
    put_script(&root, "s1-c1", "sleep 30\necho ok");
    write(&root, ".kantoku/scripts.json", "{\"script_timeout_secs\": 1}\n");
    let started = std::time::Instant::now();
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed, "{c:?}");
    assert!(c.summary.as_deref().unwrap().contains("時間切れ（上限 1 秒）"), "{c:?}");
    assert_eq!(record(&root, "s1-c1")["state"], "failed");
}

#[test]
fn a_background_child_left_running_does_not_hold_the_watch_and_the_draft_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = bodies_mock(vec!["set -euo pipefail\nsleep 60 &\necho ok".into(), "set -euo pipefail\necho ok".into()]);
    let started = std::time::Instant::now();
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("裏にプロセスが残った") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 2);
    let fb = s1[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("裏にプロセスが残っていた") && fb.contains("スクリプトの終わりまでに全部止める"), "{fb}");
    let body = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(!body.contains("sleep"), "{body}");
}

#[test]
fn a_script_that_keeps_leaving_processes_behind_is_given_up_and_raised_as_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let pids = tempfile::tempdir().unwrap();
    let pid_file = pids.path().join("bg.pids");
    let mock = bodies_mock(vec![format!("set -euo pipefail\nsleep 60 &\necho \"${{!}}\" >> '{}'\necho ok", pid_file.display())]);
    let started = std::time::Instant::now();
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert!(started.elapsed() < std::time::Duration::from_secs(30), "{:?}", started.elapsed());
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_ne!(c.result, CheckResult::Passed, "{c:?}");
    assert_eq!(c.rewrites_exhausted.as_ref().unwrap().reason, kantoku_core::watch::RewriteReason::Leftover);
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c1").count(), 1 + kantoku_core::watch::verify::LINT_REWRITE_LIMIT);
    assert!(!root.join("daihon/state/scripts/hello/s1-c1.sh").exists());
    assert_stuck_for(&root, "s1-c1", &["書き直", "裏にプロセスが残った"]);
    std::thread::sleep(std::time::Duration::from_millis(100));
    for pid in std::fs::read_to_string(&pid_file).unwrap().lines() {
        let alive = std::process::Command::new("kill").arg("-0").arg(pid).stderr(std::process::Stdio::null()).status().unwrap().success();
        assert!(!alive, "background child {pid} was stopped");
    }
}

#[test]
fn a_script_marked_as_calling_a_real_model_runs_once_before_placing() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mark = kantoku_core::watch::limits::REAL_MODEL_MARK;
    // A second run in a row would fail (`File exists`). The scripts run in a copy of the
    // working folder (removed after the watch), so the marks go to a folder outside it,
    // named by an environment variable (a script with an absolute path is not placed).
    let marks = dir.path().join("marks");
    std::env::set_var("KANTOKU_TEST_REAL_MODEL_MARKS", &marks);
    let mock = bodies_mock(vec![format!(
        "{mark}\nset -euo pipefail\nmkdir -p \"$KANTOKU_TEST_REAL_MODEL_MARKS\"\nmkdir \"$KANTOKU_TEST_REAL_MODEL_MARKS/once\"\necho ok"
    )]);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c1").count(), 1);
    assert_eq!(std::fs::read_dir(&marks).unwrap().count(), 1);
    let body = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(body.lines().any(|l| l == mark), "{body}");
}

/// s1-c1's script fails with `まだ作っていない` until `ready` exists, then
/// runs `body`. One watch without a model records it failed.
fn failing_until_ready(root: &Path, ready: &Path, body: &str) {
    put_script(root, "s1-c1", &format!("[ -f {} ] || {{ echo 'まだ作っていない' >&2; exit 1; }}\n{body}", ready.display()));
    let s = tick(root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Failed);
    assert_eq!(record(root, "s1-c1")["state"], "failed");
}

#[test]
fn a_first_pass_is_run_once_more_and_a_later_pass_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let tmp = tempfile::tempdir().unwrap();
    let (ready, count) = (tmp.path().join("ready"), tmp.path().join("count"));
    failing_until_ready(&root, &ready, &format!("echo run >> {}\necho ok", count.display()));
    std::fs::write(&ready, "").unwrap();
    let lines = || std::fs::read_to_string(&count).unwrap().lines().count();
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    assert!(c.summary.as_deref().unwrap().contains("初めて通ったので、続けてもう 1 回"), "{c:?}");
    assert_eq!(lines(), 2);
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(lines(), 3);
}

#[test]
fn a_failed_run_right_after_a_first_pass_fails_the_check_without_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    failing_until_ready(&root, &ready, &format!("mkdir {}/residue\necho ok", tmp.path().display()));
    std::fs::write(&ready, "").unwrap();
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Failed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    for w in ["初めて通ったあと", "2 回目が落ちた", "書き方の落ち", "File exists"] {
        assert!(summary.contains(w), "{w}: {summary}");
    }
    let rec = record(&root, "s1-c1");
    assert_eq!(rec["state"], "failed");
    assert!(rec["evidence"][kantoku_core::watch::verify::EVIDENCE_FIRST_PASS_KEY].is_object(), "{rec}");
}

#[test]
fn a_failed_run_right_after_a_first_pass_is_rewritten_without_a_diagnosis() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    failing_until_ready(&root, &ready, &format!("mkdir {}/residue\necho ok", tmp.path().display()));
    std::fs::write(&ready, "").unwrap();
    let mock = bodies_mock(vec!["set -euo pipefail\nd=\"$(mktemp -d)\"\ntrap 'rm -rf \"${d}\"' EXIT\necho ok".into()]);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("初めて通ったあと") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 1, "{s1:?}");
    assert_eq!(s1[0].purpose, StrongPurpose::Regenerate);
    let prompt = kantoku_core::watch::strong::agent_prompt(&s1[0]);
    for w in ["初めて通った", "2 回目", "終了コード 0", "終了コード 1", "File exists", "続けて何度走らせても同じ結果"] {
        assert!(prompt.contains(w), "{w}");
    }
    let body = s1c1(&root);
    assert!(body.contains("mktemp -d") && !body.contains("residue"), "{body}");
}

#[test]
fn a_first_pass_of_a_script_marked_as_calling_a_real_model_runs_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    let mark = kantoku_core::watch::limits::REAL_MODEL_MARK;
    failing_until_ready(&root, &ready, &format!("{mark}\nmkdir {}/once\necho ok", tmp.path().display()));
    std::fs::write(&ready, "").unwrap();
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert!(tmp.path().join("once").is_dir());
}

// ---------------------------------------------------------------------------
// script-keep-mark: a script that drops the agent mark DAIHON_AGENT
// ---------------------------------------------------------------------------

#[test]
fn a_draft_that_drops_the_agent_mark_is_rewritten_before_it_is_placed() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = bodies_mock(vec![
        "set -euo pipefail\nunset DAIHON_AGENT\necho ok".into(),
        "set -euo pipefail\necho ok".into(),
    ]);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("目印 DAIHON_AGENT を外す書き方") && summary.contains("書き直させた"), "{summary}");
    let s1: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(s1.len(), 2);
    let first = kantoku_core::watch::strong::agent_prompt(&s1[0]);
    assert!(first.lines().any(|l| l.contains("DAIHON_AGENT") && l.contains("77")), "{first}");
    let fb = s1[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("unset DAIHON_AGENT") && fb.lines().any(|l| l.contains("DAIHON_AGENT") && l.contains("77")), "{fb}");
    let body = s1c1(&root);
    assert!(!body.contains("unset"), "{body}");
}

#[test]
fn a_draft_that_sets_or_reads_the_mark_is_placed_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = bodies_mock(vec![
        "set -euo pipefail\nDAIHON_AGENT=outer-test true\n[ -n \"${DAIHON_AGENT:-}\" ] || true\necho ok".into(),
    ]);
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert_eq!(result_of(&s, "s1-c1"), CheckResult::Passed);
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c1").count(), 1, "no rewrite");
    assert!(s1c1(&root).contains("DAIHON_AGENT=outer-test"));
}

/// The placed s1-c1 script drops the mark (and would leave `ran` behind).
fn placed_mark_repo(parent: &Path) -> (PathBuf, PathBuf) {
    let root = v2_repo(parent);
    let ran = parent.join("ran");
    put_script(&root, "s1-c1", &format!("env -u DAIHON_AGENT true\ntouch '{}'\necho ok", ran.display()));
    put_script(&root, "s2-c1", "DAIHON_AGENT=outer-test true\necho ok");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "scripts"]);
    (root, ran)
}

#[test]
fn a_placed_script_that_drops_the_mark_is_not_run_without_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let (root, ran) = placed_mark_repo(dir.path());
    let s = tick(&root, CoreWatchRunner::new().no_model(true));
    assert!(!ran.exists(), "the script that drops the mark never ran");
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::NeedsModel, "{c:?}");
    let summary = c.summary.as_deref().unwrap();
    assert!(summary.contains("目印 DAIHON_AGENT を外す書き方") && summary.contains("走らせなかった"), "{summary}");
    assert!(summary.contains("env -u DAIHON_AGENT true"), "{summary}");
    assert_eq!(result_of(&s, "s2-c1"), CheckResult::Passed, "a non-empty value runs");
    assert!(record(&root, "s1-c1").is_null(), "the record is left alone");

    // `--no-record` does not run it either.
    let r = kantoku_core::watch::rerun_only::rerun_without_record(
        &root,
        Some("hello"),
        kantoku_core::watch::rerun_only::DEFAULT_SCRIPT_TIMEOUT,
        &|_| {},
    )
    .unwrap();
    assert!(!ran.exists());
    let c = r.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, kantoku_core::watch::rerun_only::RerunResult::NotRun);
    let reason = c.reason.as_deref().unwrap();
    assert!(reason.contains("目印 DAIHON_AGENT を外す書き方") && reason.contains("env -u DAIHON_AGENT"), "{reason}");
    let c2 = r.checks.iter().find(|c| c.check == "s2-c1").unwrap();
    assert_eq!(c2.result, kantoku_core::watch::rerun_only::RerunResult::Passed);
}

#[test]
fn a_placed_script_that_drops_the_mark_is_rebuilt_by_the_strong_model() {
    let dir = tempfile::tempdir().unwrap();
    let (root, ran) = placed_mark_repo(dir.path());
    let mock = Arc::new(MockStrongModel::new(|req| {
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} を確かめた", req.check),
            script: Some("#!/usr/bin/env bash\nset -euo pipefail\necho ok\n".into()),
            cause: None,
        })
    }));
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    assert!(!ran.exists(), "the script that drops the mark never ran");
    let c = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    assert!(c.summary.as_deref().unwrap().contains("目印 DAIHON_AGENT を外す書き方"), "{c:?}");
    let seen: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c1").collect();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].purpose, StrongPurpose::Regenerate);
    let fb = seen[0].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("env -u DAIHON_AGENT true") && fb.lines().any(|l| l.contains("DAIHON_AGENT") && l.contains("77")), "{fb}");
    assert!(!s1c1(&root).contains("env -u"), "replaced");
    let backups = root.join(".kantoku/watch/replaced-scripts/hello");
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1, "the old script was moved away");
    assert_eq!(record(&root, "s1-c1")["state"], "passed");
}

/// Stuck findings placed by the watch in `daihon/state/findings/`.
fn stuck_findings(root: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(root.join("daihon/state/findings"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().trim_end_matches(".json").to_string()).collect())
        .unwrap_or_default();
    ids.retain(|id| id.contains("-hello-stuck-"));
    ids.sort();
    ids
}

fn stuck_notice_count(root: &Path) -> usize {
    std::fs::read_to_string(root.join(".kantoku/notifications.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|l| serde_json::from_str::<serde_json::Value>(l).is_ok_and(|v| v["kind"] == "stuck"))
        .count()
}

/// The watch keys its stuck notice by the oldest failing record, which moves
/// once the history is full. Simulate that by moving the key in the ledger.
fn move_watch_keys(root: &Path) {
    let p = root.join(kantoku_core::notice::LEDGER_FILE);
    let body = std::fs::read_to_string(&p).unwrap().replace("stuck:watch/hello/", "stuck:watch/hello/older-");
    std::fs::write(&p, body).unwrap();
}

#[test]
fn a_watch_stuck_finding_is_not_repeated_until_triaged() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    write(&root, ".kantoku/notices.json", "{\"stuck\": {\"enabled\": true, \"unresolved_minutes\": 0}}\n");
    put_script(&root, "s1-c1", "exit 1");
    let runner = || CoreWatchRunner::new().no_model(true);

    tick(&root, runner());
    let s = tick(&root, runner());
    assert_eq!(stuck_findings(&root).len(), 1, "{s:?}");
    assert_eq!(stuck_notice_count(&root), 1);
    let first = stuck_findings(&root)[0].clone();

    // The key moves (the oldest record was replaced): still the one finding.
    move_watch_keys(&root);
    let s = tick(&root, runner());
    assert_eq!(stuck_findings(&root), vec![first.clone()], "{s:?}");
    assert_eq!(stuck_notice_count(&root), 1);
    assert_eq!(s.stuck_held.len(), 1, "{s:?}");
    assert_eq!(s.stuck_held[0].scenario, "hello");
    assert_eq!(s.stuck_held[0].findings, vec![first.clone()]);
    assert!(s.stuck_notices.iter().any(|l| l.contains(&first) && l.contains("新しい知らせは出していない")), "{s:?}");

    // Triaged: at most one more, and then held again.
    let triage = std::fs::read_to_string(root.join("daihon/triage.md")).unwrap_or_else(|_| "# 仕分け\n\n".into());
    write(&root, "daihon/triage.md", &format!("{triage}\n- `{first}` [declined] hello: 試しの仕分け\n"));
    move_watch_keys(&root);
    tick(&root, runner());
    move_watch_keys(&root);
    let s = tick(&root, runner());
    let all = stuck_findings(&root);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(stuck_notice_count(&root), 2);
    assert_eq!(s.stuck_held.len(), 1, "{s:?}");
    assert_eq!(s.stuck_held[0].findings, vec![all[1].clone()]);
}
