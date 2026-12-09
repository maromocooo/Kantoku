//! The watch never writes home / temp / repository absolute paths into the
//! script's state (it is kept in a public repository). Mock strong model only.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use kantoku_core::watch::strong::{StrongReply, StrongVerdict};
use kantoku_core::watch::verify::SCRIPT_HAS_ABSOLUTE_PATH;
use kantoku_core::watch::{CheckResult, CoreWatchRunner, MockStrongModel, TickOutcome, VerifySummary, WatchTarget, Watcher};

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

const HELLO: &str = "---\nid: hello\n---\n\n## 概要\nあいさつを出す。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `hello` を実行する → `hi` と出る\n  - covers: r1\n- [auto] s1-c2: `hello --where` を実行する → 場所が出る\n  - covers: r1\n";

fn v2_repo(parent: &Path) -> PathBuf {
    let root = parent.join("repo");
    write(&root, "daihon/spec.md", "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n");
    write(
        &root,
        "daihon/personas/dev.md",
        "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
    );
    write(&root, "daihon/scenarios.md", "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n");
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

#[test]
fn state_files_carry_no_absolute_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let root_text = root.display().to_string();
    let mock = Arc::new(MockStrongModel::new(|req| {
        let root = req.root.display().to_string();
        Ok(match req.check.as_str() {
            // The script itself is clean, but its log names the repository
            // (`pwd`), a home directory and a temp folder; it fails.
            "s1-c1" => StrongReply {
                actor: "mock-strong".into(),
                verdict: StrongVerdict::Failed,
                summary: format!("{root} で hello を実行したが hi が出なかった"),
                script: Some(
                    "#!/usr/bin/env bash\nu=Users; v=var\necho \"cwd $(pwd)\"\necho \"config /$u/someone/.config/hello\"\n\
                     echo \"tmp /$v/folders/ab/cd12ef/T/hello.1\"\necho \"error at $(pwd)/src/main.rs\" >&2\nexit 1\n"
                        .into(),
                ),
                cause: None,
            },
            // A script naming the repository's absolute path is not placed.
            _ => StrongReply {
                actor: "mock-strong".into(),
                verdict: StrongVerdict::Passed,
                summary: "場所が出た".into(),
                script: Some(format!("#!/usr/bin/env bash\ncd {root}\necho ok\n")),
                cause: None,
            },
        })
    }));

    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c1 = s.checks.iter().find(|c| c.check == "s1-c1").unwrap();
    assert_eq!(c1.result, CheckResult::Failed, "{c1:?}");
    let c2 = s.checks.iter().find(|c| c.check == "s1-c2").unwrap();
    assert_eq!(c2.result, CheckResult::Error, "{c2:?}");
    assert!(c2.summary.as_deref().unwrap_or("").contains(SCRIPT_HAS_ABSOLUTE_PATH), "{c2:?}");
    assert!(!root.join("daihon/state/scripts/hello/s1-c2.sh").exists(), "the script with an absolute path is not placed");
    // The draft is kept as it was under `.kantoku/verify/` (not drafts/rerun/lint),
    // and the line that hit is shown redacted.
    let kept = c2.kept_draft.as_deref().expect("kept draft");
    assert!(kept.starts_with(".kantoku/verify/unplaced/hello/s1-c2-") && kept.ends_with(".sh"), "{kept}");
    let kept_text = std::fs::read_to_string(root.join(kept)).unwrap();
    assert!(kept_text.contains("# daihon-check: hello/s1-c2"), "{kept_text}");
    // The model works in the copy of the working folder: its absolute path stays as it was.
    assert!(kept_text.contains("\ncd /"), "kept as it was: {kept_text}");
    assert!(c2.hit_lines.iter().any(|l| l.contains("cd .")), "{c2:?}");
    assert!(!c2.hit_lines.iter().any(|l| l.contains(&root_text)), "{c2:?}");
    let summary = c2.summary.as_deref().unwrap_or("");
    assert!(summary.contains(kept) && !summary.contains(&root_text), "{summary}");
    assert!(root.join("daihon/state/scripts/hello/s1-c1.sh").is_file());

    let text = std::fs::read_to_string(root.join("daihon/state/scenarios/hello.json")).unwrap();
    assert!(!text.contains(&root_text), "{text}");
    if let Ok(c) = std::fs::canonicalize(&root) {
        assert!(!text.contains(&c.display().to_string()), "{text}");
    }
    if let Ok(home) = std::env::var("HOME") {
        assert!(home.len() <= 1 || !text.contains(&home), "{text}");
    }
    for bad in ["/Users/", "/home/", "/var/folders/"] {
        assert!(!text.contains(bad), "{bad} in {text}");
    }
    let st: serde_json::Value = serde_json::from_str(&text).unwrap();
    let r = &st["checks"]["s1-c1"]["result"];
    assert_eq!(r["state"], "failed");
    let log = r["evidence"]["log"].as_str().unwrap();
    assert!(log.contains("cwd ."), "{log}");
    assert!(log.contains("config ~/.config/hello"), "{log}");
    assert!(log.contains("tmp $TMPDIR/hello.1"), "{log}");
    assert!(log.contains("error at ./src/main.rs"), "{log}");
    let summary = r["evidence"]["summary"].as_str().unwrap();
    assert!(summary.contains(". で hello を実行した"), "{summary}");
}
