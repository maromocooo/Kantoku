//! `kantoku notify` / `manual` / `spike list` / `judge` on a throwaway copy of
//! the Daihon v2 sample script (`tests/fixtures/daihon-v2`, copied from
//! Daihon's `examples/v2`). Nothing is sent outside: notices only go to
//! `<repo>/.kantoku/notifications.jsonl`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kantoku_cli::{CliDeps, EXIT_OK, EXIT_USAGE};
use kantoku_core::notice::daihon_core::state::{CriterionResult, GapSide};
use kantoku_core::notice::daihon_core::{
    By, CheckRecord, Evidence, Project, RecordState, SpikeResultInput, SpikeVerdict, VirtualGap,
};
use kantoku_core::notice::stuck::{self, RaiseOutcome};
use kantoku_core::notice::{FileSink, Ledger};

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

/// A temp repository holding a copy of the sample script.
fn sample_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix("kn").tempdir().unwrap();
    let root = dir.path().join("repo");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daihon-v2"),
        &root,
    );
    (dir, root)
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut argv = vec!["kantoku"];
    argv.extend_from_slice(args);
    let code = kantoku_cli::run(argv, &CliDeps::default(), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn run_ok(args: &[&str]) -> String {
    let (code, out, err) = run_cli(args);
    assert_eq!(
        code, EXIT_OK,
        "kantoku {args:?}\nstdout:\n{out}\nstderr:\n{err}"
    );
    out
}

fn json(args: &[&str]) -> serde_json::Value {
    let out = run_ok(args);
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("not JSON ({e}):\n{out}"))
}

fn notices(root: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(root.join(".kantoku/notifications.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

// ---------------------------------------------------------------------------
// notify --test
// ---------------------------------------------------------------------------

#[test]
fn notify_test_writes_one_fixed_form_notice() {
    let (_d, root) = sample_repo();
    let out = run_ok(&["notify", "--root", s(&root), "--test"]);
    assert!(out.contains("出した先: "), "{out}");
    assert!(out.contains(".kantoku/notifications.jsonl"), "{out}");
    for section in [
        "■ 止まっている:",
        "■ 試したこと",
        "■ 原因の見立て",
        "■ 選択肢",
        "■ 止まっている間も進んでいる作業",
        "sakka consult --finding",
    ] {
        assert!(out.contains(section), "missing {section}:\n{out}");
    }
    let n = notices(&root);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0]["kind"], "stuck");
    assert_eq!(n[0]["test"], true);
    assert_eq!(n[0]["data"]["choices"].as_array().unwrap().len(), 3);
    // the sample places no finding in the script
    let findings = std::fs::read_dir(root.join("daihon/state/findings"))
        .unwrap()
        .count();
    assert_eq!(findings, 3);
    // a .gitignore keeps .kantoku/ out of git
    assert!(root.join(".kantoku/.gitignore").exists());

    let (code, _, err) = run_cli(&["notify", "--root", s(&root)]);
    assert_eq!(code, EXIT_USAGE, "{err}");
}

#[test]
fn notify_test_json() {
    let (_d, root) = sample_repo();
    let v = json(&["notify", "--root", s(&root), "--test", "--json"]);
    assert_eq!(v["sink"], "test-file");
    assert!(v["location"]
        .as_str()
        .unwrap()
        .ends_with("notifications.jsonl"));
    assert_eq!(v["notice"]["kind"], "stuck");
}

// ---------------------------------------------------------------------------
// stuck notices with a finding (the orchestrator path calls `stuck::raise`)
// ---------------------------------------------------------------------------

#[test]
fn stuck_raise_places_finding_and_does_not_repeat() {
    let (_d, root) = sample_repo();
    let mut report = stuck::sample_report();
    report.id = "plan-1/part-a".into();
    report.finding = None;
    report.scenario = Some("done-notify".into());
    let sink = FileSink::for_root(&root);
    let mut ledger = Ledger::load_for_root(&root);
    let outcome = stuck::raise(&root, report.clone(), &sink, &mut ledger).unwrap();
    let RaiseOutcome::Sent {
        finding: Some(id), ..
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    assert!(
        id.starts_with('f') && id.ends_with("-done-notify-stuck-1"),
        "{id}"
    );

    let project = Project::open(&root).unwrap();
    let f = project
        .script
        .state
        .findings
        .iter()
        .find(|f| f.id == id)
        .expect("finding placed");
    assert_eq!(f.kind, "stuck");
    assert_eq!(f.scenario.as_deref(), Some("done-notify"));
    assert!(f.detail.as_deref().unwrap().contains("■ 選択肢"));
    assert_eq!(project.report.errors(), 0, "{:?}", project.report.issues);

    let n = notices(&root);
    assert_eq!(n.len(), 1);
    assert!(n[0]["body"]
        .as_str()
        .unwrap()
        .contains(&format!("sakka consult --finding {id}")));

    // same stuck again: nothing new
    let mut ledger = Ledger::load_for_root(&root);
    let again = stuck::raise(&root, report, &sink, &mut ledger).unwrap();
    assert!(
        matches!(again, RaiseOutcome::AlreadySent { .. }),
        "{again:?}"
    );
    assert_eq!(notices(&root).len(), 1);
    assert_eq!(Project::open(&root).unwrap().script.state.findings.len(), 4);
}

// ---------------------------------------------------------------------------
// manual
// ---------------------------------------------------------------------------

#[test]
fn manual_lists_ready_manual_checks_with_reasons_and_commands() {
    let (_d, root) = sample_repo();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(
        out.contains("■ done-notify: 長い作業が終わったら、デスクトップの通知で知る"),
        "{out}"
    );
    assert!(
        out.contains("s1-c1 [人の確認・理由: OS のダイアログ]"),
        "{out}"
    );
    assert!(out.contains("s2-c2 [人の確認・理由: 見た目]"), "{out}");
    assert!(
        out.contains("daihon check done-notify s2-c2 --pass"),
        "{out}"
    );
    assert!(
        out.contains("daihon check done-notify s2-c2 --fail --reason"),
        "{out}"
    );
    assert!(out.contains("--gap s2-c1"), "{out}");
    // hotkey-resume waits for its spike: no foundation check yet
    assert!(!out.contains("hotkey-resume"), "{out}");

    let v = json(&["manual", "--root", s(&root), "--json"]);
    assert_eq!(v["items"], 2);
    let done = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["scenario"] == "done-notify")
        .unwrap();
    let items = done["items"].as_array().unwrap();
    assert_eq!(items[0]["check"], "s1-c1");
    assert_eq!(items[0]["kind"], "manual");
    assert_eq!(items[0]["reasons"][0], "os-dialog");
    assert_eq!(items[0]["reason_labels"][0], "OS のダイアログ");
    assert!(items[0]["operation"]
        .as_str()
        .unwrap()
        .contains("sample-cli watch demo"));
    assert!(items[0]["expect"]
        .as_str()
        .unwrap()
        .contains("demo が終わりました"));
}

#[test]
fn manual_notify_once_until_the_list_changes() {
    let (_d, root) = sample_repo();
    let first = run_ok(&["manual", "--root", s(&root), "--notify"]);
    assert!(first.contains("知らせを出しました"), "{first}");
    let second = run_ok(&["manual", "--root", s(&root), "--notify"]);
    assert!(
        second.contains("変わっていないので、出していません"),
        "{second}"
    );
    assert_eq!(notices(&root).len(), 1);
    assert_eq!(notices(&root)[0]["kind"], "manual");

    // the owner records one check on a real machine → the list changes → one more notice
    let mut p = Project::open(&root).unwrap();
    p.record_check(
        "done-notify",
        "s2-c2",
        CheckRecord::new(RecordState::Passed, By::Human)
            .actor("owner")
            .evidence(Evidence {
                device: Some("test machine".into()),
                ..Default::default()
            }),
    )
    .unwrap();
    let v = json(&["manual", "--root", s(&root), "--json", "--notify"]);
    assert_eq!(v["items"], 1);
    assert_eq!(v["notify"]["outcome"], "sent");
    assert_eq!(notices(&root).len(), 2);
    let v = json(&["manual", "--root", s(&root), "--json", "--notify"]);
    assert_eq!(v["notify"]["outcome"], "unchanged");
    assert_eq!(notices(&root).len(), 2);
}

#[test]
fn foundation_check_appears_once_the_spike_has_a_result() {
    let (_d, root) = sample_repo();
    let mut p = Project::open(&root).unwrap();
    let criteria: BTreeMap<String, CriterionResult> = p
        .script
        .spike("global-hotkey")
        .unwrap()
        .criteria
        .iter()
        .map(|c| (c.0.clone(), CriterionResult::Met))
        .collect();
    p.record_spike(
        "global-hotkey",
        SpikeResultInput {
            result: SpikeVerdict::Go,
            by: By::Human,
            actor: Some("owner".into()),
            at: None,
            conditions: None,
            criteria,
            evidence: Evidence {
                summary: Some("試作で受け取れた".into()),
                ..Default::default()
            },
            r#box: Some("prototypes/global-hotkey/".into()),
        },
    )
    .unwrap();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(out.contains("■ hotkey-resume"), "{out}");
    assert!(
        out.contains("s2-c2 [土台確認（1 回だけ実機で）・理由: 物理入力]"),
        "{out}"
    );
    assert!(out.contains("daihon check hotkey-resume s2-c2 --foundation --pass --target prototypes/global-hotkey/"), "{out}");
    let v = json(&["manual", "--root", s(&root), "--json"]);
    let g = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["scenario"] == "hotkey-resume")
        .unwrap();
    assert_eq!(g["items"][0]["kind"], "foundation");
    assert_eq!(g["items"][0]["status"], "foundation_pending");
}

#[test]
fn foundation_manual_check_is_listed_once_when_it_is_ready_as_a_manual_check() {
    let (_d, root) = sample_repo();
    // done-notify の s1-c1（[manual] [foundation]）から、試作での土台確認の記録を外す。
    let path = root.join("daihon/state/scenarios/done-notify.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["checks"].as_object_mut().unwrap().remove("s1-c1");
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();

    let out = run_ok(&["manual", "--root", s(&root)]);
    let sec: String = out
        .split("\n■ ")
        .find(|g| g.starts_with("done-notify:"))
        .unwrap_or_else(|| panic!("{out}"))
        .to_string();
    assert_eq!(sec.matches("  - s1-c1 ").count(), 1, "{sec}");
    assert!(sec.contains("s1-c1 [人の確認・土台の確認も兼ねる"), "{sec}");
    assert!(sec.contains("daihon check done-notify s1-c1 --pass"), "{sec}");
    assert!(!sec.contains("s1-c1 --foundation"), "{sec}");
    let j = json(&["manual", "--root", s(&root), "--json"]);
    let g = j["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["scenario"] == "done-notify")
        .unwrap();
    let items: Vec<&serde_json::Value> = g["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["check"] == "s1-c1")
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["kind"], "manual");
    assert_eq!(items[0]["also_foundation"], true);

    // 製品で通した記録（daihon check … --pass が書く、結果と製品での土台確認）があれば、
    // リストから消える。
    let mut p = Project::open(&root).unwrap();
    p.record_check(
        "done-notify",
        "s1-c1",
        CheckRecord::new(RecordState::Passed, By::Human).actor("owner"),
    )
    .unwrap();
    p.record_foundation(
        "done-notify",
        "s1-c1",
        RecordState::Passed,
        Some("owner".into()),
        None,
        Evidence {
            target: Some("product".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(!out.contains("s1-c1"), "{out}");
}

#[test]
fn conditional_spike_is_listed_apart_from_manual_checks_until_raised() {
    let (_d, root) = sample_repo();
    let out = run_ok(&["manual", "--root", s(&root)]);
    let head: usize = out
        .lines()
        .next()
        .and_then(|l| l.split('（').nth(1))
        .and_then(|l| l.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{out}"));
    let items = out.lines().filter(|l| l.starts_with("  - s")).count();
    assert_eq!(head, items, "{out}");
    let sec = out
        .split("\n条件つき可の先行調査")
        .nth(1)
        .unwrap_or_else(|| panic!("{out}"));
    assert!(sec.contains("notify-permission"), "{sec}");
    assert!(sec.contains("端末アプリごとに 1 回ずつ通知の許可が要る"), "{sec}");
    assert!(
        sec.contains("daihon check spike notify-permission --go --reason '<根拠>'"),
        "{sec}"
    );
    let j = json(&["manual", "--root", s(&root), "--json"]);
    assert_eq!(j["spikes"][0]["spike"], "notify-permission");

    // 補助行 spike でつないだ人の確認がまだなら、その項目に「この 1 回で済むもの」として添える。
    let md = root.join("daihon/scenarios/done-notify.md");
    let text = std::fs::read_to_string(&md).unwrap();
    std::fs::write(
        &md,
        text.replacen(
            "  - covers: r1\n",
            "  - covers: r1\n  - spike: notify-permission\n",
            1,
        ),
    )
    .unwrap();
    let path = root.join("daihon/state/scenarios/done-notify.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["checks"].as_object_mut().unwrap().remove("s1-c1");
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(!out.contains("条件つき可の先行調査"), "{out}");
    assert!(out.contains("この 1 回で済むもの: 土台の確認 / 先行調査 notify-permission"), "{out}");

    // 人が通すと先行調査も可に上がり、どちらも出なくなる。
    let mut p = Project::open(&root).unwrap();
    p.record_check(
        "done-notify",
        "s1-c1",
        CheckRecord::new(RecordState::Passed, By::Human).actor("owner"),
    )
    .unwrap();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(!out.contains("notify-permission") && !out.contains("s1-c1"), "{out}");
}

fn side(check: &str, by: By, at: &str, summary: Option<&str>) -> GapSide {
    GapSide {
        check: check.into(),
        by,
        at: at.into(),
        summary: summary.map(Into::into),
        extra: Default::default(),
    }
}

#[test]
fn virtual_gaps_show_in_list_and_json() {
    let (_d, root) = sample_repo();
    // the sample already has one gap (session-handoff); add one more for done-notify
    let mut p = Project::open(&root).unwrap();
    p.add_virtual_gap(
        "done-notify",
        VirtualGap {
            at: "2026-12-02T03:00:00+09:00".into(),
            virtual_side: side("s1-c2", By::Script, "2026-12-02T01:30:00+09:00", None),
            real: side(
                "s1-c1",
                By::Human,
                "2026-12-02T02:50:00+09:00",
                Some("実機では通知が出なかった"),
            ),
            finding: None,
            extra: Default::default(),
        },
    )
    .unwrap();
    let out = run_ok(&["manual", "--root", s(&root)]);
    assert!(out.contains("仮想テストの穴 2 件"), "{out}");
    assert!(out.contains("仮想では s1-c2 が通った（script"), "{out}");
    assert!(
        out.contains("実機の s1-c1 が落ちた（実機では通知が出なかった）"),
        "{out}"
    );
    let v = json(&["manual", "--root", s(&root), "--json"]);
    assert_eq!(v["virtual_gaps"], 2);
    let h = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["scenario"] == "session-handoff")
        .unwrap();
    assert_eq!(h["virtual_gaps"][0]["real_check"], "s2-c1");
    assert_eq!(
        h["virtual_gaps"][0]["finding"],
        "f-20261202-session-handoff-1"
    );
}

#[test]
fn manual_without_script_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (code, _, err) = run_cli(&["manual", "--root", s(dir.path())]);
    assert_ne!(code, EXIT_OK, "{err}");
}

// ---------------------------------------------------------------------------
// spike list
// ---------------------------------------------------------------------------

fn set_deadline(root: &Path, spike: &str, date: &str) {
    let p = root.join(format!("daihon/spikes/{spike}.md"));
    let text = std::fs::read_to_string(&p).unwrap();
    let line = text
        .lines()
        .find(|l| l.starts_with("deadline:"))
        .unwrap()
        .to_string();
    std::fs::write(&p, text.replace(&line, &format!("deadline: {date}"))).unwrap();
}

#[test]
fn spike_list_shows_questions_results_waiting_and_next() {
    let (_d, root) = sample_repo();
    set_deadline(&root, "global-hotkey", "2999-12-31");
    let out = run_ok(&["spike", "list", "--root", s(&root)]);
    assert!(
        out.contains("- global-hotkey [未決] 期限 2999-12-31"),
        "{out}"
    );
    assert!(out.contains("問い: 端末を前に出していなくても"), "{out}");
    assert!(out.contains("待っているシナリオ: hotkey-resume"), "{out}");
    assert!(out.contains("notify-permission [条件つき可]"), "{out}");
    assert!(out.contains("先に片づける先行調査: global-hotkey"), "{out}");
    assert!(
        out.contains("着手待ち: hotkey-resume（global-hotkey の結果待ち"),
        "{out}"
    );
    assert!(
        out.contains("次に着手できるシナリオ: session-start"),
        "{out}"
    );
    assert!(!out.contains("期限切れ"), "{out}");

    let v = json(&["spike", "list", "--root", s(&root), "--json"]);
    let g = v["spikes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "global-hotkey")
        .unwrap();
    assert_eq!(g["status"], "open");
    assert_eq!(g["overdue"], false);
    assert_eq!(g["waiting"][0], "hotkey-resume");
    assert_eq!(v["blocked"][0]["id"], "hotkey-resume");
    assert_eq!(v["next_scenario"], "session-start");
    let n = v["spikes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "notify-permission")
        .unwrap();
    assert_eq!(n["status"], "conditional");
    assert_eq!(n["box"], "prototypes/notify-permission/");
}

#[test]
fn spike_list_says_what_to_decide_for_no_go_and_conditional() {
    let (_d, root) = sample_repo();
    set_deadline(&root, "global-hotkey", "2999-12-31");
    let mut p = Project::open(&root).unwrap();
    p.record_spike(
        "global-hotkey",
        SpikeResultInput {
            result: SpikeVerdict::NoGo,
            by: By::Human,
            actor: Some("owner".into()),
            at: None,
            conditions: None,
            criteria: BTreeMap::new(),
            evidence: Evidence { summary: Some("常駐プロセスには届かなかった".into()), ..Default::default() },
            r#box: None,
        },
    )
    .unwrap();
    let out = run_ok(&["spike", "list", "--root", s(&root)]);
    assert!(out.contains("- global-hotkey [不可]"), "{out}");
    assert!(!out.contains("の結果待ち"), "a no-go spike is not something to wait for:\n{out}");
    assert!(out.contains("先行調査が不可。代替案か見送りを決める（sakka consult --spike global-hotkey）"), "{out}");
    assert!(out.contains("着手待ち: hotkey-resume（先行調査 global-hotkey が不可。代替案か見送りを決める"), "{out}");
    assert!(out.contains("    相談: sakka consult --spike global-hotkey"), "{out}");
    // Conditional: its conditions and where to talk it over.
    assert!(out.contains("notify-permission [条件つき可]"), "{out}");
    assert!(out.contains("  条件: "), "{out}");
    assert!(out.contains("→ この条件で進めてよいか確かめる（sakka consult --spike notify-permission）"), "{out}");

    let v = json(&["spike", "list", "--root", s(&root), "--json"]);
    assert_eq!(v["blocked"][0]["no_go"][0], "global-hotkey");
    let n = v["spikes"].as_array().unwrap().iter().find(|x| x["id"] == "notify-permission").unwrap();
    assert!(n["prompt"].as_str().unwrap().starts_with("条件つき可（条件: "), "{n}");
}

#[test]
fn overdue_spike_prompts_and_notifies_once() {
    let (_d, root) = sample_repo();
    set_deadline(&root, "global-hotkey", "2026-01-01");
    let out = run_ok(&["spike", "list", "--root", s(&root)]);
    assert!(out.contains("[未決・期限切れ]"), "{out}");
    assert!(out.contains("続ける・方式を変える・範囲を縮める"), "{out}");
    assert!(out.contains("sakka consult --spike global-hotkey"), "{out}");

    let first = run_ok(&["spike", "list", "--root", s(&root), "--notify"]);
    assert!(first.contains("期限切れを知らせました"), "{first}");
    let second = run_ok(&["spike", "list", "--root", s(&root), "--notify"]);
    assert!(second.contains("知らせ済み"), "{second}");
    let n = notices(&root);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0]["kind"], "spike_overdue");
    assert!(n[0]["body"].as_str().unwrap().contains("global-hotkey"));
}

// ---------------------------------------------------------------------------
// judge
// ---------------------------------------------------------------------------

#[test]
fn judge_show_and_switch() {
    let (_d, root) = sample_repo();
    let out = run_ok(&["judge", "--root", s(&root)]);
    assert!(out.contains("判定モデル: heuristic"), "{out}");
    assert!(out.contains("既定値"), "{out}");

    let out = run_ok(&["judge", "--root", s(&root), "--use", "off"]);
    assert!(out.contains("切り替えました: off"), "{out}");
    let toml = std::fs::read_to_string(root.join(".kantoku/judge.toml")).unwrap();
    assert!(toml.contains("kind = \"off\""), "{toml}");
    let out = run_ok(&["judge", "--root", s(&root)]);
    assert!(out.contains("判定モデル: off"), "{out}");

    run_ok(&[
        "judge",
        "--root",
        s(&root),
        "--use",
        "cmd:/bin/echo --model small",
    ]);
    let v = json(&["judge", "--root", s(&root), "--json"]);
    assert_eq!(v["kind"], "command");
    assert_eq!(v["command"]["program"], "/bin/echo");
    assert_eq!(v["judge"], "cmd:echo");

    let (code, _, err) = run_cli(&["judge", "--root", s(&root), "--use", "bogus"]);
    assert_eq!(code, EXIT_USAGE, "{err}");
    let (code, _, _) = run_cli(&["judge"]);
    assert_eq!(code, EXIT_USAGE);
}

fn log_line(judge: &str, hash: &str, value: bool) -> String {
    serde_json::json!({
        "ts": "2026-12-02T01:00:00Z",
        "question_hash": hash,
        "kind": "log_matches",
        "format": "yes_no",
        "summary": format!("log_matches {hash}"),
        "judge": judge,
        "answer": {"type": "yes_no", "value": value, "probability": 0.9},
        "rationale": "",
        "elapsed_ms": 1
    })
    .to_string()
}

#[test]
fn judge_log_summary_and_compare() {
    let (_d, root) = sample_repo();
    let out = run_ok(&["judge", "log", "--root", s(&root)]);
    assert!(out.contains("まだ判定がありません"), "{out}");

    let lines = [
        log_line("heuristic", "q1", true),
        log_line("cmd:local", "q1", true),
        log_line("heuristic", "q2", true),
        log_line("cmd:local", "q2", false),
    ];
    std::fs::create_dir_all(root.join(".kantoku/judge")).unwrap();
    std::fs::write(
        root.join(".kantoku/judge/log.jsonl"),
        lines.join("\n") + "\n",
    )
    .unwrap();

    let out = run_ok(&["judge", "log", "--root", s(&root)]);
    assert!(out.contains("4 judgement(s)"), "{out}");
    let v = json(&["judge", "log", "--root", s(&root), "--json"]);
    assert_eq!(v["summary"]["total"], 4);
    assert_eq!(v["summary"]["by_judge"]["heuristic"]["total"], 2);

    let v = json(&[
        "judge",
        "log",
        "--root",
        s(&root),
        "--json",
        "--compare",
        "heuristic",
        "cmd:local",
    ]);
    assert_eq!(v["agreement_rate"], 0.5, "{v}");
    let out = run_ok(&[
        "judge",
        "log",
        "--root",
        s(&root),
        "--compare",
        "heuristic",
        "cmd:local",
    ]);
    assert!(out.contains("heuristic"), "{out}");
}
