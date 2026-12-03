//! 修正ループ（`daihon fix` の後継。設計メモ 5.1・6.2）。
//!
//! 1. 落ちているチェックを状態（daihon-core）から探し、足りない機能のタスクを
//!    `<リポジトリ>/.kantoku/tasks/` に起票する（中身は `worker_context` と、落ちた
//!    チェックの操作・期待・理由）。`dry_run` は起票まで。
//! 2. 確認（`yes` で省略）のあと、開発役のエージェントに着手させ、終わったら
//!    見張り（[`crate::watch::Watcher`] と渡された [`WatchRunner`]）を回す。
//!    落ちたチェックが通るまで、上限回数まで繰り返す。
//! 3. 開発役が台本ディレクトリ（中身でも `state/` でも）を書き換えていたら、
//!    その回は失敗として扱い、見張りを回さずに知らせて止まる。判定は
//!    `script_guard`（実行の前後の `git status` の比較）。書き換えられたファイルを
//!    Kantoku が戻すことはしない。
//! 4. 上限まで試して通らなければ、詰まりの知らせ（[`super::stuck_link::raise_for_fix`]）を出す。
//!
//! 開発役は台本ディレクトリ（再実行用スクリプトを含む）を変えられないので、定義より
//! 厳しいスクリプトのせいで落ちたチェックは、見張りの中で強いモデルが切り分けて作り直す
//! （`watch/verify.rs`・`watch/repair.rs`）。作り直したチェックは試行の
//! `repaired_scripts` に出る。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daihon_core::{status_report, worker_context, CheckStatus, Project, Status};
use serde::Serialize;

use super::stuck_link::raise_for_fix;
use super::{one_line, run_failure, save_transcript, script_changes};
use crate::notice::stuck::{Attempt, RaiseOutcome};
use crate::notice::{self, FileSink, Ledger, Notice, NoticeKind, SendOutcome};
use crate::watch::{CheckResult, TickOutcome, WatchRunner, WatchTarget, Watcher};
use crate::workers::{run_worker, WorkerRunner, WorkerTask};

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
    pub worker_exit_code: Option<i32>,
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
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FixOutcome {
    /// 落ちているチェックがない。
    NothingFailing { message: String },
    /// `dry_run`: 起票まで。
    Planned { task: FixTask },
    /// 確認で断られた。
    Declined { task: FixTask },
    /// 通った。
    Resolved { scenario: String, attempts: Vec<FixAttempt> },
    /// 開発役が台本ディレクトリを書き換えた（見張りは回していない）。
    ScriptTouched {
        scenario: String,
        attempts: Vec<FixAttempt>,
        files: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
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

/// 落ちている auto のチェックを持つシナリオ（`only` があればそれだけ）。
/// 依存を満たしているものを先に、一覧の順で選ぶ。
pub fn select_failing(project: &Project, only: Option<&str>) -> Option<String> {
    let report = status_report(&project.script);
    let failing = |v: &&daihon_core::ScenarioView| {
        v.status != Status::Declined
            && v.steps.iter().flat_map(|s| &s.checks).any(|c| c.mode.counts_as_auto() && c.status == CheckStatus::Failed)
    };
    let mut cands: Vec<&daihon_core::ScenarioView> =
        report.scenarios.iter().filter(|v| only.is_none_or(|id| id == v.id)).filter(failing).collect();
    cands.sort_by_key(|v| !v.blocked_by.is_empty());
    cands.first().map(|v| v.id.clone())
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
        body,
    })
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

fn script_guard_notice(root: &Path, scenario: &str, worker: &str, files: &[String], key_suffix: &str) -> Result<Option<String>, String> {
    let body = format!(
        "■ 開発役（{worker}）が台本ディレクトリを書き換えました（{scenario}）\n\
         この回は失敗として扱い、見張りは回していません。修正ループも止めました。\n\n\
         ■ 書き換えられたファイル\n{}\n\n\
         ■ 次にすること\n  Kantoku はファイルを戻していません。中身を確かめ、要らなければ git で戻してください\n  （git status で確かめ、git checkout -- <ファイル> や git clean で戻す）。\n  台本の中身は Sakka が、状態は Kantoku の見張りだけが書きます（agent-cannot-check）。\n",
        files.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
    );
    let n = Notice::new(
        NoticeKind::ScriptGuard,
        format!("script-guard:{scenario}:{key_suffix}"),
        format!("開発役が台本を書き換えた: {scenario}"),
        body,
    )
    .with_data(serde_json::json!({ "scenario": scenario, "worker": worker, "files": files }));
    let mut ledger = Ledger::load_for_root(root);
    Ok(match notice::send_once(&FileSink::for_root(root), &mut ledger, &n)? {
        SendOutcome::Sent(r) => Some(r.location),
        SendOutcome::AlreadySent { .. } => None,
    })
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
    let mut project = notice::open_project(root)?;
    if let Some(id) = &opts.scenario {
        if project.script.scenario(id).is_none() {
            return Err(format!("シナリオ `{id}` は台本にありません"));
        }
    }
    // シナリオを指定しないときは、修正ループの順番待ちの一番古いもの（まだ落ちているもの）を先に選ぶ。
    let from_queue = if opts.scenario.is_none() {
        daihon_core::fix_queue(&project.script).into_iter().find(|q| select_failing(&project, Some(&q.scenario)).is_some())
    } else {
        None
    };
    if let Some(q) = &from_queue {
        progress(&format!(
            "修正ループの順番待ちから {} を選びました（入った日時: {}）",
            q.scenario,
            super::recheck::short_at(&q.at)
        ));
    }
    let picked = match &from_queue {
        Some(q) => Some(q.scenario.clone()),
        None => select_failing(&project, opts.scenario.as_deref()),
    };
    let Some(scenario) = picked else {
        return Ok(FixOutcome::NothingFailing {
            message: match &opts.scenario {
                Some(id) => format!("`{id}` に落ちている auto のチェックはありません"),
                None => "落ちている auto のチェックはありません".into(),
            },
        });
    };
    let started = chrono::Local::now().fixed_offset();
    let stamp = started.format("%Y%m%d-%H%M%S").to_string();
    let max = opts.max_retries.max(1);
    let queue_note = from_queue
        .as_ref()
        .map(|q| format!("。修正ループの順番待ちから選んだ（入った日時: {}）", super::recheck::short_at(&q.at)))
        .unwrap_or_default();
    let queued_at = from_queue.as_ref().map(|q| q.at.clone());
    let mut task = write_task(root, &project, &scenario, &stamp, "", Some(&format!("試行の上限: {max} 回{queue_note}")))?;
    task.from_queue = queued_at.clone();
    if opts.dry_run {
        return Ok(FixOutcome::Planned { task });
    }
    if !opts.yes && !confirm(&task) {
        return Ok(FixOutcome::Declined { task });
    }
    let targets: Vec<String> = task.failed.iter().map(|f| f.id.clone()).collect();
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
        }
        progress(&format!("試行 {n}/{max}: 開発役（{}）に {} を渡します", developer.name(), task.path));
        let prompt = developer_prompt(&project, &task);
        let result = run_worker(
            developer,
            &WorkerTask { worker: developer.kind(), prompt: prompt.clone(), workdir: root.to_path_buf(), timeout: opts.timeout },
        );
        let transcript = save_transcript(root, &format!("tasks/{stamp}-{scenario}-attempt{n}.log"), &prompt, &result);
        let changed: Vec<String> = result.changed_files.iter().map(|f| f.path.clone()).collect();
        let mut attempt = FixAttempt {
            n,
            task: task.path.clone(),
            worker: developer.name(),
            worker_summary: result.markers.summary.clone(),
            worker_exit_code: result.exit_code,
            changed_files: changed.clone(),
            passed: false,
            reason: None,
            diagnosis: None,
            transcript,
            repaired_scripts: Vec::new(),
        };
        if let Some(e) = run_failure("開発役", &result) {
            attempt.reason = Some(e.clone());
            attempts.push(attempt);
            if result.spawn_error.is_some() {
                return Err(e);
            }
            continue;
        }
        let touched = script_changes(root, &result);
        if !touched.is_empty() {
            attempt.reason = Some(format!("開発役が台本ディレクトリを書き換えた: {}", touched.join(", ")));
            attempts.push(attempt);
            let notice = script_guard_notice(root, &scenario, &developer.name(), &touched, &format!("{stamp}-{n}"))?;
            return Ok(FixOutcome::ScriptTouched { scenario, attempts, files: touched, notice });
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
    let tried: Vec<Attempt> = attempts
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
        .collect();
    let model_diag = attempts.iter().rev().find_map(|a| a.diagnosis.clone());
    let last_reason = attempts.last().and_then(|a| a.reason.clone()).unwrap_or_default();
    let (stuck, stuck_error) = match raise_for_fix(
        root,
        &project,
        &format!("fix/{scenario}/{stamp}"),
        &scenario,
        tried,
        model_diag.as_deref(),
        &last_reason,
        started,
        chrono::Local::now().fixed_offset(),
    ) {
        Some(Ok(r)) => (Some(r), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    Ok(FixOutcome::GaveUp { scenario, attempts, stuck, stuck_error })
}

impl FixTask {
    pub fn render_text(&self) -> String {
        let mut o = format!("タスクを起票しました: {}\n  シナリオ: {} — {}\n", self.path, self.scenario, self.summary);
        if let Some(at) = &self.from_queue {
            o.push_str(&format!("  修正ループの順番待ちから {} を選びました（入った日時: {}）\n", self.scenario, super::recheck::short_at(at)));
        }
        for f in &self.failed {
            o.push_str(&format!("  落ちたチェック {}: {}\n    理由: {}\n", f.id, f.operation, f.reason));
        }
        o
    }
}
