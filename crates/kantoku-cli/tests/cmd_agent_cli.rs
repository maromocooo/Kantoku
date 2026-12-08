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
fn a_fake_strong_model_writes_the_first_script_and_the_watch_records_by_model_with_the_script_run() {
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
    // The strong model verified it (by: model), with the run Kantoku made of
    // the script it left as the evidence (first-verify r3).
    assert_eq!(rec["by"], "model", "{rec}");
    assert_eq!(rec["evidence"]["script"], "daihon/state/scripts/hello/s1-c1.sh", "{rec}");
    assert_eq!(rec["evidence"]["exit_code"], 0, "{rec}");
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
    // 台本全体の見張り直しで作り直したスクリプトがもう 1 度走るので、作り直しの印は履歴に移っている。
    let repaired = std::iter::once(r1)
        .chain(st["checks"]["s1-c1"]["history"].as_array().into_iter().flatten())
        .find_map(|r| r["evidence"]["x-kantoku-script-repair"]["previous"].as_str())
        .unwrap_or_else(|| panic!("{}", st["checks"]["s1-c1"]));
    assert!(repaired.starts_with(".kantoku/watch/replaced-scripts/"), "{repaired}");
    assert_eq!(st["checks"]["s1-c2"]["result"]["state"], "passed");
    // 担当のシナリオが通ったので、台本全体をモデルなしで見張り直して merge してよいと出る。
    assert_eq!(v["merge"], "ok", "{v}");
    assert_eq!(v["rechecked"], true, "{v}");
    assert_eq!(v["newly_failed"], serde_json::json!([]), "{v}");
    assert_eq!(v["already_failed"], serde_json::json!([]), "{v}");
    let script = std::fs::read_to_string(root.join("daihon/state/scripts/hello/s1-c1.sh")).unwrap();
    assert!(script.contains("grep -qw 'demo'") && script.contains("# def-hash: "), "{script}");
}

/// Three scenarios with re-run scripts: `hello/s1-c1` wants greeting.txt to say
/// `hello` (fails), `bye/s1-c1` wants bye.txt (passes), `third/s1-c1` wants
/// third.txt (fails before any fix loop).
fn recheck_repo(sb: &Sandbox) -> PathBuf {
    recheck_repo_with(sb, "", "test -f bye.txt")
}

/// [`recheck_repo`] with extra lines after `third`'s step 1 and a custom body for `bye/s1-c1.sh`.
fn recheck_repo_with(sb: &Sandbox, third_extra: &str, bye_body: &str) -> PathBuf {
    let root = hello_repo(sb);
    std::fs::write(
        root.join("daihon/scenarios.md"),
        "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n- `bye` [P1] @dev: 別れる\n- `third` [P2] @dev: 三つめ\n",
    )
    .unwrap();
    for (id, file) in [("bye", "bye.txt"), ("third", "third.txt")] {
        std::fs::write(
            root.join(format!("daihon/scenarios/{id}.md")),
            format!(
                "---\nid: {id}\n---\n\n## 概要\n{id}。\n\n## 要件\n- r1: ある\n\n## ステップ\n\n### Step 1: 見る\n- [auto] s1-c1: `test -f {file}` を実行する → 終了コード 0\n  - covers: r1\n{}",
                if id == "third" { third_extra } else { "" }
            ),
        )
        .unwrap();
    }
    std::fs::write(root.join("bye.txt"), "bye\n").unwrap();
    let project = kantoku_core::notice::daihon_core::Project::open(&root).unwrap();
    for (id, body) in [("hello", "test \"$(cat greeting.txt)\" = hello"), ("bye", bye_body), ("third", "test -f third.txt")] {
        let hash = project.script.scenario(id).unwrap().check("s1-c1").unwrap().def_hash.clone();
        let script = root.join(format!("daihon/state/scripts/{id}/s1-c1.sh"));
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        write_script(&script, &format!("#!/usr/bin/env bash\n# daihon-check: {id}/s1-c1\n# def-hash: {hash}\nset -euo pipefail\n{body}\n"));
    }
    commit_all(&root);
    let watch = sb.cmd().args(["watch", "--root", root.to_str().unwrap(), "--once", "--no-model", "--json"]).output().unwrap();
    for (id, want) in [("hello", "failed"), ("bye", "passed"), ("third", "failed")] {
        let st = read_json(&root.join(format!("daihon/state/scenarios/{id}.json")));
        assert_eq!(st["checks"]["s1-c1"]["result"]["state"], want, "{id}: {}", stdout(&watch));
    }
    commit_all(&root);
    root
}

#[test]
fn the_fix_loop_rechecks_the_whole_script_and_says_whether_to_merge() {
    // 1. The developer fixes hello and breaks bye: merge is blocked by bye only.
    let sb = Sandbox::new();
    let root = recheck_repo(&sb);
    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\necho hello > greeting.txt\nrm -f bye.txt\necho 'KANTOKU_SUMMARY: あいさつを直した'\n");
    let fix = |extra: &[&str]| {
        let mut args = vec!["fix", "--root", root.to_str().unwrap(), "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1"];
        args.extend_from_slice(extra);
        sb.cmd().env("KANTOKU_WORKER", format!("cmd:{}", dev.display())).args(args).output().unwrap()
    };
    let out = fix(&["--json"]);
    assert_eq!(out.status.code(), Some(EXIT_FAILED), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "resolved", "{v}");
    assert_eq!(v["merge"], "blocked", "{v}");
    assert_eq!(v["rechecked"], true, "{v}");
    assert_eq!(v["newly_failed"], serde_json::json!(["bye/s1-c1"]), "{v}");
    assert_eq!(v["already_failed"], serde_json::json!(["third/s1-c1"]), "{v}");
    assert!(v["failures"].as_array().unwrap().iter().all(|f| !f["reason"].as_str().unwrap().is_empty()), "{v}");
    let bye = read_json(&root.join("daihon/state/scenarios/bye.json"));
    assert_eq!(bye["checks"]["s1-c1"]["result"]["state"], "failed", "{bye}");
    assert_eq!(bye["checks"]["s1-c1"]["result"]["by"], "script", "{bye}");

    // 2. Same, but the developer leaves bye alone: merge is fine, third is listed as failing before.
    let sb = Sandbox::new();
    let root = recheck_repo(&sb);
    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\necho hello > greeting.txt\n");
    let out = sb
        .cmd()
        .env("KANTOKU_WORKER", format!("cmd:{}", dev.display()))
        .args(["fix", "--root", root.to_str().unwrap(), "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    let passed = text.find("落ちていたチェックが通りました").expect(&text);
    let whole = text.find("台本全体をモデルなしで見張り直しました").expect(&text);
    assert!(passed < whole, "{text}");
    assert!(text.contains("修正ループのあいだに落ちるようになったチェック: 無し"), "{text}");
    assert!(text.contains("前から落ちていたチェック（1 件") && text.contains("- third/s1-c1: "), "{text}");
    assert!(text.trim_end().lines().last().unwrap().contains("merge してよい"), "{text}");

    // 2b. The same loop again: hello has nothing failing now, but the whole script is still
    // rechecked and the verdict is given (also in --json).
    commit_all(&root);
    let again = |extra: &[&str]| {
        let mut args = vec!["fix", "--root", root.to_str().unwrap(), "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1"];
        args.extend_from_slice(extra);
        sb.cmd().env("KANTOKU_WORKER", format!("cmd:{}", dev.display())).args(args).output().unwrap()
    };
    let out = again(&["--json"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "nothing_failing", "{v}");
    assert_eq!(v["rechecked"], true, "{v}");
    assert_eq!(v["merge"], "ok", "{v}");
    assert_eq!(v["already_failed"], serde_json::json!(["third/s1-c1"]), "{v}");
    // --dry-run with nothing failing does not recheck (records stay as they are).
    let before = std::fs::read_to_string(root.join("daihon/state/scenarios/bye.json")).unwrap();
    let out = again(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    assert!(!stdout(&out).contains("台本全体をモデルなしで見張り直しました"), "{}", stdout(&out));
    assert_eq!(std::fs::read_to_string(root.join("daihon/state/scenarios/bye.json")).unwrap(), before);

    // 3. The developer does nothing: hello does not pass, nothing else is rechecked.
    let sb = Sandbox::new();
    let root = recheck_repo(&sb);
    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\n");
    let before = std::fs::read_to_string(root.join("daihon/state/scenarios/bye.json")).unwrap();
    let out = sb
        .cmd()
        .env("KANTOKU_WORKER", format!("cmd:{}", dev.display()))
        .args(["fix", "--root", root.to_str().unwrap(), "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_FAILED), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "gave_up", "{v}");
    assert_eq!(v["merge"], "blocked", "{v}");
    assert_eq!(v["rechecked"], false, "{v}");
    assert!(v["merge_reason"].as_str().unwrap().contains("hello"), "{v}");
    assert_eq!(std::fs::read_to_string(root.join("daihon/state/scenarios/bye.json")).unwrap(), before);
}

#[test]
fn checks_failing_before_the_fix_loop_go_to_the_fix_queue_until_they_pass() {
    let sb = Sandbox::new();
    let root = recheck_repo(&sb);
    let r = root.to_str().unwrap();
    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\necho hello > greeting.txt\n");
    let fix = || {
        sb.cmd()
            .env("KANTOKU_WORKER", format!("cmd:{}", dev.display()))
            .args(["fix", "--root", r, "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1"])
            .output()
            .unwrap()
    };
    let queue = || sb.cmd().args(["fix", "--root", r, "--queue"]).output().unwrap();
    let manual = || stdout(&sb.cmd().args(["manual", "--root", r]).output().unwrap());

    // Empty to begin with: said so, and nothing about it in the manual list.
    let out = queue();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("順番待ちは空"), "{}", stdout(&out));
    assert!(!manual().contains("順番待ち"));

    // 1. The fix loop puts third (failing before) into the queue and says so; merge is still fine.
    let out = fix();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.lines().any(|l| l.contains("順番待ち") && l.contains("third") && l.contains("s1-c1") && l.contains("入れました")), "{text}");
    assert!(text.trim_end().lines().last().unwrap().contains("merge してよい"), "{text}");

    // 2. A second fix loop does not add it twice.
    let _ = fix();
    let out = queue();
    let q = stdout(&out);
    assert_eq!(q.matches("third — 三つめ").count(), 1, "{q}");
    assert!(q.contains("1 件") && q.contains("- s1-c1: "), "{q}");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    assert!(q.contains(&format!("入った日時: {today}")), "{q}");
    let js: serde_json::Value =
        serde_json::from_slice(&sb.cmd().args(["fix", "--root", r, "--queue", "--json"]).output().unwrap().stdout).unwrap();
    assert_eq!(js["queue"].as_array().unwrap().len(), 1, "{js}");
    assert_eq!(js["queue"][0]["scenario"], "third", "{js}");

    // 3. A fix loop without --scenario picks it from the queue; filing the task does not dequeue it.
    let out = sb.cmd().env("KANTOKU_WORKER", "none").args(["fix", "--root", r, "--dry-run"]).output().unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).lines().any(|l| l.contains("順番待ちから third を選びました")), "{}", stdout(&out));
    assert!(stdout(&queue()).contains("third"));
    let m = manual();
    assert!(m.lines().any(|l| l.starts_with("修正ループの順番待ち: 1 件")), "{m}");
    let page = std::fs::read_to_string(root.join("daihon/state/fix-queue.json")).unwrap();
    assert!(page.contains("\"third\""), "{page}");

    // 4. Once the check passes in a watch, the queue is empty and the manual list says nothing about it.
    std::fs::write(root.join("third.txt"), "3\n").unwrap();
    let w = sb.cmd().args(["watch", "--root", r, "--once", "--scenario", "third", "--no-model", "--force"]).output().unwrap();
    assert!(w.status.success(), "{}{}", stdout(&w), stderr(&w));
    assert!(stdout(&queue()).contains("順番待ちは空"));
    assert!(!root.join("daihon/state/fix-queue.json").exists());
    assert!(!manual().contains("順番待ち"));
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

#[test]
fn a_human_record_made_during_the_fix_loop_does_not_block_merge_and_is_kept() {
    // `bye/s1-c1.sh` stands in for a person: after the developer has left `dev-done`, the
    // first time it runs (in the whole-script recheck) it puts a human "failed" record on the
    // manual check `third/s1-c2` from outside the watcher, like `daihon check` from the page.
    // The watcher runs its scripts in a copy of the working folder, so the person writes to
    // the working folder itself (its absolute path), not to the script's current folder.
    let sb = Sandbox::new();
    let human_json = sb.dir.path().join("human-third.json");
    let marked = sb.dir.path().join("human-marked");
    let working = sb.dir.path().join("hello");
    let bye_body = format!(
        "if [ -f dev-done ] && [ ! -f '{m}' ]; then touch '{m}'; cp '{h}' '{w}/daihon/state/scenarios/third.json'; fi\ntest -f bye.txt",
        m = marked.display(),
        h = human_json.display(),
        w = working.display()
    );
    let root = recheck_repo_with(&sb, "- [manual] s1-c2: 画面を見る → 文字が読める\n  - covers: r1\n", &bye_body);
    let project = kantoku_core::notice::daihon_core::Project::open(&root).unwrap();
    let hash = project.script.scenario("third").unwrap().check("s1-c2").unwrap().def_hash.clone();
    let mut third = read_json(&root.join("daihon/state/scenarios/third.json"));
    third["checks"]["s1-c2"] = serde_json::json!({
        "result": {"state": "failed", "by": "human", "actor": "owner", "at": "2026-12-03T10:00:00+09:00",
                   "def_hash": hash, "evidence": {"summary": "本文の文字が小さい"}}
    });
    std::fs::write(&human_json, serde_json::to_string_pretty(&third).unwrap()).unwrap();

    let dev = sb.dir.path().join("fake-dev.sh");
    write_script(&dev, "#!/bin/sh\ncat > /dev/null\necho hello > greeting.txt\ntouch dev-done\n");
    let fix = |extra: &[&str]| {
        let mut args = vec!["fix", "--root", root.to_str().unwrap(), "--scenario", "hello", "--yes", "--no-model", "--max-retries", "1"];
        args.extend_from_slice(extra);
        sb.cmd().env("KANTOKU_WORKER", format!("cmd:{}", dev.display())).args(args).output().unwrap()
    };
    let out = fix(&[]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    assert!(marked.exists(), "the stand-in person did not run: {}", stdout(&out));
    let text = stdout(&out);
    assert!(text.contains("修正ループのあいだに落ちるようになったチェック: 無し"), "{text}");
    let human = text.find("修正ループのあいだに人が記録したもの（1 件").expect(&text);
    assert!(text[human..].contains("- third/s1-c2: 本文の文字が小さい"), "{text}");
    let already = text.find("前から落ちていたチェック（1 件").expect(&text);
    assert!(!text[already..human].contains("third/s1-c2"), "{text}");
    assert!(text.trim_end().lines().last().unwrap().contains("merge してよい"), "{text}");
    // The person's record survives the recheck's own writes to third.json.
    let st = read_json(&root.join("daihon/state/scenarios/third.json"));
    assert_eq!(st["checks"]["s1-c2"]["result"]["by"], "human", "{st}");
    assert_eq!(st["checks"]["s1-c1"]["result"]["by"], "script", "{st}");

    // A second loop: the human record is now from before the loop, so it counts as failing before.
    std::fs::write(root.join("greeting.txt"), "hi\n").unwrap();
    sb.cmd().args(["watch", "--root", root.to_str().unwrap(), "--once", "--scenario", "hello", "--no-model", "--force"]).output().unwrap();
    commit_all(&root);
    let out = fix(&["--json"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}{}", stdout(&out), stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["newly_failed"], serde_json::json!([]), "{v}");
    assert_eq!(v["human_recorded"], serde_json::json!([]), "{v}");
    assert_eq!(v["already_failed"], serde_json::json!(["third/s1-c1", "third/s1-c2"]), "{v}");
}
