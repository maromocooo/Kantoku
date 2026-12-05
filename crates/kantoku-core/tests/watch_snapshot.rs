//! The watch, spikes and rehearsals check a copy of the working folder made at
//! the start: the working folder may change meanwhile without the result being
//! thrown away, and what the strong model / Yakusha changes in its copy is
//! still refused and never reaches the working folder. Mocks only.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use kantoku_core::agent_runs::rehearse::{rehearse, RehearseOptions, RehearseResult};
use kantoku_core::agent_runs::spike::{run_spike, SpikeRunOptions, SpikeRunResult};
use kantoku_core::notice::daihon_core::{By, CheckRecord, Evidence, Project, RecordState};
use kantoku_core::watch::snapshot;
use kantoku_core::watch::strong::{StrongReply, StrongVerdict};
use kantoku_core::watch::{AgentCliStrongModel, CheckResult, CoreWatchRunner, MockStrongModel, StrongModel, TickOutcome, WatchTarget, Watcher};
use kantoku_core::workers::{MockResponse, MockWorkerRunner, WorkerKind};

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn append(root: &Path, rel: &str, line: &str) {
    let mut t = std::fs::read_to_string(root.join(rel)).unwrap();
    t.push_str(line);
    t.push('\n');
    std::fs::write(root.join(rel), t).unwrap();
}

/// A small v2 script (like the scenario's `make.sh`) in its own repository.
fn hello_repo(parent: &Path) -> PathBuf {
    let root = parent.join("hello");
    write(&root, ".daihon.toml", "script_dir = \"daihon\"\n");
    write(&root, "daihon/spec.md", "---\ndaihon: 2\nproject: hello\n---\n\n# あいさつ\n\n## 目的\n試す。\n");
    write(
        &root,
        "daihon/personas/dev.md",
        "---\nid: dev\nname: 開発する人\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
    );
    write(
        &root,
        "daihon/scenarios.md",
        "# シナリオ一覧\n\n## シナリオ\n- `hello` [P1] @dev: あいさつを確かめる\n\n## メモ\n- 試験用\n",
    );
    write(
        &root,
        "daihon/scenarios/hello.md",
        "---\nid: hello\n---\n\n## 概要\nあいさつ。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出る\n\
         - [auto] s1-c1: `cat greeting.txt` を実行する → `hi` と出る\n  - covers: r1\n\
         - [manual:visual] s1-c2: 画面を見る → 読める\n  - covers: r1\n  - title: 読める\n",
    );
    write(
        &root,
        "daihon/spikes/hello-box.md",
        "---\nid: hello-box\ndeadline: 2999-12-31\n---\n\n## 問い\n置けるか？\n\n## 合格条件\n- p1: メモを置く → できる\n",
    );
    write(&root, "greeting.txt", "hi\n");
    write(&root, "notes.txt", "メモ\n");
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    std::fs::canonicalize(root).unwrap()
}

fn state(root: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap()).unwrap()
}

/// What a person, Sakka and the coordinator do in the working folder meanwhile.
fn edit_working_folder(root: &Path) {
    write(root, "greeting.txt", "bye\n");
    append(root, "notes.txt", "報告を追記");
    append(root, "daihon/scenarios.md", "- 最中に足したメモ");
    let mut p = Project::open(root).unwrap();
    p.record_check("hello", "s1-c2", CheckRecord::new(RecordState::Passed, By::Human).actor("owner")).unwrap();
}

fn copies_of(root: &Path) -> usize {
    snapshot::list(&snapshot::base_dir()).iter().filter(|(_, r)| Path::new(r) == root).count()
}

#[test]
fn the_working_folder_may_change_during_the_watch_and_the_result_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    let working = root.clone();
    let mock = Arc::new(MockStrongModel::new(move |req| {
        assert_ne!(req.root, working, "the strong model works in the copy");
        assert!(req.draft_path.starts_with(&req.root), "the draft goes into the copy's .kantoku/");
        edit_working_folder(&working);
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: "hi と出た".into(),
            script: Some("#!/usr/bin/env bash\ntest \"$(cat greeting.txt)\" = hi\n".into()),
            cause: None,
        })
    }));
    let w = Watcher::new(WatchTarget::new(&root, Some("hello".into())), Arc::new(CoreWatchRunner::new().with_strong(mock)))
        .skip_unchanged(false);
    let report = match w.tick(&|_| {}).unwrap() {
        TickOutcome::Ran { report } => report,
        other => panic!("did not run: {other:?}"),
    };
    let line = report.changed_during.clone().expect("the change during the watch is told");
    assert!(line.contains("最中") && line.contains("始めた時点") && line.contains("次の見張り"), "{line}");
    let v = report.verify.unwrap();
    assert!(v.snapshot);
    assert_eq!(v.checks.iter().find(|c| c.check == "s1-c1").unwrap().result, CheckResult::Passed, "{:?}", v.checks);
    let st = state(&root);
    assert_eq!(st["checks"]["s1-c1"]["result"]["state"], "passed");
    assert_eq!(st["checks"]["s1-c2"]["result"]["by"], "human", "the person's record stays");
    assert!(root.join("daihon/state/scripts/hello/s1-c1.sh").is_file());
    assert_eq!(std::fs::read_to_string(root.join("greeting.txt")).unwrap(), "bye\n");
    assert!(std::fs::read_to_string(root.join("notes.txt")).unwrap().ends_with("報告を追記\n"));
    assert_eq!(git(&root, &["worktree", "list"]).lines().count(), 1);
    assert_eq!(git(&root, &["branch"]).lines().count(), 1);
    assert_eq!(copies_of(&root), 0, "the copy is removed");

    // The next watch does not skip what changed: it checks the current `bye`.
    let next = Watcher::new(WatchTarget::new(&root, Some("hello".into())), Arc::new(CoreWatchRunner::new().no_model(true)));
    match next.tick(&|_| {}).unwrap() {
        TickOutcome::Ran { report } => assert!(report.changed_during.is_none()),
        other => panic!("skipped: {other:?}"),
    }
    assert_eq!(state(&root)["checks"]["s1-c1"]["result"]["state"], "failed");
}

#[test]
fn a_definition_changed_during_the_watch_is_recorded_with_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    let working = root.clone();
    let old_hash = Project::open(&root).unwrap().script.scenario("hello").unwrap().check("s1-c1").unwrap().def_hash.clone();
    let mock = Arc::new(MockStrongModel::scripting("test \"$(cat greeting.txt)\" = hi", StrongVerdict::Passed));
    let mock2 = mock.clone();
    let runner = CoreWatchRunner::new().with_strong(Arc::new(MockStrongModel::new(move |req| {
        let p = working.join("daihon/scenarios/hello.md");
        let t = std::fs::read_to_string(&p).unwrap().replace("`hi` と出る", "`hi` と 1 行だけ出る");
        std::fs::write(p, t).unwrap();
        mock2.verify(req)
    })));
    let w = Watcher::new(WatchTarget::new(&root, Some("hello".into())), Arc::new(runner)).skip_unchanged(false);
    w.tick(&|_| {}).unwrap();
    let rec = &state(&root)["checks"]["s1-c1"]["result"];
    assert_eq!(rec["def_hash"], old_hash.as_str(), "recorded with the definition at the start");
    let p = Project::open(&root).unwrap();
    let report = kantoku_core::notice::daihon_core::status_report(&p.script);
    let view = report.scenario("hello").unwrap();
    assert!(view.stale_checks.iter().any(|c| c == "s1-c1"), "{:?}", view.stale_checks);
}

#[test]
fn the_strong_model_changing_its_copy_is_refused_and_not_brought_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    let runner = Arc::new(MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
        stdout: "KANTOKU_VERIFY_RESULT: passed\nKANTOKU_VERIFY_SUMMARY: 変えた\n".into(),
        writes: vec![("notes.txt".into(), "fake\n".into())],
        ..Default::default()
    }));
    let strong = Arc::new(AgentCliStrongModel::new(runner, Duration::from_secs(5)));
    let w = Watcher::new(WatchTarget::new(&root, Some("hello".into())), Arc::new(CoreWatchRunner::new().with_strong(strong)))
        .skip_unchanged(false);
    let report = match w.tick(&|_| {}).unwrap() {
        TickOutcome::Ran { report } => report,
        other => panic!("did not run: {other:?}"),
    };
    let c = report.verify.unwrap().checks.into_iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c.result, CheckResult::Error);
    assert!(c.summary.unwrap().contains("結果を使いません"));
    assert_eq!(std::fs::read_to_string(root.join("notes.txt")).unwrap(), "メモ\n");
    assert!(git(&root, &["status", "--porcelain"]).lines().all(|l| l.contains("daihon/state/")));
    assert_eq!(copies_of(&root), 0);
}

#[test]
fn a_spike_keeps_its_result_and_box_when_the_working_folder_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    let working = root.clone();
    let runner = MockWorkerRunner::new(WorkerKind::Claude, move |task, _| {
        assert_ne!(task.workdir, working);
        append(&working, "notes.txt", "報告を追記");
        append(&working, "daihon/scenarios.md", "- 最中に足したメモ");
        MockResponse {
            stdout: "KANTOKU_SPIKE_RESULT: go\nKANTOKU_SPIKE_CRITERION: p1 met\nKANTOKU_SPIKE_EVIDENCE: 置けた\n".into(),
            writes: vec![("prototypes/hello-box/note.txt".into(), "note\n".into())],
            ..Default::default()
        }
    });
    let opts = SpikeRunOptions { spike: Some("hello-box".into()), force: false, timeout: Duration::from_secs(5) };
    let r = run_spike(&root, &runner, &opts).unwrap();
    let SpikeRunResult::Recorded(report) = r else { panic!("not recorded: {r:?}") };
    let text = format!("{report:?}");
    assert!(!text.contains("試作の箱の外"), "{text}");
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("daihon/state/spikes/hello-box.json")).unwrap()).unwrap();
    assert_eq!(st["result"], "go", "{st}");
    assert_eq!(std::fs::read_to_string(root.join("prototypes/hello-box/note.txt")).unwrap(), "note\n");
    assert!(std::fs::read_to_string(root.join("daihon/scenarios.md")).unwrap().ends_with("- 最中に足したメモ\n"));
    assert_eq!(copies_of(&root), 0);

    // The strong model changing the script directory in its copy: not used, nothing brought back.
    let root2 = hello_repo(&dir.path().join("second"));
    let bad = MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
        stdout: "KANTOKU_SPIKE_RESULT: go\nKANTOKU_SPIKE_CRITERION: p1 met\nKANTOKU_SPIKE_EVIDENCE: 置けた\n".into(),
        writes: vec![
            ("daihon/scenarios.md".into(), "fake\n".into()),
            ("prototypes/hello-box/note.txt".into(), "note\n".into()),
        ],
        ..Default::default()
    });
    let e = run_spike(&root2, &bad, &opts).unwrap_err();
    assert!(e.contains("結果を使いません"), "{e}");
    assert!(!root2.join("daihon/state/spikes/hello-box.json").exists());
    assert!(!root2.join("prototypes").exists());
    assert!(!std::fs::read_to_string(root2.join("daihon/scenarios.md")).unwrap().contains("fake"));
}

#[test]
fn a_rehearsal_keeps_its_record_when_the_working_folder_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    let working = root.clone();
    let runner = MockWorkerRunner::new(WorkerKind::Claude, move |task, _| {
        assert_ne!(task.workdir, working);
        append(&working, "notes.txt", "報告を追記");
        append(&working, "daihon/scenarios.md", "- 最中に足したメモ");
        MockResponse {
            stdout: "KANTOKU_REHEARSAL_OUTCOME: reached\nKANTOKU_REHEARSAL_SUMMARY: 辿り着けた\n".into(),
            ..Default::default()
        }
    });
    let opts = RehearseOptions { scenario: "hello".into(), persona: None, force: true, timeout: Duration::from_secs(5) };
    let r = rehearse(&root, &runner, &opts).unwrap();
    let RehearseResult::Recorded(report) = r else { panic!("not recorded: {r:?}") };
    let t = report.transcript.clone().expect("transcript");
    assert!(root.join(&t).is_file(), "the transcript opens from the working folder: {t}");
    assert_eq!(state(&root)["rehearsals"].as_array().unwrap().len(), 1);
    assert_eq!(copies_of(&root), 0);

    let root2 = hello_repo(&dir.path().join("second"));
    let bad = MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
        stdout: "KANTOKU_REHEARSAL_OUTCOME: reached\nKANTOKU_REHEARSAL_SUMMARY: 辿り着けた\n".into(),
        writes: vec![("daihon/scenarios.md".into(), "fake\n".into())],
        ..Default::default()
    });
    let e = rehearse(&root2, &bad, &opts).unwrap_err();
    assert!(e.contains("Yakusha が台本ディレクトリを変えたため、結果を使いません"), "{e}");
    assert!(!std::fs::read_to_string(root2.join("daihon/scenarios.md")).unwrap().contains("fake"));
}

/// Issue #48: each record the watch writes to the working folder is also put
/// into its copy, so a later check in the copy reads what the same watch has
/// recorded so far — while other changes made in the working folder meanwhile
/// (a person's record, other files) still stay out of the copy.
#[test]
fn a_later_check_in_the_copy_reads_the_records_of_the_same_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = hello_repo(dir.path());
    // s1-c3 reads the copy's record of s1-c1 and the copy's notes.txt.
    let md = root.join("daihon/scenarios/hello.md");
    let t = std::fs::read_to_string(&md).unwrap().replace(
        "  - title: 読める\n",
        "  - title: 読める\n- [auto] s1-c3: 記録を読む → s1-c1 が通っている\n  - covers: r1\n",
    );
    std::fs::write(&md, t).unwrap();
    let p = Project::open(&root).unwrap();
    let hash = |c: &str| p.script.scenario("hello").unwrap().check(c).unwrap().def_hash.clone();
    let (h1, h3) = (hash("s1-c1"), hash("s1-c3"));
    let mut p = Project::open(&root).unwrap();
    p.record_check("hello", "s1-c1", CheckRecord::new(RecordState::Failed, By::Script).actor("t").evidence(Evidence {
        script: Some("daihon/state/scripts/hello/s1-c1.sh".into()),
        exit_code: Some(1),
        summary: Some("前の回で落ちた".into()),
        ..Default::default()
    }))
        .unwrap();
    let notes = root.join("notes.txt");
    write(
        &root,
        "daihon/state/scripts/hello/s1-c1.sh",
        &format!(
            "#!/usr/bin/env bash\n# daihon-check: hello/s1-c1\n# def-hash: {h1}\nprintf 'edited\\n' >> '{}'\ntest \"$(cat greeting.txt)\" = hi\n",
            notes.display()
        ),
    );
    write(
        &root,
        "daihon/state/scripts/hello/s1-c3.sh",
        &format!(
            "#!/usr/bin/env bash\n# daihon-check: hello/s1-c3\n# def-hash: {h3}\n\
             grep -A4 '\"s1-c1\"' daihon/state/scenarios/hello.json | grep -q '\"state\": \"passed\"' || {{ echo 'NG: s1-c1'; exit 1; }}\n\
             grep -q edited notes.txt && {{ echo 'NG: notes'; exit 1; }}\n\
             grep -q '\"s1-c2\"' daihon/state/scenarios/hello.json && {{ echo 'NG: s1-c2'; exit 1; }}\n\
             echo OK\n"
        ),
    );
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "scripts"]);
    // A person records s1-c2 in the working folder while the watch runs (before s1-c1 is checked).
    let working = root.clone();
    let progress = move |line: &str| {
        if line.contains("s1-c1: 確かめています") {
            let mut p = Project::open(&working).unwrap();
            p.record_check("hello", "s1-c2", CheckRecord::new(RecordState::Passed, By::Human).actor("owner")).unwrap();
        }
    };
    let w = Watcher::new(WatchTarget::new(&root, Some("hello".into())), Arc::new(CoreWatchRunner::new().no_model(true)))
        .skip_unchanged(false);
    let report = match w.tick(&progress).unwrap() {
        TickOutcome::Ran { report } => report,
        other => panic!("did not run: {other:?}"),
    };
    let checks = report.verify.unwrap().checks;
    let result = |c: &str| checks.iter().find(|o| o.check == c).unwrap().clone();
    assert_eq!(result("s1-c1").result, CheckResult::Passed, "{checks:?}");
    assert_eq!(result("s1-c3").result, CheckResult::Passed, "{checks:?}");
    let st = state(&root);
    assert_eq!(st["checks"]["s1-c1"]["result"]["state"], "passed");
    assert_eq!(st["checks"]["s1-c3"]["result"]["state"], "passed");
    assert_eq!(st["checks"]["s1-c2"]["result"]["by"], "human", "the person's record stays in the working folder");
    assert!(std::fs::read_to_string(&notes).unwrap().contains("edited"), "the working folder was written to");
    assert_eq!(copies_of(&root), 0);
}
