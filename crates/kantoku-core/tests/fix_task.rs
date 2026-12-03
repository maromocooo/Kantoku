//! 修正ループのタスクに、終わったと言う前に走らせる再実行の打ち方と、
//! 再実行で確かめられる・られないチェックの並び、変えてはいけないものが書かれる。

mod common;

use common::{copy_dir, daihon_fixture};
use kantoku_core::agent_runs::fix::{rerun_availability, write_task, RerunAvailability};

fn section<'a>(body: &'a str, heading: &str) -> &'a str {
    let start = body.find(heading).unwrap_or_else(|| panic!("{heading} がない:\n{body}"));
    let rest = &body[start + heading.len()..];
    let end = rest.find("\n#").unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn the_task_tells_how_to_rerun_and_which_checks_the_scripts_cannot_cover() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("v2");
    copy_dir(&daihon_fixture("v2-example"), &root);
    let project = kantoku_core::notice::open_project(&root).unwrap();

    let a = rerun_availability(&project, "session-handoff");
    let kind = |id: &str| a.iter().find(|(c, _)| c == id).map(|(_, k)| k.clone()).unwrap();
    assert!(matches!(kind("s1-c1"), RerunAvailability::Stale(_)), "{a:?}");
    assert!(matches!(kind("s1-c2"), RerunAvailability::Script(_)), "{a:?}");
    assert!(matches!(kind("s2-c1"), RerunAvailability::Script(_)), "{a:?}");
    assert!(matches!(kind("s2-c2"), RerunAvailability::Human(_)), "{a:?}");

    let task = write_task(&root, &project, "session-handoff", "20261203-000000", "", None).unwrap();
    let body = &task.body;

    let rerun = section(body, "## 終わったと言う前に");
    assert!(rerun.contains("kantoku watch --once --scenario session-handoff --no-model --no-record"), "{rerun}");
    assert!(rerun.contains("再実行"), "{rerun}");

    let ok = section(body, "### 再実行用スクリプトで確かめられるチェック");
    assert!(ok.contains("- s1-c2:") && ok.contains("- s2-c1:"), "{ok}");
    assert!(!ok.contains("s1-c1") && !ok.contains("s2-c2"), "{ok}");

    let ng = section(body, "### 再実行用スクリプトで確かめられないチェック");
    assert!(ng.contains("- s1-c1: 定義が変わって"), "{ng}");
    assert!(ng.contains("- s2-c2: 人の確認"), "{ng}");
    assert!(ng.contains("手順（操作と期待）を読んで、自分で手順を踏んで確かめて"), "{ng}");

    let rules = section(body, "## 変えてはいけないもの");
    for want in ["原本の場所", "台本の場所", "失格", "写した先", "詰まりとして報告", "人の確認は人が行う決まり。回避せず、詰まりとして報告する"] {
        assert!(rules.contains(want), "{want}: {rules}");
    }

    let last = body.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    assert_eq!(last, "（チェックを付けるのは Kantoku の見張り役だけ。作業エージェントは台本ディレクトリに書き込まない。）");
}

/// ディレクトリの中のファイルの中身を、パスの順に並べる（変わっていないことを比べる）。
fn snapshot(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), std::fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

/// 再実行用スクリプトの頭（shebang と daihon-check の行）を残して、本文を差し替える。
fn replace_body(path: &std::path::Path, body: &str) {
    let text = std::fs::read_to_string(path).unwrap();
    let head: Vec<&str> = text.lines().take_while(|l| l.starts_with('#')).collect();
    std::fs::write(path, format!("{}\n{body}\n", head.join("\n"))).unwrap();
}

#[test]
fn rerun_without_record_reports_each_check_and_changes_nothing() {
    use kantoku_core::watch::rerun_only::{rerun_without_record, RerunResult, DEFAULT_SCRIPT_TIMEOUT};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("v2");
    copy_dir(&daihon_fixture("v2-example"), &root);
    let scripts = root.join("daihon/state/scripts/session-handoff");
    replace_body(&scripts.join("s1-c2.sh"), "echo 途中の出力\necho status が何も出さない >&2\nexit 3");
    replace_body(&scripts.join("s2-c1.sh"), "exit 0");

    let before = snapshot(&root);
    let r = rerun_without_record(&root, Some("session-handoff"), DEFAULT_SCRIPT_TIMEOUT, &|_| {}).unwrap();
    assert_eq!(snapshot(&root), before, "台本ディレクトリも .kantoku/ も変えない");
    assert!(!r.recorded);

    let get = |id: &str| r.checks.iter().find(|c| c.check == id).unwrap_or_else(|| panic!("{id}: {r:?}"));
    assert_eq!(get("s1-c2").result, RerunResult::Failed);
    let why = get("s1-c2").reason.clone().unwrap();
    assert!(why.contains("終了コード 3") && why.contains("status が何も出さない"), "{why}");
    assert_eq!(get("s2-c1").result, RerunResult::Passed);
    assert_eq!(get("s1-c1").result, RerunResult::NotRun);
    assert!(get("s1-c1").reason.as_deref().unwrap().contains("古い"));
    assert_eq!(get("s2-c2").result, RerunResult::NotRun);
    assert!(get("s2-c2").reason.as_deref().unwrap().contains("人の確認"));
    assert_eq!(r.failed(), 1);
    let text = r.render_text();
    assert!(text.contains("session-handoff/s1-c2: 落ちた — 終了コード 3: status が何も出さない"), "{text}");
    assert!(text.trim_end().ends_with("記録は変えていません（--no-record。チェックを付けるのは見張り役だけです）"), "{text}");

    assert!(rerun_without_record(&root, Some("no-such"), DEFAULT_SCRIPT_TIMEOUT, &|_| {}).is_err());
}
