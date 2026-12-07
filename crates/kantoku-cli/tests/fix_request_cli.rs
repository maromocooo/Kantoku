//! `kantoku fix --enqueue` / `--dequeue` / `--queue` on a throwaway copy of the
//! Daihon v2 sample script (`tests/fixtures/daihon-v2`, copied from Daihon's
//! `examples/v2`), through the real `kantoku` binary. No model is called.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::{stderr, stdout, Sandbox};
use kantoku_cli::EXIT_OK;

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

fn sample(sb: &Sandbox) -> PathBuf {
    let root = sb.dir.path().join("repo");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daihon-v2"), &root);
    root
}

/// `kantoku fix --root <root> <args>` without the agent mark.
fn fix(sb: &Sandbox, root: &Path, args: &[&str]) -> Output {
    sb.cmd().env_remove("DAIHON_AGENT").args(["fix", "--root", root.to_str().unwrap()]).args(args).output().unwrap()
}

/// The same from inside a fix loop or Sakka (the inside-run mark, with the agent mark).
fn fix_marked(sb: &Sandbox, root: &Path, args: &[&str]) -> Output {
    sb.cmd()
        .env("DAIHON_AGENT", "kantoku-developer")
        .env("GEKIDAN_INSIDE_RUN", "kantoku-fix")
        .args(["fix", "--root", root.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap()
}

/// The same with the agent mark only (an agent called from outside, e.g. a secretary).
fn fix_agent_only(sb: &Sandbox, root: &Path, args: &[&str]) -> Output {
    sb.cmd().env("DAIHON_AGENT", "secretary-x").args(["fix", "--root", root.to_str().unwrap()]).args(args).output().unwrap()
}

fn both(o: &Output) -> String {
    format!("{}{}", stdout(o), stderr(o))
}

fn queue_json(sb: &Sandbox, root: &Path) -> serde_json::Value {
    serde_json::from_slice(&fix(sb, root, &["--queue", "--json"]).stdout).unwrap()
}

fn queue_file(root: &Path) -> PathBuf {
    root.join("daihon/state/fix-queue.json")
}

#[test]
fn enqueue_puts_a_scenario_to_build_once_and_queue_shows_the_reason() {
    let sb = Sandbox::new();
    let root = sample(&sb);

    let first = fix(&sb, &root, &["--enqueue", "session-start"]);
    assert_eq!(first.status.code(), Some(EXIT_OK), "{}", both(&first));
    assert!(stdout(&first).contains("session-start") && stdout(&first).contains("作る"), "{}", both(&first));

    let second = fix(&sb, &root, &["--enqueue", "session-start"]);
    assert_eq!(second.status.code(), Some(EXIT_OK), "{}", both(&second));
    assert!(stdout(&second).contains("もう") && stdout(&second).contains("session-start"), "{}", both(&second));

    let q = stdout(&fix(&sb, &root, &["--queue"]));
    assert!(q.lines().any(|l| l.contains("session-start") && l.contains("作る")), "{q}");

    let js = queue_json(&sb, &root);
    let items: Vec<&serde_json::Value> = js["queue"].as_array().unwrap().iter().filter(|i| i["scenario"] == "session-start").collect();
    assert_eq!(items.len(), 1, "{js}");
    assert_eq!(items[0]["reason"], "build", "{js}");

    let file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(queue_file(&root)).unwrap()).unwrap();
    let entries: Vec<&serde_json::Value> =
        file["entries"].as_array().unwrap().iter().filter(|e| e["scenario"] == "session-start").collect();
    assert_eq!(entries.len(), 1, "{file}");
    assert_eq!(entries[0]["reason"], "build", "{file}");
}

#[test]
fn enqueue_refuses_scenarios_that_cannot_be_built_yet_with_every_reason() {
    let sb = Sandbox::new();
    let root = sample(&sb);
    let cases: &[(&str, &[&str])] = &[
        ("session-archive", &["詳細"]),
        ("hotkey-resume", &["spike:global-hotkey"]),
        ("session-handoff", &["session-start", "two-machine-dev", "承認"]),
        ("done-notify", &["人の確認待ち"]),
        ("cloud-sync", &["見送り"]),
        ("no-such-scenario", &["no-such-scenario", "一覧"]),
    ];
    for (id, words) in cases {
        let out = fix(&sb, &root, &["--enqueue", id]);
        assert_ne!(out.status.code(), Some(EXIT_OK), "{id}: {}", both(&out));
        for w in *words {
            assert!(both(&out).contains(w), "{id}: no {w}\n{}", both(&out));
        }
    }
    assert!(!queue_file(&root).exists());
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", both(o)))
}

#[test]
fn enqueue_check_answers_without_touching_the_queue() {
    let sb = Sandbox::new();
    let root = sample(&sb);

    let t = fix(&sb, &root, &["--enqueue", "session-start", "--check"]);
    assert_eq!(t.status.code(), Some(EXIT_OK), "{}", both(&t));
    assert!(stdout(&t).contains("session-start"), "{}", both(&t));
    let c1 = fix(&sb, &root, &["--enqueue", "session-start", "--check", "--json"]);
    assert_eq!(c1.status.code(), Some(EXIT_OK), "{}", both(&c1));
    let v = json(&c1);
    assert_eq!(v["outcome"], "would_add", "{v}");
    assert_eq!(v["scenario"], "session-start", "{v}");
    assert!(!queue_file(&root).exists());

    assert_eq!(fix(&sb, &root, &["--enqueue", "session-start"]).status.code(), Some(EXIT_OK));
    let before = std::fs::read_to_string(queue_file(&root)).unwrap();
    let c2 = fix(&sb, &root, &["--enqueue", "session-start", "--check", "--json"]);
    assert_eq!(c2.status.code(), Some(EXIT_OK), "{}", both(&c2));
    assert_eq!(json(&c2)["outcome"], "already");
    assert_eq!(std::fs::read_to_string(queue_file(&root)).unwrap(), before);
}

#[test]
fn enqueue_check_refuses_like_enqueue() {
    let sb = Sandbox::new();
    let root = sample(&sb);
    for id in ["session-archive", "hotkey-resume", "session-handoff", "done-notify", "cloud-sync", "no-such-scenario"] {
        let c = fix(&sb, &root, &["--enqueue", id, "--check", "--json"]);
        let e = fix(&sb, &root, &["--enqueue", id, "--json"]);
        assert_ne!(c.status.code(), Some(EXIT_OK), "{id}: {}", both(&c));
        assert_eq!(c.status.code(), e.status.code(), "{id}");
        let (cv, ev) = (json(&c), json(&e));
        assert_eq!(cv["outcome"], "refused", "{id}: {cv}");
        assert_eq!(cv["reasons"], ev["reasons"], "{id}");
    }
    assert!(!queue_file(&root).exists());
}

#[test]
fn enqueue_check_follows_the_marks_and_needs_enqueue() {
    let sb = Sandbox::new();
    let root = sample(&sb);

    let c3 = fix_marked(&sb, &root, &["--enqueue", "session-start", "--check", "--json"]);
    assert_ne!(c3.status.code(), Some(EXIT_OK), "{}", both(&c3));
    let v = json(&c3);
    assert_eq!(v["outcome"], "refused", "{v}");
    assert!(v["reasons"].to_string().contains("GEKIDAN_INSIDE_RUN"), "{v}");

    let c4 = fix_agent_only(&sb, &root, &["--enqueue", "session-start", "--check", "--json"]);
    assert_eq!(c4.status.code(), Some(EXIT_OK), "{}", both(&c4));
    assert_eq!(json(&c4)["outcome"], "would_add");

    let bad = fix(&sb, &root, &["--check"]);
    assert_ne!(bad.status.code(), Some(EXIT_OK), "{}", both(&bad));
    assert!(!queue_file(&root).exists());
}

#[test]
fn the_inside_run_mark_can_neither_enqueue_nor_dequeue() {
    let sb = Sandbox::new();
    let root = sample(&sb);

    let out = fix_marked(&sb, &root, &["--enqueue", "session-start"]);
    assert_ne!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    assert!(both(&out).contains("GEKIDAN_INSIDE_RUN"), "{}", both(&out));
    assert!(!queue_file(&root).exists());

    assert_eq!(fix(&sb, &root, &["--enqueue", "session-start"]).status.code(), Some(EXIT_OK));
    let out = fix_marked(&sb, &root, &["--dequeue", "session-start"]);
    assert_ne!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    assert!(both(&out).contains("GEKIDAN_INSIDE_RUN"), "{}", both(&out));
    let js = queue_json(&sb, &root);
    assert!(js["queue"].as_array().unwrap().iter().any(|i| i["scenario"] == "session-start"), "{js}");
}

#[test]
fn the_agent_mark_alone_can_enqueue_and_dequeue() {
    let sb = Sandbox::new();
    let root = sample(&sb);

    let out = fix_agent_only(&sb, &root, &["--enqueue", "session-start"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    let js = queue_json(&sb, &root);
    assert!(js["queue"].as_array().unwrap().iter().any(|i| i["scenario"] == "session-start"), "{js}");

    let out = fix_agent_only(&sb, &root, &["--dequeue", "session-start"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    let js = queue_json(&sb, &root);
    assert!(!js["queue"].as_array().unwrap().iter().any(|i| i["scenario"] == "session-start"), "{js}");
}

#[test]
fn dequeue_takes_a_scenario_off_and_says_when_it_is_not_queued() {
    let sb = Sandbox::new();
    let root = sample(&sb);
    assert_eq!(fix(&sb, &root, &["--enqueue", "session-start"]).status.code(), Some(EXIT_OK));

    let out = fix(&sb, &root, &["--dequeue", "session-start"]);
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    let js = queue_json(&sb, &root);
    assert!(!js["queue"].as_array().unwrap().iter().any(|i| i["scenario"] == "session-start"), "{js}");

    let out = fix(&sb, &root, &["--dequeue", "session-start"]);
    assert_ne!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    assert!(stdout(&out).contains("入っていません"), "{}", both(&out));
}

#[test]
fn fix_without_a_scenario_picks_the_oldest_queued_one_to_build() {
    let sb = Sandbox::new();
    let root = sample(&sb);
    let tasks = root.join(".kantoku/tasks");

    // Empty queue: as before, the scenario with a failing check.
    let out = sb.cmd().env_remove("DAIHON_AGENT").env("KANTOKU_WORKER", "none").args(["fix", "--root", root.to_str().unwrap(), "--dry-run"]).output().unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    let names = |d: &Path| -> Vec<String> {
        std::fs::read_dir(d).map(|r| r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default()
    };
    assert!(names(&tasks).iter().all(|n| n.contains("session-handoff")), "{:?}", names(&tasks));
    std::fs::remove_dir_all(&tasks).unwrap();

    assert_eq!(fix(&sb, &root, &["--enqueue", "session-start"]).status.code(), Some(EXIT_OK));
    let out = sb.cmd().env_remove("DAIHON_AGENT").env("KANTOKU_WORKER", "none").args(["fix", "--root", root.to_str().unwrap(), "--dry-run"]).output().unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK), "{}", both(&out));
    assert!(both(&out).contains("順番待ちから session-start を選びました"), "{}", both(&out));
    let made = names(&tasks);
    assert!(!made.is_empty() && made.iter().all(|n| n.contains("session-start")), "{made:?}");
    // Filing the task does not take it off the queue.
    assert!(queue_json(&sb, &root)["queue"].as_array().unwrap().iter().any(|i| i["scenario"] == "session-start"));
}
