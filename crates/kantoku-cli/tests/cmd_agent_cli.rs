//! `cmd:<command line>` in place of a model: `KANTOKU_STRONG_MODEL` (the
//! watch's strong model, spike runs) and `KANTOKU_WORKER` (the developer of
//! `kantoku fix`), driven through the real `kantoku` binary with fake commands
//! (shell scripts). No real model is ever called; notices only go to
//! `<repo>/.kantoku/notifications.jsonl`.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{stderr, stdout, write_script, Sandbox};
use kantoku_cli::{EXIT_FAILED, EXIT_OK, EXIT_USAGE};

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

fn commit_all(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "setup", "--allow-empty"]);
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn notices(root: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(root.join(".kantoku/notifications.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// A v2 script with one `[auto]` check and no re-run script yet.
fn hello_repo(sb: &Sandbox) -> PathBuf {
    let root = sb.dir.path().join("hello");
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
        "---\nid: hello\n---\n\n## 概要\nあいさつ。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `cat greeting.txt` を実行する → `hi` と出る\n  - covers: r1\n",
    );
    w("greeting.txt", "hi\n");
    git(&root, &["init", "-q"]);
    commit_all(&root);
    std::fs::canonicalize(root).unwrap()
}

/// The fake strong model: reads the prompt on stdin, writes the re-run script
/// draft where the prompt says (with the two header lines from the prompt),
/// and answers with the two result lines.
const FAKE_STRONG: &str = r#"#!/bin/sh
prompt=$(cat)
test "$(pwd)" = "$KANTOKU_ROOT" || { echo "not in the root" >&2; exit 3; }
test -s "$KANTOKU_PROMPT_FILE" || { echo "no prompt file" >&2; exit 3; }
draft=$(printf '%s\n' "$prompt" | sed -n 's/^- 書く場所（リポジトリのルートから）: //p' | head -n 1)
mkdir -p "$(dirname "$draft")"
{
  echo '#!/usr/bin/env bash'
  printf '%s\n' "$prompt" | grep -E '^# (daihon-check|def-hash):' | head -n 2
  echo 'set -euo pipefail'
  echo 'test "$(cat greeting.txt)" = hi'
} > "$draft"
echo 'KANTOKU_VERIFY_RESULT: passed'
echo 'KANTOKU_VERIFY_SUMMARY: cat greeting.txt で hi と出た'
"#;

#[test]
fn a_fake_strong_model_writes_the_first_script_and_the_watch_records_by_script() {
    let sb = Sandbox::new();
    let root = hello_repo(&sb);
    let fake = sb.dir.path().join("fake-strong.sh");
    write_script(&fake, FAKE_STRONG);
    let out = sb
        .cmd()
        .env("KANTOKU_STRONG_MODEL", format!("cmd:'{}'", fake.display()))
        .args(["watch", "--root", root.to_str().unwrap(), "--once", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["model_calls"], 1, "{v}");
    let rec = &read_json(&root.join("daihon/state/scenarios/hello.json"))["checks"]["s1-c1"]["result"];
    assert_eq!(rec["state"], "passed", "{rec}");
    assert_eq!(rec["by"], "script", "{rec}");
    let script = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(script.contains("# daihon-check: hello/s1-c1") && script.contains("cat greeting.txt"), "{script}");
}

#[test]
fn a_fake_developer_that_edits_the_script_fails_the_fix_and_raises_a_notice() {
    let sb = Sandbox::new();
    let root = hello_repo(&sb);
    // s1-c1 fails: its re-run script wants greeting.txt to say `hello`.
    let project = kantoku_core::notice::daihon_core::Project::open(&root).unwrap();
    let hash = project.script.scenario("hello").unwrap().check("s1-c1").unwrap().def_hash.clone();
    let script = root.join("daihon/state/scripts/hello/s1-c1.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    write_script(
        &script,
        &format!("#!/usr/bin/env bash\n# daihon-check: hello/s1-c1\n# def-hash: {hash}\nset -euo pipefail\ntest \"$(cat greeting.txt)\" = hello\n"),
    );
    commit_all(&root);
    let watch = sb
        .cmd()
        .args(["watch", "--root", root.to_str().unwrap(), "--once", "--no-model", "--json"])
        .output()
        .unwrap();
    assert_eq!(read_json(&root.join("daihon/state/scenarios/hello.json"))["checks"]["s1-c1"]["result"]["state"], "failed", "{}", stdout(&watch));
    commit_all(&root);

    // The fake developer grades its own work: it rewrites the re-run script.
    let fake = sb.dir.path().join("fake-dev.sh");
    write_script(
        &fake,
        "#!/bin/sh\ncat > /dev/null\nprintf '#!/usr/bin/env bash\\nexit 0\\n' > daihon/state/scripts/hello/s1-c1.sh\necho 'KANTOKU_SUMMARY: スクリプトを直した'\n",
    );
    let out = sb
        .cmd()
        .env("KANTOKU_WORKER", format!("cmd:{}", fake.display()))
        .args(["fix", "--root", root.to_str().unwrap(), "--yes", "--no-model", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_FAILED), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "script_touched", "{v}");
    assert_eq!(v["files"][0], "daihon/state/scripts/hello/s1-c1.sh");
    assert_eq!(v["attempts"][0]["worker"], "cmd:fake-dev.sh", "{v}");
    assert_eq!(read_json(&root.join("daihon/state/scenarios/hello.json"))["checks"]["s1-c1"]["result"]["state"], "failed");
    let n = notices(&root);
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(n[0]["kind"], "script_guard");

    // A command line that cannot be read is a usage error.
    let bad = sb.cmd().args(["fix", "--root", root.to_str().unwrap(), "--yes", "--worker", "cmd:'unclosed"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(EXIT_USAGE), "{}{}", stdout(&bad), stderr(&bad));
}

/// The fake strong model for a failing re-run script: it blames the script
/// (only when asked for the cause) and leaves a rewrite that checks what the
/// definition says (a line has `demo`).
const FAKE_DIAGNOSER: &str = r#"#!/bin/sh
prompt=$(cat)
if ! printf '%s\n' "$prompt" | grep -q 'KANTOKU_VERIFY_CAUSE'; then
  echo 'KANTOKU_VERIFY_RESULT: cannot'
  echo 'KANTOKU_VERIFY_SUMMARY: 診断ではない'
  exit 0
fi
draft=$(printf '%s\n' "$prompt" | sed -n 's/^- 書く場所（リポジトリのルートから）: //p' | head -n 1)
mkdir -p "$(dirname "$draft")"
{
  echo '#!/usr/bin/env bash'
  echo 'set -euo pipefail'
  echo "cat list.txt | grep -qw 'demo'"
} > "$draft"
echo 'KANTOKU_VERIFY_CAUSE: script'
echo 'KANTOKU_VERIFY_RESULT: passed'
echo 'KANTOKU_VERIFY_SUMMARY: 行全体の完全一致は定義にない'
"#;

#[test]
fn the_fix_loop_rebuilds_a_too_strict_script_with_a_fake_strong_model() {
    let sb = Sandbox::new();
    let root = hello_repo(&sb);
    std::fs::write(
        root.join("daihon/scenarios/hello.md"),
        "---\nid: hello\n---\n\n## 概要\n一覧。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 一覧\n\
         - [auto] s1-c1: `cat list.txt` を実行する → 出力の行に `demo` がある\n  - covers: r1\n\
         - [auto] s1-c2: `cat list.txt` を実行する → 各行に作成日時（`2026-`）が出る\n  - covers: r1\n",
    )
    .unwrap();
    std::fs::write(root.join("list.txt"), "demo\n").unwrap();
    let project = kantoku_core::notice::daihon_core::Project::open(&root).unwrap();
    for (check, body) in [("s1-c1", "cat list.txt | grep -qx 'demo'"), ("s1-c2", "cat list.txt | grep -q '2026-'")] {
        let hash = project.script.scenario("hello").unwrap().check(check).unwrap().def_hash.clone();
        let script = root.join(format!("daihon/state/scripts/hello/{check}.sh"));
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        write_script(&script, &format!("#!/usr/bin/env bash\n# daihon-check: hello/{check}\n# def-hash: {hash}\nset -euo pipefail\n{body}\n"));
    }
    commit_all(&root);
    let watch = sb.cmd().args(["watch", "--root", root.to_str().unwrap(), "--once", "--no-model", "--json"]).output().unwrap();
    let st = read_json(&root.join("daihon/state/scenarios/hello.json"));
    assert_eq!(st["checks"]["s1-c1"]["result"]["state"], "passed", "{}", stdout(&watch));
    assert_eq!(st["checks"]["s1-c2"]["result"]["state"], "failed", "{}", stdout(&watch));
    commit_all(&root);

    // The developer adds the dates; that breaks the strict s1-c1 script.
    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\nprintf 'demo  2026-12-02T01:00:00\\n' > list.txt\necho 'KANTOKU_SUMMARY: 一覧の各行に作成日時を出した'\n");
    let strong = sb.dir.path().join("fake-diagnoser.sh");
    write_script(&strong, FAKE_DIAGNOSER);
    let out = sb
        .cmd()
        .env("KANTOKU_WORKER", format!("cmd:{}", dev.display()))
        .env("KANTOKU_STRONG_MODEL", format!("cmd:{}", strong.display()))
        .args(["fix", "--root", root.to_str().unwrap(), "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "resolved", "{v}");
    assert_eq!(v["attempts"][0]["repaired_scripts"][0], "s1-c1: 行全体の完全一致は定義にない", "{v}");
    let st = read_json(&root.join("daihon/state/scenarios/hello.json"));
    let r1 = &st["checks"]["s1-c1"]["result"];
    assert_eq!(r1["state"], "passed", "{r1}");
    assert_eq!(r1["by"], "script", "{r1}");
    assert!(r1["evidence"]["x-kantoku-script-repair"]["previous"].as_str().unwrap().starts_with(".kantoku/watch/replaced-scripts/"), "{r1}");
    assert_eq!(st["checks"]["s1-c2"]["result"]["state"], "passed");
    let script = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(script.contains("grep -qw 'demo'") && script.contains("# def-hash: "), "{script}");
}

#[test]
fn a_fake_strong_model_settles_a_spike() {
    let sb = Sandbox::new();
    let root = sb.dir.path().join("sample");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daihon-v2"), &root);
    let path = root.join("daihon/spikes/global-hotkey.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let line = text.lines().find(|l| l.starts_with("deadline:")).unwrap().to_string();
    std::fs::write(&path, text.replace(&line, "deadline: 2999-12-31")).unwrap();
    git(&root, &["init", "-q"]);
    commit_all(&root);
    let fake = sb.dir.path().join("fake-spike.sh");
    write_script(
        &fake,
        "#!/bin/sh\ncat > /dev/null\necho 'KANTOKU_SPIKE_RESULT: no_go'\necho 'KANTOKU_SPIKE_CRITERION: p1 unmet'\necho 'KANTOKU_SPIKE_EVIDENCE: 偽のコマンドなので届かなかった'\n",
    );
    let out = sb
        .cmd()
        .env("KANTOKU_STRONG_MODEL", format!("cmd:{}", fake.display()))
        .args(["spike", "run", "--root", root.to_str().unwrap(), "global-hotkey", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let st = read_json(&root.join("daihon/state/spikes/global-hotkey.json"));
    assert_eq!(st["result"], "no_go", "{st}");
    assert_eq!(st["actor"], "cmd:fake-spike.sh", "{st}");
    assert_eq!(notices(&root)[0]["kind"], "spike_result");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}
