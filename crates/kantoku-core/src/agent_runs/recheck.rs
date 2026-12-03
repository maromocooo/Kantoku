//! 修正ループの最後の、台本全体の見張り直しと merge の判定（Gekidan の
//! `recheck-before-merge`）。
//!
//! 1. 修正ループを始める前に、落ちているチェック（auto も manual も）と理由を
//!    控える（[`Baseline::capture`]）。
//! 2. 担当のシナリオが通ったら、台本全体をモデルなしで見張り直し、見張り役の
//!    記録として残す（依存が満たされていないシナリオも確かめる）。
//! 3. 落ちたチェックを「修正ループのあいだに落ちるようになったもの」と「前から
//!    落ちていたもの」に分ける。前者が 1 つでもあれば「merge しない」。モデルが
//!    要るチェック（再実行用スクリプトがない・古い）は落ちたに数えず、別に出す。
//! 4. 担当のシナリオが通らずに終わったときは、見張り直さずに「merge しない」。
//! 5. 前から落ちていた自動のチェックは、merge してよいかに関わらず、そのシナリオを
//!    修正ループの順番待ち（daihon-core の `state/fix-queue.json`）に入れる。順番待ちは
//!    `kantoku fix --queue` で見られ、シナリオを指定しない修正ループが一番古いものから選ぶ。
//!    落ちていたチェックがどれも落ちていなくなると、見張りが順番待ちから外す。
//!
//! merge そのものはしない（人かとりまとめ役が差分を読んでから行う）。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub use daihon_core::{QueuedCheck, QueuedScenario};
use daihon_core::{status_report, CheckStatus, Enqueued, Project, Status};
use serde::Serialize;

use super::fix::{FixOutcome, FAILED_REASON_MAX};
use super::one_line;
use crate::watch::{CheckResult, TickOutcome, WatchRunner, WatchTarget, Watcher};

/// 修正ループを始める前に落ちていたチェック（`<シナリオ>/<チェック>` → 理由の 1 行）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    pub failed: BTreeMap<String, String>,
}

impl Baseline {
    /// いまの状態から、落ちているチェック（見送りのシナリオは除く）を控える。
    pub fn capture(project: &Project) -> Self {
        Self { failed: failing_now(project) }
    }
}

/// いま落ちているチェック（auto も manual も。見送りのシナリオは除く）。
fn failing_now(project: &Project) -> BTreeMap<String, String> {
    let report = status_report(&project.script);
    let mut out = BTreeMap::new();
    for v in report.scenarios.iter().filter(|v| v.status != Status::Declined) {
        for c in v.steps.iter().flat_map(|s| &s.checks) {
            if c.status == CheckStatus::Failed {
                out.insert(format!("{}/{}", v.id, c.id), one_line(&super::fix::record_reason(c.record.as_ref()), FAILED_REASON_MAX));
            }
        }
    }
    out
}

/// いま有効な修正ループの順番待ち（入った順）。
pub fn fix_queue(project: &Project) -> Vec<QueuedScenario> {
    daihon_core::fix_queue(&project.script)
}

/// 日時（RFC 3339）を `YYYY-MM-DD HH:MM` にする（読めなければそのまま）。
pub fn short_at(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|_| at.to_string())
}

/// `kantoku fix --queue` の文。
pub fn render_queue(queue: &[QueuedScenario]) -> String {
    if queue.is_empty() {
        return "修正ループの順番待ちは空です。\n".into();
    }
    let mut o = format!("修正ループの順番待ち（{} 件。入った順。シナリオを指定しない kantoku fix が上から選ぶ）:\n", queue.len());
    for (i, q) in queue.iter().enumerate() {
        o.push_str(&format!("  {}. {} — {}\n", i + 1, q.scenario, q.summary));
        o.push_str(&format!("     入った日時: {}\n", short_at(&q.at)));
        for c in &q.checks {
            o.push_str(&format!("     - {}: {}\n", c.id, c.reason));
        }
    }
    o
}

/// 順番待ちに入れた（入っていた）シナリオ 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedNote {
    pub scenario: String,
    pub checks: Vec<String>,
    /// 入った日時（RFC 3339）。
    pub at: String,
    /// この修正ループで新しく入れたか（もう入っていたなら false）。
    pub added: bool,
}

/// 前から落ちていたチェックのうち、いま落ちている自動のものを、シナリオごとに順番待ちに入れる。
fn enqueue_already(project: &mut Project, already: &[String], errors: &mut Vec<String>) -> Vec<QueuedNote> {
    let mut by_scenario: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in already {
        if let Some((sid, cid)) = id.split_once('/') {
            by_scenario.entry(sid.to_string()).or_default().push(cid.to_string());
        }
    }
    let mut notes = Vec::new();
    for (sid, checks) in by_scenario {
        let auto: Vec<String> = daihon_core::fix_queue::failing_auto_checks(&project.script, &sid)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| checks.contains(id))
            .collect();
        if auto.is_empty() {
            continue;
        }
        match project.enqueue_fix(&sid, &auto, None) {
            Ok(Enqueued::Added { scenario, checks, at }) => notes.push(QueuedNote { scenario, checks, at, added: true }),
            Ok(Enqueued::Already { scenario, checks, at, .. }) => notes.push(QueuedNote { scenario, checks, at, added: false }),
            Err(e) => errors.push(format!("{sid} を修正ループの順番待ちに入れられませんでした: {e}")),
        }
    }
    notes
}

/// merge してよいか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Merge {
    /// merge してよい。
    Ok,
    /// merge しない。
    Blocked,
}

/// 落ちたチェック 1 つ（`<シナリオ>/<チェック>` と理由の 1 行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecheckFailure {
    pub check: String,
    pub reason: String,
}

/// 台本全体の見張り直しの結果と merge の判定。`kantoku fix --json` の出力の上の段に並ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeReport {
    pub merge: Merge,
    /// 判定の理由（1 行）。
    pub merge_reason: String,
    /// 台本全体を見張り直したか（担当のシナリオが通らなかったときは見張り直さない）。
    pub rechecked: bool,
    /// 見張り直しの要約（1 行）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_summary: Option<String>,
    /// 修正ループのあいだに落ちるようになったチェック（`<シナリオ>/<チェック>`）。
    pub newly_failed: Vec<String>,
    /// 修正ループの前から落ちていたチェック（`<シナリオ>/<チェック>`）。
    pub already_failed: Vec<String>,
    /// モデルが要るチェック（再実行用スクリプトがない・古い。落ちたに数えない）。
    pub needs_model: Vec<String>,
    /// 落ちたチェックの理由（`newly_failed` と `already_failed` の順）。
    pub failures: Vec<RecheckFailure>,
    /// 前から落ちていた自動のチェックで、修正ループの順番待ちに入れた（入っていた）シナリオ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedNote>,
    /// 順番待ちに入れられなかったときの誤り。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue_errors: Vec<String>,
}

impl MergeReport {
    /// 担当のシナリオが通らずに終わった（見張り直さない）。
    pub fn not_resolved(reason: String) -> Self {
        Self {
            merge: Merge::Blocked,
            merge_reason: reason,
            rechecked: false,
            recheck_summary: None,
            newly_failed: Vec::new(),
            already_failed: Vec::new(),
            needs_model: Vec::new(),
            failures: Vec::new(),
            queued: Vec::new(),
            queue_errors: Vec::new(),
        }
    }

    pub fn ok(&self) -> bool {
        self.merge == Merge::Ok
    }

    fn reason_of(&self, id: &str) -> &str {
        self.failures.iter().find(|f| f.check == id).map(|f| f.reason.as_str()).unwrap_or("理由の記録なし")
    }

    /// 端末に出す文（最後の行が判定）。
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        if self.rechecked {
            o.push_str(&format!(
                "台本全体をモデルなしで見張り直しました{}\n",
                self.recheck_summary.as_deref().map(|s| format!("（{s}）")).unwrap_or_default()
            ));
            if self.newly_failed.is_empty() {
                o.push_str("  修正ループのあいだに落ちるようになったチェック: 無し\n");
            } else {
                o.push_str(&format!("  修正ループのあいだに落ちるようになったチェック（{} 件）:\n", self.newly_failed.len()));
                for id in &self.newly_failed {
                    o.push_str(&format!("    - {id}: {}\n", self.reason_of(id)));
                }
            }
            if self.already_failed.is_empty() {
                o.push_str("  前から落ちていたチェック: 無し\n");
            } else {
                o.push_str(&format!(
                    "  前から落ちていたチェック（{} 件。この直しのせいではないので merge を止めない）:\n",
                    self.already_failed.len()
                ));
                for id in &self.already_failed {
                    o.push_str(&format!("    - {id}: {}\n", self.reason_of(id)));
                }
            }
            if self.needs_model.is_empty() {
                o.push_str("  確かめるのにモデルが要るチェック: 無し\n");
            } else {
                o.push_str(&format!(
                    "  確かめるのにモデルが要るチェック（{} 件。再実行用スクリプトがない・古いので落ちたに数えない）:\n",
                    self.needs_model.len()
                ));
                for id in &self.needs_model {
                    o.push_str(&format!("    - {id}\n"));
                }
            }
            for q in &self.queued {
                if q.added {
                    o.push_str(&format!(
                        "  修正ループの順番待ちに {}（{}）を入れました。シナリオを指定しない次の kantoku fix で先に直します（kantoku fix --queue で見る）\n",
                        q.scenario,
                        q.checks.join(", ")
                    ));
                } else {
                    o.push_str(&format!(
                        "  修正ループの順番待ちに {}（{}）はもう入っています（入った日時: {}）\n",
                        q.scenario,
                        q.checks.join(", "),
                        short_at(&q.at)
                    ));
                }
            }
            for e in &self.queue_errors {
                o.push_str(&format!("  ! {e}\n"));
            }
        }
        match self.merge {
            Merge::Ok => o.push_str(&format!("判定: merge してよい（{}）\n", self.merge_reason)),
            Merge::Blocked => o.push_str(&format!("判定: merge しない（{}）\n", self.merge_reason)),
        }
        o
    }
}

/// 修正ループの結果から merge の判定を出す。担当のシナリオが通ったときだけ、
/// 台本全体を `recheck`（モデルなしの見張り）で見張り直す。修正ループが
/// 開発役を動かさずに終わったとき（落ちたチェックがない・起票だけ・断られた）は `None`。
pub fn judge_merge(
    root: &Path,
    outcome: &FixOutcome,
    baseline: &Baseline,
    recheck: Arc<dyn WatchRunner>,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Option<MergeReport>, String> {
    let scenario = match outcome {
        FixOutcome::NothingFailing { .. } | FixOutcome::Planned { .. } | FixOutcome::Declined { .. } => return Ok(None),
        FixOutcome::ScriptTouched { scenario, .. } => {
            return Ok(Some(MergeReport::not_resolved(format!(
                "担当の {scenario} が通っていない。開発役が原本の場所か台本の場所を変えたので試行を失格にした。台本全体は見張り直していない"
            ))))
        }
        FixOutcome::GaveUp { scenario, attempts, .. } => {
            let why = attempts.last().and_then(|a| a.reason.clone()).map(|r| format!("（{}）", one_line(&r, 200))).unwrap_or_default();
            return Ok(Some(MergeReport::not_resolved(format!(
                "担当の {scenario} が通っていない{why}。台本全体は見張り直していない"
            ))));
        }
        FixOutcome::Resolved { scenario, .. } => scenario.clone(),
    };
    progress("台本全体をモデルなしで見張り直します（merge してよいかを決める）");
    let watcher = Watcher::new(WatchTarget::new(root, None), recheck).skip_unchanged(false).ignore_dependencies(true);
    let tick = watcher.tick(progress).map_err(|e| format!("台本全体の見張り直しを回せません: {e}"))?;
    let report = match tick {
        TickOutcome::Ran { report } => report,
        other => {
            let mut r = MergeReport::not_resolved(format!("台本全体の見張り直しが走らなかった: {}", other.summary_ja()));
            r.rechecked = false;
            return Ok(Some(r));
        }
    };
    let verify = report.verify.clone().unwrap_or_default();
    let mut project = crate::notice::open_project(root)?;
    let now = failing_now(&project);

    let mut newly: Vec<String> = Vec::new();
    let mut already: Vec<String> = Vec::new();
    let mut failures: Vec<RecheckFailure> = Vec::new();
    // 記録の上で落ちているもの。
    for (id, reason) in &now {
        if baseline.failed.contains_key(id) {
            already.push(id.clone());
        } else {
            newly.push(id.clone());
        }
        failures.push(RecheckFailure { check: id.clone(), reason: reason.clone() });
    }
    // 記録に残せなかった誤り（スクリプトを走らせられない・記録できない）も、前は落ちていなかったなら新しく落ちたに数える。
    for c in verify.checks.iter().filter(|c| c.result == CheckResult::Error) {
        let id = format!("{}/{}", c.scenario, c.check);
        if now.contains_key(&id) {
            continue;
        }
        let reason = one_line(c.summary.as_deref().unwrap_or("見張りで誤りが出た"), FAILED_REASON_MAX);
        if baseline.failed.contains_key(&id) {
            already.push(id.clone());
        } else {
            newly.push(id.clone());
        }
        failures.push(RecheckFailure { check: id, reason });
    }
    let mut needs_model: Vec<String> = Vec::new();
    for c in verify.checks.iter().filter(|c| matches!(c.result, CheckResult::NeedsModel | CheckResult::StaleScript)) {
        let id = format!("{}/{}", c.scenario, c.check);
        if !now.contains_key(&id) && !needs_model.contains(&id) {
            needs_model.push(id);
        }
    }
    // 理由は「新しく落ちた」→「前から」の順に並べる。
    failures.sort_by_key(|f| (!newly.contains(&f.check), f.check.clone()));
    let passed = verify.checks.iter().filter(|c| c.result == CheckResult::Passed).count();
    let summary = format!(
        "通った {passed}・落ちた {}・モデルが要る {}{}",
        newly.len() + already.len(),
        needs_model.len(),
        if verify.model_calls == 0 { "・モデル呼び出し 0 回".to_string() } else { format!("・モデル呼び出し {} 回", verify.model_calls) }
    );
    let (merge, merge_reason) = if newly.is_empty() {
        (
            Merge::Ok,
            if already.is_empty() {
                format!("担当の {scenario} が通り、ほかに落ちているチェックはない")
            } else {
                format!("担当の {scenario} が通り、新しく落ちたチェックはない。前から落ちていた {} 件は merge を止めない", already.len())
            },
        )
    } else {
        (Merge::Blocked, format!("修正ループのあいだに落ちるようになったチェックがある: {}", newly.join(", ")))
    };
    // 前から落ちていた自動のチェックは、merge してよいかに関わらず順番待ちに入れる。
    let mut queue_errors = Vec::new();
    let queued = enqueue_already(&mut project, &already, &mut queue_errors);
    Ok(Some(MergeReport {
        merge,
        merge_reason,
        rechecked: true,
        recheck_summary: Some(summary),
        newly_failed: newly,
        already_failed: already,
        needs_model,
        failures,
        queued,
        queue_errors,
    }))
}
