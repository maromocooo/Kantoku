//! エージェント（モデル）を動かす流れ（設計メモ 5.2・6.1・6.2）。
//!
//! * [`rehearse`] — Yakusha の通し稽古。ペルソナとシナリオの 1 行・概要だけを
//!   渡し、ユーザーの立場で目的に辿り着けるかを試す。結果は `add_rehearsal`、
//!   発見は `add_finding`（`from: yakusha`）。
//! * [`spike`] — 先行調査の実行。問い・合格条件・期限を強いモデルに渡し、
//!   「可・条件つき可・不可」と根拠を `record_spike` に残す。
//! * [`fix`] — 修正ループ（`daihon fix` の後継）。落ちたチェックからタスクを起票し、
//!   開発役 → 見張り、を上限回数まで繰り返す。
//! * [`recheck`] — 修正ループの最後の、台本全体のモデルなしの見張り直しと merge の判定。
//! * [`stuck_link`] — 見張り・修正ループから詰まりの知らせ（`notice::stuck`）へのつなぎ。
//!
//! モデルの呼び出しは既存の差し替え口 [`crate::workers::WorkerRunner`]（エージェント
//! CLI）だけを使う。テストでは [`crate::workers::MockWorkerRunner`] を差す。
//! エージェントが台本ディレクトリを変えたら、その答えは使わない
//! （[`crate::orchestrator::script_guard`]）。

pub mod fix;
pub mod recheck;
pub mod rehearse;
pub mod spike;
pub mod stuck_link;

use std::path::Path;

use daihon_core::Project;

use crate::workers::WorkerRunResult;

/// モデルへの頼み方に必ず足す決まり（見張りの強いモデル・通し稽古・先行調査・修正ループ）。
/// 答えの要約は台本の状態に入り、台本は公開リポジトリに置かれるため。
pub const REPORTING_RULES: &str = "\
- 要約（`KANTOKU_` で始まる答えの行）は、台本と同じ言語で書く（台本が日本語なら日本語）。\n\
- スクリプトにも要約にも、ホームディレクトリやユーザー名を含む絶対パスを書かない（`$HOME`・`~`・リポジトリのルートからの相対パスを使う）。\n\
- 確かめるために起動したプロセス（デーモンなど）は、スクリプトの終わりと確認の終わりに必ず止める。\n";

/// エージェントの答えから `<marker> <値>` の行を全部拾う（箇条書きの記号や
/// バッククォートは外す）。
pub fn marker_values(stdout: &str, marker: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches(['-', '*', ' ', '`', '>']);
            line.strip_prefix(marker)
                .map(|v| v.trim().trim_matches('`').trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .collect()
}

/// 最後の `<marker>` の値。
pub fn marker_value(stdout: &str, marker: &str) -> Option<String> {
    marker_values(stdout, marker).pop()
}

/// エージェントの 1 回の実行が変えたファイルのうち、台本ディレクトリ
/// （中身と `state/`）にあるもの。実行の前後の `git status`（git でなければ
/// フォルダの走査）を比べた結果（[`WorkerRunResult::changed_files`]）から判定する。
pub fn script_changes(root: &Path, result: &WorkerRunResult) -> Vec<String> {
    let changed: Vec<String> = result.changed_files.iter().map(|f| f.path.clone()).collect();
    crate::orchestrator::script_guard::script_paths_in(root, &changed)
}

/// 原本の場所を決めるファイル。リポジトリのルートの `.kantoku-guard.json`（git で追跡して
/// clone した先にも渡す置き場所）と、手元だけの `<リポジトリ>/.kantoku/guard.json`
/// （`.kantoku/` を git で追跡しないリポジトリでは clone に渡らない）。
///
/// ```json
/// { "original_dirs": ["testbed"] }
/// ```
///
/// `original_dirs` はリポジトリのルートからの相対パス（フォルダでもファイルでもよい。
/// git のサブモジュールの中でもよい）。道具のリポジトリにある試験台・見本の原本の場所で、
/// 修正ループの開発役がここを変えた試行は失格になる。どこが原本の場所にあたるかは
/// プロダクトごとに違うので、プロダクトごとにこのファイルで決める。両方あれば合わせて使う。
/// どちらもないときは原本の場所はない。
pub const TRACKED_GUARD_FILE: &str = ".kantoku-guard.json";
/// 手元だけの原本の場所の設定（`.kantoku/` の中のファイル名）。
pub const GUARD_FILE: &str = "guard.json";

#[derive(Debug, Default, serde::Deserialize)]
struct GuardConfig {
    #[serde(default)]
    original_dirs: Vec<String>,
}

/// 原本の場所（ルートからの相対パス。`./` と末尾の `/` は外す）。
/// 設定ファイルが読めないときは `Err`（黙って見逃さない）。
pub fn original_dirs(root: &Path) -> Result<Vec<String>, String> {
    let local = format!("{}/{GUARD_FILE}", crate::watch::STATE_DIR_NAME);
    let mut out: Vec<String> = Vec::new();
    for rel in [TRACKED_GUARD_FILE, local.as_str()] {
        let text = match std::fs::read_to_string(root.join(rel)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("原本の場所の設定を読めません（{rel}）: {e}")),
        };
        let cfg: GuardConfig =
            serde_json::from_str(&text).map_err(|e| format!("原本の場所の設定が読めません（{rel}）: {e}"))?;
        for d in cfg.original_dirs.iter().map(|d| normalize_rel(d)) {
            if !d.is_empty() && d != "." && !out.contains(&d) {
                out.push(d);
            }
        }
    }
    Ok(out)
}

fn normalize_rel(p: &str) -> String {
    let mut s = p.trim();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_end_matches('/').to_string()
}

/// エージェントの 1 回の実行が変えたファイルのうち、原本の場所 `dirs`（[`original_dirs`]。
/// 開発役を動かす前に読んだもの）にあるもの。
pub fn original_changes(dirs: &[String], result: &WorkerRunResult) -> Vec<String> {
    let changed: Vec<String> = result.changed_files.iter().map(|f| f.path.clone()).collect();
    original_paths_in(dirs, &changed)
}

/// `changed`（ルートからの相対パス）のうち、原本の場所 `dirs` にあるもの。
pub fn original_paths_in(dirs: &[String], changed: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|f| {
            let p = Path::new(f.trim().trim_start_matches("./"));
            dirs.iter().any(|d| p.starts_with(d))
        })
        .cloned()
        .collect()
}

/// 起動できなかった・時間切れのときの 1 行（`None` なら走り切った）。
pub fn run_failure(who: &str, result: &WorkerRunResult) -> Option<String> {
    if let Some(e) = &result.spawn_error {
        return Some(format!("{who}（{}）を起動できません: {e}", result.worker));
    }
    if result.timed_out {
        return Some(format!("{who}（{}）が時間内に終わりませんでした", result.worker));
    }
    None
}

/// 今日の日付（`YYYYMMDD`）。
pub fn today_compact() -> String {
    chrono::Local::now().format("%Y%m%d").to_string()
}

/// まだ使われていない発見の id（`<base>-<n>`。状態にもファイルにもないもの）。
pub fn next_finding_id(project: &Project, base: &str) -> String {
    (1..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| {
            !project.script.state.findings.iter().any(|f| &f.id == id)
                && !project
                    .abs(&format!("{}/findings/{id}.json", project.script.state_dir()))
                    .exists()
        })
        .unwrap_or_else(|| base.to_string())
}

/// エージェントのやりとりを `<リポジトリ>/.kantoku/<rel>` に残す（git には載せない）。
/// 戻り値はリポジトリからの相対パス。
pub fn save_transcript(root: &Path, rel: &str, prompt: &str, result: &WorkerRunResult) -> Option<String> {
    let state = crate::watch::state_dir_for(root);
    crate::watch::ensure_state_dir(&state).ok()?;
    let path = state.join(rel);
    std::fs::create_dir_all(path.parent()?).ok()?;
    let text = format!(
        "# {} ({})\n# 開始 {} / 終了 {} / 終了コード {}\n\n## プロンプト\n\n{prompt}\n\n## 標準出力\n\n{}\n\n## 標準エラー\n\n{}\n",
        result.worker,
        result.command,
        result.started_at,
        result.finished_at,
        result.exit_code.map_or("なし".into(), |c| c.to_string()),
        result.stdout,
        result.stderr
    );
    std::fs::write(&path, text).ok()?;
    Some(format!("{}/{rel}", crate::watch::STATE_DIR_NAME))
}

/// 1 行にする（改行のあとは捨て、長ければ切る）。
pub fn one_line(s: &str, max: usize) -> String {
    let first = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out: String = first.chars().take(max).collect();
    if first.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_strip_bullets_and_backticks() {
        let out = "x\n- KANTOKU_A: `one`\nKANTOKU_A: two\nKANTOKU_A:\n";
        assert_eq!(marker_values(out, "KANTOKU_A:"), vec!["one", "two"]);
        assert_eq!(marker_value(out, "KANTOKU_A:").as_deref(), Some("two"));
        assert_eq!(marker_value(out, "KANTOKU_B:"), None);
    }

    #[test]
    fn original_dirs_come_from_guard_json() {
        let dir = tempfile::tempdir().unwrap();
        assert!(original_dirs(dir.path()).unwrap().is_empty(), "設定がなければ原本の場所はない");
        std::fs::create_dir_all(dir.path().join(".kantoku")).unwrap();
        std::fs::write(dir.path().join(".kantoku/guard.json"), r#"{"original_dirs": ["./testbed/", "examples/a.sh", ""]}"#).unwrap();
        let dirs = original_dirs(dir.path()).unwrap();
        assert_eq!(dirs, vec!["testbed", "examples/a.sh"]);
        let changed: Vec<String> =
            ["testbed/sample-cli", "testbedx/a", "bin/sample-cli", "examples/a.sh", "examples/b.sh"].iter().map(|s| s.to_string()).collect();
        assert_eq!(original_paths_in(&dirs, &changed), vec!["testbed/sample-cli", "examples/a.sh"]);
        std::fs::write(dir.path().join(".kantoku/guard.json"), "{").unwrap();
        assert!(original_dirs(dir.path()).is_err(), "読めない設定は黙って見逃さない");
    }

    #[test]
    fn original_dirs_also_come_from_the_tracked_guard_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".kantoku-guard.json"), r#"{"original_dirs": ["tool/examples/"]}"#).unwrap();
        assert_eq!(original_dirs(dir.path()).unwrap(), vec!["tool/examples"], "git で追跡するファイルだけでも決まる");
        std::fs::create_dir_all(dir.path().join(".kantoku")).unwrap();
        std::fs::write(dir.path().join(".kantoku/guard.json"), r#"{"original_dirs": ["testbed", "tool/examples"]}"#).unwrap();
        assert_eq!(original_dirs(dir.path()).unwrap(), vec!["tool/examples", "testbed"], "両方あれば合わせる");
        std::fs::write(dir.path().join(".kantoku-guard.json"), "[").unwrap();
        assert!(original_dirs(dir.path()).is_err());
    }

    #[test]
    fn one_line_cuts() {
        assert_eq!(one_line("\n abc \nzzz", 10), "abc");
        assert_eq!(one_line("abcdef", 3), "abc…");
    }
}
