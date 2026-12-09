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

/// A draft with an absolute path is sent back within the same watch, with the
/// line that hit (masked) and the rule; the clean rewrite is placed (#82).
#[test]
fn a_draft_with_an_absolute_path_is_rewritten_within_the_same_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let seen = std::sync::Mutex::new(std::collections::HashMap::<String, usize>::new());
    let mock = Arc::new(MockStrongModel::new(move |req| {
        let n = {
            let mut m = seen.lock().unwrap();
            let e = m.entry(req.check.clone()).or_default();
            *e += 1;
            *e
        };
        let u = "Users";
        let body = if n == 1 {
            format!("#!/usr/bin/env bash\nset -euo pipefail\nP=/{u}/someone/w\nprintf '%s\\n' \"$P\" >/dev/null\necho ok\n")
        } else {
            "#!/usr/bin/env bash\nset -euo pipefail\necho ok\n".to_string()
        };
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: format!("{} の {n} 回目", req.check),
            script: Some(body),
            cause: None,
        })
    }));
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c2").unwrap();
    assert_eq!(c.result, CheckResult::Passed, "{c:?}");
    let summary = c.summary.as_deref().unwrap_or("");
    assert!(summary.contains("絶対パス") && summary.contains("書き直させた"), "{summary}");
    let placed = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c2.sh")).unwrap();
    assert!(!placed.contains("/Users/") && !placed.contains("someone"), "{placed}");
    let reqs: Vec<_> = mock.seen().into_iter().filter(|r| r.check == "s1-c2").collect();
    assert_eq!(reqs.len(), 2);
    let fb = reqs[1].lint_feedback.as_deref().unwrap();
    assert!(fb.contains("P=~/w") && fb.contains("絶対パス") && fb.contains("$HOME") && !fb.contains("someone"), "{fb}");
}

/// A draft that keeps carrying an absolute path is given up after the
/// rewrite limit, within the same watch (not left to the next watch).
#[test]
fn a_draft_that_keeps_an_absolute_path_is_given_up_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = v2_repo(dir.path());
    let mock = Arc::new(MockStrongModel::new(|_req| {
        let u = "Users";
        Ok(StrongReply {
            actor: "mock-strong".into(),
            verdict: StrongVerdict::Passed,
            summary: "絶対パス".into(),
            script: Some(format!("#!/usr/bin/env bash\nset -euo pipefail\nP=/{u}/someone/w\necho ok\n")),
            cause: None,
        })
    }));
    let s = tick(&root, CoreWatchRunner::new().with_strong(mock.clone()));
    let c = s.checks.iter().find(|c| c.check == "s1-c2").unwrap();
    assert_ne!(c.result, CheckResult::Passed, "{c:?}");
    let ex = c.rewrites_exhausted.as_ref().expect("given up");
    assert_eq!(ex.reason, kantoku_core::watch::RewriteReason::AbsPath);
    let summary = c.summary.as_deref().unwrap_or("");
    assert!(summary.contains("2 回書き直させても") && !summary.contains("次の見張り"), "{summary}");
    assert!(c.hit_lines.iter().any(|l| l.contains("P=~/w")), "{c:?}");
    assert_eq!(mock.seen().iter().filter(|r| r.check == "s1-c2").count(), 1 + kantoku_core::watch::verify::LINT_REWRITE_LIMIT);
    assert!(!root.join("daihon/state/scripts/hello/s1-c2.sh").exists());
}
