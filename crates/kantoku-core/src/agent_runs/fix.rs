//! 修正ループ（`daihon fix` の後継。設計メモ 5.1・6.2）。
//!
//! 1. 落ちているチェックを状態（daihon-core）から探し、足りない機能のタスクを
//!    `<リポジトリ>/.kantoku/tasks/` に起票する（中身は `worker_context` と、落ちた
//!    チェックの操作・期待・理由）。`dry_run` は起票まで。
//! 2. 確認（`yes` で省略）のあと、開発役のエージェントに着手させ、終わったら
//!    見張り（[`crate::watch::Watcher`] と渡された [`WatchRunner`]）を回す。
//!    落ちたチェックが通るまで、上限回数まで繰り返す。
//! 3. 開発役が台本の場所（台本ディレクトリ。中身でも `state/` でも）か原本の場所
//!    （`.kantoku-guard.json` か `.kantoku/guard.json` の `original_dirs`。道具のリポジトリに
//!    ある試験台・見本の原本。サブモジュールの中でもよい）を変えていたら、その試行は失格にし、見張りを回さずに（記録を「通った」に
//!    しないで）詰まりとして知らせて止まる。判定は実行の前後の `git status` の比較
//!    （サブモジュールの中のファイルまで見る）。
//!    変えられたファイルを Kantoku が戻すことはしない。
//!    開発役が動いているあいだに人が `daihon check`・`daihon approve`・ページのボタンで付けた
//!    記録（Daihon の人の記録の控えにあり、そのあと書き換えられていないもの）は、台本の場所の
//!    変更として失格に数えない（[`super::human_recorded`]）。状態のファイルを直接書き換えたものは、
//!    書いた記録が `by: human` でも今までどおり失格。
//!    開発役のプロセスには目印 [`crate::workers::DEVELOPER_MARK_ENV`] を付ける。目印のある環境からは、
//!    Daihon が人の記録（`daihon check`・`daihon approve`・ページの記録）を断る。
//!    中から呼ばれた印 [`crate::workers::INSIDE_RUN_ENV`]（親にあればその値、無ければ `kantoku-fix`）も付ける。
//!    この印のある環境からは、入口（`gekidan ask` など）と `kantoku fix --enqueue`・`--dequeue` が断る。
//! 4. 上限まで試して通らなければ、詰まりの知らせ（[`super::stuck_link::raise_for_fix`]）を出す。
//!
//! 開発役は台本ディレクトリ（再実行用スクリプトを含む）を変えられないので、定義より
//! 厳しいスクリプトのせいで落ちたチェックは、見張りの中で強いモデルが切り分けて作り直す
//! （`watch/verify.rs`・`watch/repair.rs`）。作り直したチェックは試行の
//! `repaired_scripts` に出る。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daihon_core::{status_report, worker_context, CheckStatus, FixReason, Project, Status};
use serde::Serialize;

use super::git_moves::{GitMove, GitSnapshot};
use super::script_stop::{self, Followup, Hold, ReportedCause};
use super::stuck_link::{raise_for_fix, raise_for_script_report};
use super::{
    human_log_mark, human_recorded, one_line, original_changes, original_dirs, run_failure, save_transcript, script_changes,
};
use crate::notice::stuck::{Attempt, RaiseOutcome};
use crate::notice::{self, FileSink, Ledger, Notice, NoticeKind, SendOutcome};
use crate::watch::{CheckResult, TickOutcome, WatchRunner, WatchTarget, Watcher};
use crate::workers::{developer_env, run_worker, WorkerRunner, WorkerTask};

/// 試行の上限の既定値。
pub const DEFAULT_MAX_RETRIES: u32 = 3;
/// 落ちた理由の 1 行の長さの上限（文字数）。
pub const FAILED_REASON_MAX: usize = 300;

#[derive(Debug, Clone)]
pub struct FixOptions {
    pub scenario: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub max_retries: u32,
    pub timeout: Duration,
    /// 名指ししたシナリオの検証待ちのチェックを、強いモデルで確かめられない理由
    /// （`--no-model`・強いモデルが設定されていないなど）。`None` なら確かめる。
    /// `dry_run` のときは、これにかかわらず確かめない。
    pub pending_blocker: Option<String>,
}

/// 検証待ちのチェック 1 つを、開発役を呼ぶ前に確かめた結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingResult {
    pub check: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// 名指ししたシナリオに落ちているチェックが無く、検証待ちのチェックがあったときの、先に確かめた結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingReport {
    pub scenario: String,
    /// 確かめた検証待ちのチェック（通った・落ちた）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified: Vec<PendingResult>,
    /// 確かめられずに残った検証待ちのチェック（id）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified: Vec<String>,
    /// 確かめられなかった理由。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 先に確かめた見張りで確かめられずに終わった自動のチェック（`<シナリオ>/<チェック>` と理由）。
    /// 修正ループの締めの「確かめられなかったチェック」の一覧に使う（JSON では締めの `unverified` に出る）。
    #[serde(skip)]
    pub loop_unverified: Vec<super::recheck::UnverifiedCheck>,
}

impl PendingReport {
    /// 端末に出す文（`検証待ち` と `<シナリオ>/<チェック>` を同じ行に書く）。
    pub fn render_text(&self) -> String {
        let sc = &self.scenario;
        let mut o = String::new();
        if !self.verified.is_empty() {
            o.push_str(&format!(
                "{sc} に落ちている auto のチェックが無く、検証待ちのチェックがあったので、開発役を呼ぶ前に強いモデルで確かめました:\n"
            ));
            for v in &self.verified {
                o.push_str(&format!(
                    "  検証待ちだった {sc}/{}: {}{}\n",
                    v.check,
                    if v.passed { "通った" } else { "落ちた" },
                    v.summary.as_deref().map(|s| format!(" — {}", one_line(s, 200))).unwrap_or_default()
                ));
            }
        }
        let unplaced = self.unplaced();
        for u in &unplaced {
            // 置かれなかったものは「検証待ち」とも「落ちた」とも言わない。
            o.push_str(&format!(
                "{}: {}（{}{}）\n",
                u.check,
                super::recheck::UNVERIFIED_JA,
                super::recheck::UNPLACED_JA,
                u.draft.as_deref().map(|p| format!("。残した下書き: {p} ")).unwrap_or_default()
            ));
        }
        let rest: Vec<String> = self
            .unverified
            .iter()
            .map(|c| format!("{sc}/{c}"))
            .filter(|id| !unplaced.iter().any(|u| &u.check == id))
            .collect();
        if !rest.is_empty() {
            o.push_str(&format!(
                "検証待ちのチェックが確かめられないまま残っています{}: {}\n",
                self.reason.as_deref().map(|r| format!("（{r}）")).unwrap_or_default(),
                rest.join(", ")
            ));
        }
        o
    }

    /// 確かめられずに残ったチェックのうち、再実行用スクリプトが置かれなかったので確かめられなかったもの。
    pub fn unplaced(&self) -> Vec<&super::recheck::UnverifiedCheck> {
        self.loop_unverified
            .iter()
            .filter(|u| {
                u.unplaced
                    && u.check.split_once('/').is_some_and(|(s, c)| s == self.scenario && self.unverified.iter().any(|x| x == c))
            })
            .collect()
    }

    /// 確かめられずに残ったチェックが、どれも置かれなかったので確かめられなかったものか。
    pub fn only_unplaced_left(&self) -> bool {
        !self.unverified.is_empty() && self.unplaced().len() == self.unverified.len()
    }
}

/// 落ちたチェック 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedCheck {
    pub id: String,
    pub step: String,
    pub operation: String,
    pub expect: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

/// 起票したタスク。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixTask {
    pub scenario: String,
    pub summary: String,
    /// リポジトリからの相対パス。
    pub path: String,
    pub failed: Vec<FailedCheck>,
    /// 修正ループの順番待ちから選んだときの、入った日時（RFC 3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_queue: Option<String>,
    /// 順番待ちに戻った理由（Sakka の仕分けで戻ったとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_reason: Option<String>,
    /// 修正ループの順番待ちから選んだときの、入った理由（`build`: 作る、`failing`: 前から落ちていた）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_as: Option<FixReason>,
    /// タスクの本文（Markdown）。
    #[serde(skip)]
    pub body: String,
}

/// 1 回の試行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixAttempt {
    pub n: u32,
    pub task: String,
    pub worker: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_summary: Option<String>,
    /// 開発役の報告の原因の欄（無ければ無し。「分からない」と同じに扱う）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<ReportedCause>,
    pub worker_exit_code: Option<i32>,
    /// 開発役の CLI がエラーとして出した文（返事の文とは別。無ければ空の文字列。Claude Code と Codex 以外は空）。
    pub worker_error_text: String,
    pub changed_files: Vec<String>,
    pub passed: bool,
    /// 通らなかった理由（1 行）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// この試行の見張りで再実行用スクリプトを作り直したチェック（`<チェック>: <古いスクリプトの誤り>`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repaired_scripts: Vec<String>,
    /// 開発役が動いているあいだに人が付けた記録で変わった状態のファイル（失格に数えない）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub human_records: Vec<String>,
    /// 開発役の作業のあいだの git の動き（HEAD・stash・reflog）。JSON では修正ループの結果の `git_moves` にまとめて出す。
    #[serde(skip)]
    pub git_moves: Vec<GitMove>,
    /// この試行の見張りで確かめられずに終わった自動のチェック（`<シナリオ>/<チェック>` と理由）。
    /// 修正ループの締めの「確かめられなかったチェック」の一覧に使う。
    #[serde(skip)]
    pub unverified: Vec<super::recheck::UnverifiedCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FixOutcome {
    /// 落ちているチェックがない。
    NothingFailing {
        message: String,
        /// 指定された担当のシナリオ（指定がなければ無し）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scenario: Option<String>,
        /// 落ちているが、`--scenario` を付けない修正ループに選ばなかったシナリオ（Sakka の仕分け待ち・オーナーの判断待ち）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        held: Vec<Hold>,
        /// シナリオを指定しないとき: 落ちているチェックは無いが、検証待ちの自動のチェックがあるシナリオ。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pending_scenarios: Vec<String>,
    },
    /// 名指ししたシナリオに落ちているチェックが無く、検証待ちのチェックが確かめられないまま残った
    /// （`--no-model`・`--dry-run`・強いモデルが無い）。開発役は呼んでいない。
    /// `--dry-run` では判定を出さない。それ以外は、呼ぶ側が台本全体をモデルなしで見張り直して判定を出す
    /// （判定は「merge しない」。判定の行で、検証待ちを確かめていないことを言う）。
    PendingLeft {
        scenario: String,
        pending: Vec<String>,
        reason: String,
    },
    /// `dry_run`: 起票まで。
    Planned { task: FixTask },
    /// 確認で断られた。
    Declined { task: FixTask },
    /// 通った。
    Resolved { scenario: String, attempts: Vec<FixAttempt> },
    /// 開発役が台本の場所か原本の場所を変えたので、その試行を失格にした（見張りは回していない）。
    ScriptTouched {
        scenario: String,
        attempts: Vec<FixAttempt>,
        /// 変えたファイルすべて（台本の場所と原本の場所）。
        files: Vec<String>,
        /// そのうち原本の場所にあるもの。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        originals: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    /// 開発役が原因を台本の側と報告したので、残りの試行を回さずに止めた（見張り直していない）。
    ScriptReported {
        scenario: String,
        attempts: Vec<FixAttempt>,
        /// 開発役が書いた、どこがどう食い違うか。
        report: String,
        /// Sakka が前に台本の側ではないと仕分けた発見（また「台本」と報告されたとき。オーナーの判断待ち）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_of: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sakka_reason: Option<String>,
        /// 開発役が原因の欄に書いた、食い違うチェックの id。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<String>,
        /// Sakka が前に台本の側ではないと仕分けた発見のうち、食い違うチェックが 1 つも重ならなかったもの
        /// （違う食い違いなので Sakka の仕分け待ち）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        different_from: Option<String>,
        /// `different_from` の発見の食い違うチェック。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prev_checks: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stuck: Option<RaiseOutcome>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stuck_error: Option<String>,
    },
    /// 上限まで試して通らなかった。
    GaveUp {
        scenario: String,
        attempts: Vec<FixAttempt>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stuck: Option<RaiseOutcome>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stuck_error: Option<String>,
    },
}

impl FixOutcome {
    /// 開発役の作業のあいだの git の動き（試行の順）。開発役を呼んでいなければ空。
    pub fn git_moves(&self) -> Vec<GitMove> {
        match self {
            FixOutcome::Resolved { attempts, .. }
            | FixOutcome::ScriptTouched { attempts, .. }
            | FixOutcome::ScriptReported { attempts, .. }
            | FixOutcome::GaveUp { attempts, .. } => attempts.iter().flat_map(|a| a.git_moves.clone()).collect(),
            FixOutcome::NothingFailing { .. }
            | FixOutcome::PendingLeft { .. }
            | FixOutcome::Planned { .. }
            | FixOutcome::Declined { .. } => Vec::new(),
        }
    }
}

/// 落ちている auto のチェックを持つシナリオ（`only` があればそれだけ）。
/// 依存を満たしているものを先に、一覧の順で選ぶ。
pub fn select_failing(project: &Project, only: Option<&str>) -> Option<String> {
    failing_scenarios(project, only).into_iter().next()
}

/// 落ちている auto のチェックを持つシナリオ（`only` があればそれだけ）。依存を満たしているものを先に、一覧の順。
pub fn failing_scenarios(project: &Project, only: Option<&str>) -> Vec<String> {
    let report = status_report(&project.script);
    let failing = |v: &&daihon_core::ScenarioView| {
        v.status != Status::Declined
            && v.steps.iter().flat_map(|s| &s.checks).any(|c| c.mode.counts_as_auto() && c.status == CheckStatus::Failed)
    };
    let mut cands: Vec<&daihon_core::ScenarioView> =
        report.scenarios.iter().filter(|v| only.is_none_or(|id| id == v.id)).filter(failing).collect();
    cands.sort_by_key(|v| !v.blocked_by.is_empty());
    cands.into_iter().map(|v| v.id.clone()).collect()
}

/// 検証待ち（記録が無い・検証待ちに戻された・定義が変わって記録が古い）の auto のチェック（一覧の順）。
pub fn pending_checks(project: &Project, scenario: &str) -> Vec<String> {
    let report = status_report(&project.script);
    let Some(view) = report.scenario(scenario) else { return Vec::new() };
    if view.status == Status::Declined {
        return Vec::new();
    }
    view.steps
        .iter()
        .flat_map(|s| &s.checks)
        .filter(|c| c.mode.counts_as_auto() && matches!(c.status, CheckStatus::Pending | CheckStatus::Stale))
        .map(|c| c.id.clone())
        .collect()
}

/// 落ちている auto のチェックは無いが、検証待ちの auto のチェックがあるシナリオ（一覧の順）。
pub fn pending_only_scenarios(project: &Project) -> Vec<String> {
    let report = status_report(&project.script);
    report
        .scenarios
        .iter()
        .filter(|v| v.status != Status::Declined)
        .filter(|v| !v.steps.iter().flat_map(|s| &s.checks).any(|c| c.mode.counts_as_auto() && c.status == CheckStatus::Failed))
        .filter(|v| !pending_checks(project, &v.id).is_empty())
        .map(|v| v.id.clone())
        .collect()
}

/// 落ちている auto のチェック。
pub fn failed_checks(project: &Project, scenario: &str) -> Vec<FailedCheck> {
    let report = status_report(&project.script);
    let Some(view) = report.scenario(scenario) else { return Vec::new() };
    let defs: Vec<(String, daihon_core::Check)> = project
        .script
        .scenario(scenario)
        .and_then(|e| e.detail.as_ref())
        .map(|d| d.steps.iter().flat_map(|s| s.checks.iter().map(move |c| (s.title.clone(), c.clone()))).collect())
        .unwrap_or_default();
    view.steps
        .iter()
        .flat_map(|s| s.checks.iter())
        .filter(|c| c.mode.counts_as_auto() && c.status == CheckStatus::Failed)
        .map(|c| {
            let def = defs.iter().find(|(_, d)| d.id == c.id);
            let reason = record_reason(c.record.as_ref());
            let script = project.script_path(scenario, &c.id);
            FailedCheck {
                id: c.id.clone(),
                step: def.map(|(t, _)| t.clone()).unwrap_or_default(),
                operation: def.map(|(_, d)| d.operation.clone()).filter(|o| !o.is_empty()).unwrap_or_else(|| c.text.clone()),
                expect: def.map(|(_, d)| d.expect.clone()).unwrap_or_default(),
                reason: one_line(&reason, FAILED_REASON_MAX),
                script: project.abs(&script).is_file().then_some(script),
            }
        })
        .collect()
}

/// 記録から落ちた理由の 1 行を取り出す（要約、ログの最後の行、終了コードの順）。
pub(crate) fn record_reason(record: Option<&daihon_core::Record>) -> String {
    daihon_core::failure_reason(record)
}

/// タスクを起票する（`<リポジトリ>/.kantoku/tasks/<日時>-<シナリオ><suffix>.md`）。
pub fn write_task(root: &Path, project: &Project, scenario: &str, stamp: &str, suffix: &str, note: Option<&str>) -> Result<FixTask, String> {
    let ctx = worker_context(&project.script, scenario).map_err(|e| e.to_string())?;
    let failed = failed_checks(project, scenario);
    let mut body = format!("# タスク: {scenario} の落ちたチェックを通す（足りない機能を作る）\n\n");
    body.push_str(&format!("- 起票: {}\n- シナリオ: {} — {}\n", chrono::Local::now().to_rfc3339(), scenario, ctx.summary));
    if let Some(n) = note {
        body.push_str(&format!("- {n}\n"));
    }
    body.push_str("\n## 落ちたチェック\n");
    for f in &failed {
        body.push_str(&format!("\n### {}（{}）\n- 操作: {}\n- 期待: {}\n- 落ちた理由: {}\n", f.id, f.step, f.operation, f.expect, f.reason));
        if let Some(s) = &f.script {
            body.push_str(&format!("- 見張りの再実行用スクリプト（読むだけ）: `{s}`\n"));
        }
    }
    if failed.is_empty() {
        let pending = pending_checks(project, scenario);
        if !pending.is_empty() {
            body.push_str(&format!(
                "\n落ちたチェックはありません。まだ確かめていない自動のチェック（{}）が通るように作ります。\n",
                pending.join(", ")
            ));
        }
    }
    body.push_str(&script_stop::previous_stop_section(project, scenario));
    body.push_str(&change_rules_section(project, &original_dirs(root).unwrap_or_default()));
    body.push_str(&script_stop::cause_section());
    body.push_str(&rerun_section(project, scenario));
    body.push_str("\n---\n\n");
    body.push_str(&ctx.render_markdown());
    let state = crate::watch::state_dir_for(root);
    crate::watch::ensure_state_dir(&state).map_err(|e| e.to_string())?;
    let dir = state.join("tasks");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = format!("{stamp}-{scenario}{suffix}.md");
    std::fs::write(dir.join(&name), &body).map_err(|e| format!("{name}: {e}"))?;
    Ok(FixTask {
        scenario: scenario.to_string(),
        summary: ctx.summary,
        path: format!("{}/tasks/{name}", crate::watch::STATE_DIR_NAME),
        failed,
        from_queue: None,
        queue_reason: None,
        queued_as: None,
        body,
    })
}

/// 担当シナリオのチェックが、再実行用スクリプトで確かめられるかどうか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunAvailability {
    /// 今の定義に合った再実行用スクリプトがある（パスはルートからの相対）。
    Script(String),
    /// 人の確認（`[manual:…]`）。
    Human(Vec<String>),
    /// スクリプトはあるが、定義が変わって古い。
    Stale(String),
    /// スクリプトがまだない。
    Missing,
}

/// 担当シナリオのチェックを、一覧の順に、再実行用スクリプトで確かめられるかどうかで分ける。
pub fn rerun_availability(project: &Project, scenario: &str) -> Vec<(String, RerunAvailability)> {
    let Some(entry) = project.script.scenario(scenario) else { return Vec::new() };
    entry
        .checks()
        .map(|c| {
            let script = project.script_path(scenario, &c.id);
            let a = if !c.mode.counts_as_auto() {
                RerunAvailability::Human(c.reasons.clone())
            } else if !project.abs(&script).is_file() {
                RerunAvailability::Missing
            } else if project.script_is_current(scenario, &c.id) {
                RerunAvailability::Script(script)
            } else {
                RerunAvailability::Stale(script)
            };
            (c.id.clone(), a)
        })
        .collect()
}

/// 変えてはいけないものの節（原本の場所と台本の場所だけ）。
fn change_rules_section(project: &Project, originals: &[String]) -> String {
    let dir = project.script.dir.trim_end_matches('/');
    let scripts = project.script_path("<シナリオ>", "<チェック>.sh");
    let scripts_dir = scripts.split("/<シナリオ>").next().unwrap_or(&scripts).to_string();
    let here = if originals.is_empty() {
        format!(
            "（このリポジトリでは `{}` でも `{}/{}` でも決まっていません）",
            super::TRACKED_GUARD_FILE,
            crate::watch::STATE_DIR_NAME,
            super::GUARD_FILE
        )
    } else {
        format!("（このリポジトリでは {}）", originals.iter().map(|d| format!("`{d}/`")).collect::<Vec<_>>().join("・"))
    };
    format!(
        "\n## 変えてはいけないもの\n\n\
         - 変えてはいけないのは、次の 2 つの場所だけです。\n  \
         - 原本の場所: 道具のリポジトリにある、試験台・見本の原本{here}\n  \
         - 台本の場所: 台本ディレクトリ `{dir}/`（台本・チェックの定義・再実行用スクリプト `{scripts_dir}/`）\n\
         - 原本の場所か台本の場所を変えた試行は、見張りの結果にかかわらず失格になります。\n\
         - リポジトリのルートの `{guard}` は守るファイルです（原本の場所と道具の作り直しのコマンドを決める）。変えた試行も失格になります。\n\
         - 見本を一時フォルダに写して修正ループを回しているときの写した先（`bin/` など）は、開発中のプロダクトそのものなので、直してかまいません。\n\
         - チェックと製品や原本が食い違っていたら、自分で合わせずに、詰まりとして報告してください（`KANTOKU_SUMMARY` に、どこがどう食い違うかを書き、原因の欄を `KANTOKU_CAUSE: 台本` にする）。\n\
         - {REQUIREMENT_RULE}\n\
         - {HUMAN_CHECK_RULE}人の確認のチェック（`daihon check`・`daihon approve`・ページのボタン）は開発役からは記録できず、断られます。目印の環境変数を外すなどして記録しようとせず、人の確認が要るところは詰まりとして報告してください。\n",
        guard = super::TRACKED_GUARD_FILE
    )
}

/// 要件が求めていない決まりや既存のテストの期待値を変えて通さない、という決まり（1 つの項目）。
pub(crate) const REQUIREMENT_RULE: &str = "シナリオの要件が求めていないのに、README や仕様書に書いてある決まり、既存のテストの期待値を変えないと通らないときは、変えずに、原因を『台本』として報告する（`KANTOKU_CAUSE: 台本`）。";

/// 人の確認についての決まり（Daihon の `daihon_core::human_log::HUMAN_CHECK_RULE` と同じ文）。
pub(crate) const HUMAN_CHECK_RULE: &str = "人の確認は人が行う決まり。回避せず、詰まりとして報告する。";

/// 終わったと言う前に、担当シナリオの再実行用スクリプトを走らせる節。
fn rerun_section(project: &Project, scenario: &str) -> String {
    let checks = rerun_availability(project, scenario);
    let mut s = format!(
        "\n## 終わったと言う前に: 再実行用スクリプトを走らせる\n\n\
         終わったと言う前に、担当シナリオの再実行用スクリプト（見張り役が残したもの）を、リポジトリのルートで自分で走らせてください。\
         モデルは使わず、台本の記録も変えません。\n\n\
         ```sh\nkantoku watch --once --scenario {scenario} --no-model --no-record\n```\n\n\
         - チェックごとに、通った・落ちた（理由 1 行）・走らせていない（理由）が出ます。落ちたチェックがあれば終了コードは 0 になりません。\n\
         - 落ちたものがあれば直して、もう一度走らせます。通ってから終えてください。\n\
         - ここで通っても記録にはなりません。チェックを付けるのは今までどおり見張り役だけです。\n"
    );
    let ok: Vec<_> = checks.iter().filter_map(|(id, a)| matches!(a, RerunAvailability::Script(_)).then_some((id, a))).collect();
    let ng: Vec<_> = checks.iter().filter(|(_, a)| !matches!(a, RerunAvailability::Script(_))).collect();
    s.push_str("\n### 再実行用スクリプトで確かめられるチェック\n\n");
    if ok.is_empty() {
        s.push_str("（なし）\n");
    }
    for (id, a) in ok {
        if let RerunAvailability::Script(p) = a {
            s.push_str(&format!("- {id}: `{p}`\n"));
        }
    }
    s.push_str("\n### 再実行用スクリプトで確かめられないチェック\n\n");
    if ng.is_empty() {
        s.push_str("（なし）\n");
    } else {
        s.push_str(
            "次のチェックは再実行では結果が出ません。下の担当シナリオの手順（操作と期待）を読んで、自分で手順を踏んで確かめてください\
             （人の確認のチェックは、記録は人が付けます。できる範囲で手順をたどって確かめるだけにします）。\n\n",
        );
    }
    for (id, a) in ng {
        let why = match a {
            RerunAvailability::Stale(p) => format!("定義が変わって、再実行用スクリプト `{p}` が古い"),
            RerunAvailability::Missing => "再実行用スクリプトがまだない".to_string(),
            RerunAvailability::Human(r) if r.is_empty() => "人の確認（manual）のチェック".to_string(),
            RerunAvailability::Human(r) => format!("人の確認（manual:{}）のチェック", r.join(",")),
            RerunAvailability::Script(_) => unreachable!(),
        };
        s.push_str(&format!("- {id}: {why}\n"));
    }
    s
}

/// 開発役に渡すプロンプト。
pub fn developer_prompt(project: &Project, task: &FixTask) -> String {
    let dir = project.script.dir.trim_end_matches('/');
    format!(
        "あなたは Kantoku の開発役エージェントです。見張り役の検証で、下のシナリオのチェックが落ちています。\
         足りない機能を実装して、落ちたチェックが通るようにしてください。終わったら Kantoku の見張り役が手順を実際に踏んで確かめ直します。\n\n\
         守ること:\n\
         - 台本ディレクトリ `{dir}/`（中身も state/ も）を変えない。チェックを付けるのは見張り役だけです。変えた回は失敗として扱います。\n\
         - `.kantoku/` を変えない。自分で「通った」と記録しない。\n\
         - 鍵・トークン・実在のホスト名・個人の情報を書かない。\n\
         - 最後に `KANTOKU_SUMMARY: <したことを 1 行で>` を出す。\n\
         {}\n\
         ---\n\n{}",
        super::REPORTING_RULES,
        task.body
    )
}

fn script_guard_notice(
    root: &Path,
    scenario: &str,
    worker: &str,
    scripts: &[String],
    originals: &[String],
    key_suffix: &str,
) -> Result<Option<String>, String> {
    let list = |fs: &[String]| fs.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n");
    let mut changed = String::new();
    if !originals.is_empty() {
        changed.push_str(&format!("■ 変えたファイル（原本の場所: 試験台・見本の原本）\n{}\n\n", list(originals)));
    }
    if !scripts.is_empty() {
        changed.push_str(&format!("■ 変えたファイル（台本の場所: 台本・チェックの定義・再実行用スクリプト）\n{}\n\n", list(scripts)));
    }
    let body = format!(
        "■ 開発役（{worker}）の試行を失格にしました（{scenario}）\n\
         開発役が、変えてはいけない原本の場所か台本の場所を変えました。\
         この試行は見張りの結果にかかわらず失格で、見張りは回していません（記録は「通った」にしていません）。修正ループも止めました。merge しません。\n\n\
         {changed}\
         ■ 次にすること\n  Kantoku はファイルを戻していません。中身を確かめ、要らなければ git で戻してください\n  （git status で確かめ、git checkout -- <ファイル> や git clean で戻す）。\n  \
         チェックと製品や原本が食い違っているなら、原本や台本を直すかどうかを人が決めてください。\n  \
         台本の中身は Sakka が、状態は Kantoku の見張りだけが書きます（agent-cannot-check）。\n"
    );
    let files: Vec<String> = originals.iter().chain(scripts).cloned().collect();
    let n = Notice::new(
        NoticeKind::ScriptGuard,
        format!("script-guard:{scenario}:{key_suffix}"),
        format!("開発役の試行を失格にした（{}）: {scenario}", files.join(", ")),
        body,
    )
    .with_data(serde_json::json!({
        "scenario": scenario,
        "worker": worker,
        "disqualified": true,
        "files": files,
        "original_files": originals,
        "script_files": scripts,
    }));
    let mut ledger = Ledger::load_for_root(root);
    Ok(match notice::send_once(&FileSink::for_root(root), &mut ledger, &n)? {
        SendOutcome::Sent(r) => Some(r.location),
        SendOutcome::AlreadySent { .. } => None,
    })
}

/// 修正ループが動いている印のファイル（リポジトリのルートからの相対パス）。Daihon の
/// `daihon_core::statelock::KANTOKU_FIX_MARK` と同じ場所にする（Daihon はここのロックで見分ける）。
pub const FIX_RUNNING_MARK: &str = ".kantoku/fix/running.lock";

/// 修正ループが動いている印（[`FIX_RUNNING_MARK`]）。
/// OS のファイルロック（`flock`）を持ち、手放すと外して消す。落ちたときも OS がロックを外すので、
/// 残ったファイルは「動いている」に数えられない。ほかの修正ループが持っているときは何もしない。
pub struct FixRunningMark {
    lock: Option<crate::watch::FileLock>,
}

impl FixRunningMark {
    pub fn path(root: &Path) -> std::path::PathBuf {
        root.join(FIX_RUNNING_MARK)
    }

    pub fn hold(root: &Path) -> FixRunningMark {
        let _ = crate::watch::ensure_state_dir(&crate::watch::state_dir_for(root));
        let lock = crate::watch::FileLock::try_acquire(&Self::path(root)).ok().flatten();
        FixRunningMark { lock }
    }
}

impl Drop for FixRunningMark {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            let path = lock.path().to_path_buf();
            drop(lock);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 修正ループの結果と、開発役を呼ぶ前に確かめた検証待ちのチェック。
#[derive(Debug, Clone, PartialEq)]
pub struct FixRun {
    /// 名指ししたシナリオに落ちているチェックが無く、検証待ちのチェックがあったときだけ。
    pub pending: Option<PendingReport>,
    pub outcome: FixOutcome,
}

/// 修正ループを回す。`confirm` は起票したタスクを見せて着手してよいか聞く
/// （`yes` なら呼ばない）。
pub fn run_fix(
    root: &Path,
    developer: &dyn WorkerRunner,
    watch: Arc<dyn WatchRunner>,
    opts: &FixOptions,
    confirm: &mut dyn FnMut(&FixTask) -> bool,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<FixOutcome, String> {
    run_fix_full(root, developer, watch, opts, confirm, progress).map(|r| r.outcome)
}

/// [`run_fix`] に、先に確かめた検証待ちのチェックを添えて返す。
///
/// `--scenario` で名指ししたシナリオに落ちている auto のチェックが無く、検証待ちの auto のチェックが
/// あるときは、開発役を呼ぶ前に、そのシナリオを（依存を無視して）強いモデルつきの見張りで確かめる。
/// 落ちたものがあれば、そのまま修正ループに入る。どれも通れば落ちているチェックは無しとして返し、
/// 呼ぶ側が台本全体を見張り直して判定を出す。確かめられないまま残れば [`FixOutcome::PendingLeft`]。
pub fn run_fix_full(
    root: &Path,
    developer: &dyn WorkerRunner,
    watch: Arc<dyn WatchRunner>,
    opts: &FixOptions,
    confirm: &mut dyn FnMut(&FixTask) -> bool,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<FixRun, String> {
    let pending = verify_pending_first(root, &watch, opts, progress)?;
    if let Some(p) = &pending {
        let project = notice::open_project(root)?;
        if !p.unverified.is_empty() && select_failing(&project, Some(&p.scenario)).is_none() {
            let outcome = FixOutcome::PendingLeft {
                scenario: p.scenario.clone(),
                pending: p.unverified.clone(),
                reason: p.reason.clone().unwrap_or_default(),
            };
            return Ok(FixRun { pending, outcome });
        }
    }
    let mut outcome = run_fix_inner(root, developer, watch, opts, confirm, progress)?;
    if let (Some(p), FixOutcome::NothingFailing { message, .. }) = (&pending, &mut outcome) {
        *message = format!("`{}` の検証待ちのチェックを確かめて、どれも通りました（落ちているチェックは無し）", p.scenario);
    }
    Ok(FixRun { pending, outcome })
}

/// 名指ししたシナリオに落ちている auto のチェックが無く、検証待ちの auto のチェックがあれば、
/// 強いモデルつきの見張りで確かめる（`dry_run`・`pending_blocker` のときは確かめずに残す）。
/// 当てはまらなければ `None`。
fn verify_pending_first(
    root: &Path,
    watch: &Arc<dyn WatchRunner>,
    opts: &FixOptions,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Option<PendingReport>, String> {
    let Some(id) = opts.scenario.as_deref() else { return Ok(None) };
    let project = notice::open_project(root)?;
    if project.script.scenario(id).is_none() || select_failing(&project, Some(id)).is_some() {
        return Ok(None);
    }
    let pending = pending_checks(&project, id);
    if pending.is_empty() {
        return Ok(None);
    }
    drop(project);
    let left = |reason: String| PendingReport {
        scenario: id.to_string(),
        verified: Vec::new(),
        unverified: pending.clone(),
        reason: Some(reason),
        loop_unverified: Vec::new(),
    };
    if opts.dry_run {
        return Ok(Some(left("--dry-run なので確かめていない。タスクも作っていない".into())));
    }
    if let Some(why) = &opts.pending_blocker {
        return Ok(Some(left(format!("{why}。開発役は呼んでいない"))));
    }
    progress(&format!(
        "{id} に落ちている auto のチェックは無く、検証待ちのチェック（{}）があるので、開発役を呼ぶ前に強いモデルで確かめます",
        pending.join(", ")
    ));
    // 依存（ほかのシナリオ）が満たされていなくても確かめる。
    let watcher = Watcher::new(WatchTarget::new(root, Some(id.to_string())), watch.clone())
        .skip_unchanged(false)
        .ignore_dependencies(true);
    let outcome = watcher.tick(progress).map_err(|e| format!("見張りを回せません: {e}"))?;
    let report = match &outcome {
        TickOutcome::Ran { report } => report,
        other => return Ok(Some(left(format!("見張りが走らなかった: {}", other.summary_ja())))),
    };
    let checks = report.verify.as_ref().map(|v| v.checks.clone()).unwrap_or_default();
    let mut out = PendingReport {
        scenario: id.to_string(),
        verified: Vec::new(),
        unverified: Vec::new(),
        reason: None,
        loop_unverified: super::recheck::unverified_of(&checks),
    };
    let mut why: Vec<String> = Vec::new();
    for cid in &pending {
        match checks.iter().find(|c| c.scenario == id && &c.check == cid) {
            Some(c) if matches!(c.result, CheckResult::Passed | CheckResult::Failed) => out.verified.push(PendingResult {
                check: cid.clone(),
                passed: c.result == CheckResult::Passed,
                summary: c.summary.clone(),
            }),
            Some(c) => {
                out.unverified.push(cid.clone());
                why.push(format!(
                    "{cid}: {}{}",
                    c.result.label_ja(),
                    c.summary.as_deref().map(|s| format!(" — {}", one_line(s, 120))).unwrap_or_default()
                ));
            }
            None => {
                out.unverified.push(cid.clone());
                why.push(format!("{cid}: 見張りで確かめられなかった"));
            }
        }
    }
    if !why.is_empty() {
        out.reason = Some(why.join(" / "));
    }
    Ok(Some(out))
}

fn run_fix_inner(
    root: &Path,
    developer: &dyn WorkerRunner,
    watch: Arc<dyn WatchRunner>,
    opts: &FixOptions,
    confirm: &mut dyn FnMut(&FixTask) -> bool,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<FixOutcome, String> {
    let mut project = notice::open_project(root)?;
    if let Some(id) = &opts.scenario {
        if project.script.scenario(id).is_none() {
            return Err(format!("シナリオ `{id}` は台本にありません"));
        }
    }
    // 開発役が「台本」と報告して止まり、Sakka の仕分け待ち・オーナーの判断待ちのシナリオは、
    // シナリオを指定しない修正ループでは選ばない（`--scenario` で名指しすれば回す）。
    let held: Vec<Hold> = if opts.scenario.is_none() {
        failing_scenarios(&project, None).iter().filter_map(|s| script_stop::hold(&project, s)).collect()
    } else {
        Vec::new()
    };
    for h in &held {
        progress(&format!("{} を選びませんでした: {}", h.scenario(), h.reason_ja()));
    }
    if let Some(h) = opts.scenario.as_deref().and_then(|id| script_stop::hold(&project, id)) {
        progress(&format!("{}: {}。--scenario で名指しされたので回します", h.scenario(), h.reason_ja()));
    }
    // シナリオを指定しないときは、修正ループの順番待ちの一番古いものを先に選ぶ
    // （「前から落ちていた」はまだ落ちているもの、「作る」は作り終わっていないもの。順番待ちに残っているものがそれ）。
    let from_queue = if opts.scenario.is_none() {
        super::recheck::fix_queue(&project)
            .into_iter()
            .find(|q| q.reason == FixReason::Build || select_failing(&project, Some(&q.scenario)).is_some())
    } else {
        None
    };
    if let Some(q) = &from_queue {
        progress(&format!(
            "修正ループの順番待ちから {} を選びました（入った理由: {}、入った日時: {}{}）",
            q.scenario,
            q.reason.label(),
            super::recheck::short_at(&q.at),
            q.returned.as_ref().map(|r| format!("。戻った理由: {}", r.reason_ja())).unwrap_or_default()
        ));
    }
    let picked = match &from_queue {
        Some(q) => Some(q.scenario.clone()),
        None => match opts.scenario.as_deref() {
            Some(id) => select_failing(&project, Some(id)),
            None => failing_scenarios(&project, None).into_iter().find(|s| !held.iter().any(|h| h.scenario() == s)),
        },
    };
    let Some(scenario) = picked else {
        return Ok(FixOutcome::NothingFailing {
            message: match &opts.scenario {
                Some(id) => format!("`{id}` に落ちている auto のチェックはありません"),
                None if !held.is_empty() => format!(
                    "落ちている auto のチェックがあるシナリオは、どれも待っているので選びませんでした（{}）",
                    held.iter().map(|h| format!("{}: {}", h.scenario(), h.reason_ja())).collect::<Vec<_>>().join(" / ")
                ),
                None => "落ちている auto のチェックはありません".into(),
            },
            scenario: opts.scenario.clone(),
            held,
            pending_scenarios: if opts.scenario.is_none() { pending_only_scenarios(&project) } else { Vec::new() },
        });
    };
    let started = chrono::Local::now().fixed_offset();
    let stamp = started.format("%Y%m%d-%H%M%S").to_string();
    let max = opts.max_retries.max(1);
    let queue_reason = from_queue.as_ref().and_then(|q| q.returned.as_ref()).map(|r| r.reason_ja());
    let queue_note = from_queue
        .as_ref()
        .map(|q| {
            format!(
                "。修正ループの順番待ちから選んだ（入った理由: {}、入った日時: {}{}）",
                q.reason.label(),
                super::recheck::short_at(&q.at),
                queue_reason.as_deref().map(|r| format!("。戻った理由: {r}")).unwrap_or_default()
            )
        })
        .unwrap_or_default();
    let queued_at = from_queue.as_ref().map(|q| q.at.clone());
    let mut task = write_task(root, &project, &scenario, &stamp, "", Some(&format!("試行の上限: {max} 回{queue_note}")))?;
    task.from_queue = queued_at.clone();
    task.queue_reason = queue_reason.clone();
    task.queued_as = from_queue.as_ref().map(|q| q.reason);
    if opts.dry_run {
        return Ok(FixOutcome::Planned { task });
    }
    if !opts.yes && !confirm(&task) {
        return Ok(FixOutcome::Declined { task });
    }
    // 修正ループが動いている印（開発役が動いていて見張りのロックを持っていないあいだも含めて、終えるまで持つ）。
    // Daihon は人の記録を付けた時点でこの印を見て、ページの「前回見たときからの変更」に印を付ける。
    let _running = FixRunningMark::hold(root);
    // 「作る」で順番待ちから選んだシナリオは、落ちたチェックに加えて、まだ確かめていない自動のチェックも通す。
    let mut targets: Vec<String> = task.failed.iter().map(|f| f.id.clone()).collect();
    if from_queue.as_ref().is_some_and(|q| q.reason == FixReason::Build) {
        for id in pending_checks(&project, &scenario) {
            if !targets.contains(&id) {
                targets.push(id);
            }
        }
    }
    // 原本の場所は開発役を動かす前に読む（開発役が設定を変えても見逃さない）。
    let mut originals_dirs = original_dirs(root)?;
    // 守るファイル（`.kantoku-guard.json`）も、変えたら失格にする（原本の場所と同じ扱い）。
    for f in super::PROTECTED_FILES {
        if !originals_dirs.iter().any(|d| d == f) {
            originals_dirs.push((*f).to_string());
        }
    }
    // 閉じ込め（`[confine]`）が off でないプロジェクトでは、`.daihon.toml` も変えたら失格にする
    // （開発役が自分で閉じ込めを緩められないように）。
    let confine_file = crate::confine::CONFIG_FILE;
    if crate::confine::active(root) && !originals_dirs.iter().any(|d| d == confine_file) {
        originals_dirs.push(confine_file.to_string());
    }
    let mut attempts: Vec<FixAttempt> = Vec::new();
    for n in 1..=max {
        if n > 1 {
            project.reload().map_err(|e| e.to_string())?;
            let prev = attempts.last().and_then(|a| a.reason.clone()).unwrap_or_default();
            task = write_task(
                root,
                &project,
                &scenario,
                &stamp,
                &format!("-retry{n}"),
                Some(&format!("試行 {n} / {max}。前回はまだ通らなかった: {prev}")),
            )?;
            task.from_queue = queued_at.clone();
            task.queue_reason = queue_reason.clone();
            task.queued_as = from_queue.as_ref().map(|q| q.reason);
        }
        progress(&format!("試行 {n}/{max}: 開発役（{}）に {} を渡します", developer.name(), task.path));
        let prompt = developer_prompt(&project, &task);
        // 開発役が動いているあいだに人が付けた記録を見分けるため、人の記録の控えの長さを控える。
        let human_mark = human_log_mark(root);
        // 開発役の作業の前と後の git の状態（HEAD・stash・reflog）を控える（知らせるだけ。判定は変えない）。
        let git_before = GitSnapshot::capture(root);
        let result = run_worker(
            developer,
            &WorkerTask {
                worker: developer.kind(),
                prompt: prompt.clone(),
                workdir: root.to_path_buf(),
                timeout: opts.timeout,
                // 開発役の目印と中から呼ばれた印。この環境からは人の記録（daihon check・daihon approve・ページの記録）も、
                // 入口からの頼み・修正ループの順番待ちの書き換えもできない。
                env: developer_env(),
            },
        );
        let git_moves = git_before.moves(&GitSnapshot::capture(root), n);
        for m in &git_moves {
            progress(&m.render_line());
        }
        let transcript = save_transcript(root, &format!("tasks/{stamp}-{scenario}-attempt{n}.log"), &prompt, &result);
        let changed: Vec<String> = result.changed_files.iter().map(|f| f.path.clone()).collect();
        let mut attempt = FixAttempt {
            n,
            task: task.path.clone(),
            worker: developer.name(),
            worker_summary: result.markers.summary.clone(),
            cause: script_stop::parse_cause(&result.stdout),
            worker_exit_code: result.exit_code,
            worker_error_text: result.error_text.clone(),
            changed_files: changed.clone(),
            passed: false,
            reason: None,
            diagnosis: None,
            transcript,
            repaired_scripts: Vec::new(),
            human_records: Vec::new(),
            git_moves,
            unverified: Vec::new(),
        };
        if let Some(e) = run_failure("開発役", &result) {
            attempt.reason = Some(e.clone());
            attempts.push(attempt);
            if result.spawn_error.is_some() {
                return Err(e);
            }
            continue;
        }
        let mut touched = script_changes(root, &result);
        let humans = human_recorded(root, &human_mark, &touched);
        if !humans.is_empty() {
            touched.retain(|f| !humans.contains(f));
            progress(&format!(
                "試行 {n}/{max}: 開発役が動いているあいだに人が付けた記録（{}）は、台本の場所の変更として数えません",
                humans.join(", ")
            ));
            attempt.human_records = humans;
        }
        let originals = original_changes(&originals_dirs, &result);
        if !touched.is_empty() || !originals.is_empty() {
            let mut why = Vec::new();
            let (confine_cfg, originals_rest): (Vec<&String>, Vec<&String>) =
                originals.iter().partition(|f| f.as_str() == confine_file);
            let (guarded, plain): (Vec<&String>, Vec<&String>) =
                originals_rest.into_iter().partition(|f| super::PROTECTED_FILES.contains(&f.as_str()));
            if !confine_cfg.is_empty() {
                why.push(format!("閉じ込めの設定がある {confine_file} を変えた"));
            }
            if !plain.is_empty() {
                why.push(format!("原本の場所の {} を変えた", plain.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if !guarded.is_empty() {
                why.push(format!("守るファイルの {} を変えた", guarded.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if !touched.is_empty() {
                why.push(format!("台本の場所の {} を変えた", touched.join(", ")));
            }
            attempt.reason = Some(format!("失格: 開発役が{}", why.join("。")));
            attempts.push(attempt);
            let notice = script_guard_notice(root, &scenario, &developer.name(), &touched, &originals, &format!("{stamp}-{n}"))?;
            let mut files = originals.clone();
            files.extend(touched);
            return Ok(FixOutcome::ScriptTouched { scenario, attempts, files, originals, notice });
        }
        // 原因が「台本」なら、見張り直しも残りの試行も回さずに止めて、詰まりとして Sakka に渡す。
        if attempt.cause == Some(ReportedCause::Script) {
            let report = attempt
                .worker_summary
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "（開発役は、どこがどう食い違うかを書いていない）".into());
            let checks = script_stop::parse_cause_checks(&result.stdout);
            let followup = script_stop::classify_followup(&project, &scenario, &checks);
            attempt.reason = Some(format!("開発役が原因を台本の側と報告した: {}", one_line(&report, 200)));
            attempts.push(attempt);
            let checks_part =
                if checks.is_empty() { String::new() } else { format!("（食い違うチェック: {}）", checks.join(", ")) };
            progress(&match &followup {
                None => format!(
                    "試行 {n}/{max}: 開発役が台本の側の食い違いと報告した{checks_part}ので、残りの試行を回さずに修正ループを止めます（見張り直しません）"
                ),
                Some(Followup::Different { finding: prev, prev_checks }) => format!(
                    "試行 {n}/{max}: 開発役が台本の側の食い違いと報告した{checks_part}ので、残りの試行を回さずに修正ループを止めます（見張り直しません）。\
                     Sakka が前に台本の側ではないと仕分けた発見 {prev}（食い違うチェック: {}）とは違う食い違いなので、Sakka に渡します",
                    prev_checks.join(", ")
                ),
                Some(Followup::Same { finding: prev, .. }) => format!(
                    "試行 {n}/{max}: Sakka が台本の側ではないと仕分けた（発見 {prev}）のに、開発役がまた台本の側と報告したので、残りの試行を回さずに修正ループを止めます（オーナーの判断待ち）"
                ),
            });
            let (stuck, stuck_error) = match raise_for_script_report(
                root,
                &project,
                // 同じ秒に続けて止まっても別の詰まりとして知らせる（細かい日時と、それまでの止まりの数）。
                &format!(
                    "fix/{scenario}/{}/script-cause-{n}/{}",
                    started.format("%Y%m%dT%H%M%S%.6f"),
                    script_stop::stops(&project, &scenario).len() + 1
                ),
                &scenario,
                tried_attempts(&attempts),
                &report,
                &checks,
                n,
                max,
                followup.clone(),
            ) {
                Ok(r) => (Some(r), None),
                Err(e) => (None, Some(e)),
            };
            let (repeat_of, sakka_reason, different_from, prev_checks) = match followup {
                Some(Followup::Same { finding, sakka_reason }) => (Some(finding), Some(sakka_reason), None, Vec::new()),
                Some(Followup::Different { finding, prev_checks }) => (None, None, Some(finding), prev_checks),
                None => (None, None, None, Vec::new()),
            };
            return Ok(FixOutcome::ScriptReported {
                scenario,
                attempts,
                report,
                repeat_of,
                sakka_reason,
                checks,
                different_from,
                prev_checks,
                stuck,
                stuck_error,
            });
        }
        progress(&format!("試行 {n}/{max}: 見張りで {scenario} を確かめ直します"));
        // 担当のシナリオは、依存（ほかのシナリオ）が満たされていなくても確かめる。
        let watcher = Watcher::new(WatchTarget::new(root, Some(scenario.clone())), watch.clone())
            .skip_unchanged(false)
            .ignore_dependencies(true);
        let outcome = watcher.tick(progress).map_err(|e| format!("見張りを回せません: {e}"))?;
        let verify = match &outcome {
            TickOutcome::Ran { report } => report.verify.clone(),
            other => {
                attempt.reason = Some(format!("見張りが走らなかった: {}", other.summary_ja()));
                attempts.push(attempt);
                continue;
            }
        };
        attempt.repaired_scripts = verify
            .iter()
            .flat_map(|v| &v.checks)
            .filter(|c| c.scenario == scenario)
            .filter_map(|c| {
                c.repair
                    .as_ref()
                    .filter(|r| r.outcome == crate::watch::RepairOutcome::Replaced)
                    .map(|r| format!("{}: {}", c.check, r.why))
            })
            .collect();
        attempt.unverified = verify.as_ref().map(|v| super::recheck::unverified_of(&v.checks)).unwrap_or_default();
        for line in &attempt.repaired_scripts {
            progress(&format!("試行 {n}/{max}: 再実行用スクリプトを作り直した — {line}"));
        }
        project.reload().map_err(|e| e.to_string())?;
        let still: Vec<FailedCheck> = failed_checks(&project, &scenario);
        let report = status_report(&project.script);
        let not_passed: Vec<String> = report
            .scenario(&scenario)
            .map(|v| {
                v.steps
                    .iter()
                    .flat_map(|s| &s.checks)
                    .filter(|c| targets.contains(&c.id) && c.status != CheckStatus::Passed)
                    .map(|c| c.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if still.is_empty() && not_passed.is_empty() {
            attempt.passed = true;
            attempts.push(attempt);
            return Ok(FixOutcome::Resolved { scenario, attempts });
        }
        let outcomes = verify.map(|v| v.checks).unwrap_or_default();
        attempt.diagnosis = outcomes.iter().filter(|c| c.scenario == scenario).find_map(|c| c.diagnosis.clone());
        let mut reasons: Vec<String> = still.iter().map(|f| format!("{}: {}", f.id, f.reason)).collect();
        for id in &not_passed {
            if !still.iter().any(|f| &f.id == id) {
                let why = outcomes
                    .iter()
                    .find(|c| c.scenario == scenario && &c.check == id)
                    .map(|c| {
                        format!(
                            "{}{}",
                            c.result.label_ja(),
                            c.summary.as_deref().map(|s| format!("（{s}）")).unwrap_or_default()
                        )
                    })
                    .unwrap_or_else(|| CheckResult::NeedsModel.label_ja().to_string());
                reasons.push(format!("{id}: 通ったと確かめられていない — {why}"));
            }
        }
        attempt.reason = Some(one_line(&reasons.join(" / "), 400));
        attempts.push(attempt);
    }
    // 上限まで試して通らなかった → 詰まりの知らせ。
    let tried = tried_attempts(&attempts);
    let model_diag = attempts.iter().rev().find_map(|a| a.diagnosis.clone());
    let last_reason = attempts.last().and_then(|a| a.reason.clone()).unwrap_or_default();
    // デーモンが回す修正ループでは出さない（デーモンが入れられずに終わった回として数えて知らせる）。
    let raised = if crate::auto_fix::in_daemon_run() {
        None
    } else {
        raise_for_fix(
            root,
            &project,
            &format!("fix/{scenario}/{stamp}"),
            &scenario,
            tried,
            model_diag.as_deref(),
            &last_reason,
            started,
            chrono::Local::now().fixed_offset(),
        )
    };
    let (stuck, stuck_error) = match raised {
        Some(Ok(r)) => (Some(r), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    Ok(FixOutcome::GaveUp { scenario, attempts, stuck, stuck_error })
}

/// 試行を、詰まりの知らせの「試したこと」にする。
fn tried_attempts(attempts: &[FixAttempt]) -> Vec<Attempt> {
    attempts
        .iter()
        .map(|a| Attempt {
            what: format!(
                "試行 {}: 開発役（{}）が {}",
                a.n,
                a.worker,
                a.worker_summary.clone().unwrap_or_else(|| format!("タスク {} に取り組んだ", a.task))
            ),
            why_failed: a.reason.clone().unwrap_or_else(|| "通らなかった".into()),
        })
        .collect()
}

impl FixTask {
    pub fn render_text(&self) -> String {
        let mut o = format!("タスクを起票しました: {}\n  シナリオ: {} — {}\n", self.path, self.scenario, self.summary);
        if let Some(at) = &self.from_queue {
            let why = self.queued_as.map(|r| format!("入った理由: {}、", r.label())).unwrap_or_default();
            o.push_str(&format!("  修正ループの順番待ちから {} を選びました（{why}入った日時: {}）\n", self.scenario, super::recheck::short_at(at)));
            if let Some(r) = &self.queue_reason {
                o.push_str(&format!("    戻った理由: {r}\n"));
            }
        }
        for f in &self.failed {
            o.push_str(&format!("  落ちたチェック {}: {}\n    理由: {}\n", f.id, f.operation, f.reason));
        }
        o
    }
}

#[cfg(test)]
mod running_mark_tests {
    use super::*;

    #[test]
    fn mark_is_held_while_running_and_removed_after() {
        let dir = tempfile::tempdir().unwrap();
        let path = FixRunningMark::path(dir.path());
        {
            let _m = FixRunningMark::hold(dir.path());
            assert!(path.is_file());
            assert!(crate::watch::lock::holder(&path).is_some(), "動いているあいだはロックを持つ");
            assert!(dir.path().join(".kantoku/.gitignore").is_file());
        }
        assert!(!path.exists(), "終えたら消す");
    }
}
