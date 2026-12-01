//! 見張り・修正ループから詰まりの知らせ（`notice::stuck`、設計メモ 6.2）へのつなぎ。
//!
//! * 見張り: 同じチェック（同じ定義）が見張りのたびに落ち続け、最初に落ちてから
//!   `unresolved_minutes` 分たった → 「未解決のまま一定時間」。
//! * 修正ループ: 上限まで試して通らない → 「試行が全敗」。
//!
//! どちらも [`StuckReport`] を組み立てて [`stuck::raise`] を呼ぶ（発見を置き、
//! 試験用の出力先に 1 回だけ出す）。原因の見立ては、強いモデルの診断があれば
//! それを、なければ最後の失敗の理由からの決め打ちの推定を使う。

use std::path::Path;

use chrono::{DateTime, FixedOffset};
use daihon_core::{status_report, Project, Record, RecordState, Status};

use super::one_line;
use crate::notice::stuck::{
    self, default_choices, dependents, scenario_line, should_notify, Attempt, Diagnosis, RaiseOutcome, StuckReport,
    StuckSituation,
};
use crate::notice::{FileSink, Ledger, NoticeConfig};
use crate::watch::CheckOutcome;

/// 強いモデルの診断があるときの確からしさ。【仮決め】
pub const MODEL_CONFIDENCE: f64 = 0.6;
/// 決め打ちの推定の確からしさ。【仮決め】
pub const HEURISTIC_CONFIDENCE: f64 = 0.3;

/// 原因の見立て。
pub fn diagnosis(model: Option<&str>, last_reason: &str) -> Diagnosis {
    match model.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Diagnosis { cause: one_line(d, 200), confidence: MODEL_CONFIDENCE, basis: Some("強いモデルの診断".into()) },
        None => Diagnosis {
            cause: if last_reason.trim().is_empty() {
                "原因は分かっていない（失敗の理由が記録されていない）".into()
            } else {
                format!("最後の失敗の理由のとおり: {}", one_line(last_reason, 160))
            },
            confidence: HEURISTIC_CONFIDENCE,
            basis: Some("最後の失敗からの推定。モデルは使っていない".into()),
        },
    }
}

/// 止まっている間も進んでいる作業: このシナリオに依存していない、まだ通っていない
/// ほかのシナリオ（関係のないものは止めない）。
pub fn still_moving(project: &Project, scenario: &str) -> Vec<String> {
    let deps = dependents(project, scenario);
    let report = status_report(&project.script);
    let mut out: Vec<String> = report
        .scenarios
        .iter()
        .filter(|v| v.id != scenario && !deps.contains(&v.id))
        .filter(|v| v.blocked_by.is_empty())
        .filter(|v| !matches!(v.status, Status::Passed | Status::Declined | Status::Undetailed))
        .take(3)
        .map(|v| format!("{}（{}）は止めていない", v.id, v.summary))
        .collect();
    if out.is_empty() {
        out.push("ほかのシナリオの見張りはそのまま続けている".into());
    }
    out
}

fn record_reason(r: &Record) -> String {
    if let Some(s) = r.evidence.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        return one_line(s, 160);
    }
    match r.evidence.exit_code {
        Some(c) => format!("終了コード {c}"),
        None => "理由の記録なし".into(),
    }
}

fn parse_at(r: &Record) -> Option<DateTime<FixedOffset>> {
    r.at.as_deref().and_then(|a| DateTime::parse_from_rfc3339(a).ok())
}

/// 今の結果から遡って、同じ定義のまま続けて落ちている記録（古い順）。
pub fn failing_chain(project: &Project, scenario: &str, check: &str) -> Vec<Record> {
    let Some(entry) = project.script.state.scenarios.get(scenario).and_then(|s| s.checks.get(check)) else {
        return Vec::new();
    };
    let Some(cur) = entry.result.clone().filter(|r| r.state == RecordState::Failed) else {
        return Vec::new();
    };
    let mut chain = vec![cur.clone()];
    for r in entry.history.iter().rev() {
        if r.state == RecordState::Failed && r.def_hash == cur.def_hash {
            chain.push(r.clone());
        } else {
            break;
        }
    }
    chain.reverse();
    chain
}

/// 見張りで落ちたチェック 1 つについて、落ち続けていて一定時間たっていれば
/// 詰まりの知らせを出す。出さなければ `None`。
pub fn raise_for_watch(
    root: &Path,
    project: &Project,
    outcome: &CheckOutcome,
    cfg: &NoticeConfig,
    now: DateTime<FixedOffset>,
) -> Option<Result<RaiseOutcome, String>> {
    let chain = failing_chain(project, &outcome.scenario, &outcome.check);
    // 1 回落ちただけでは「落ち続けている」としない。
    if chain.len() < 2 {
        return None;
    }
    let since = parse_at(&chain[0])?;
    let situation = StuckSituation { since: Some(since), ..Default::default() };
    let trigger = should_notify(&situation, &cfg.stuck, now)?;
    let sid = &outcome.scenario;
    let attempts: Vec<Attempt> = chain
        .iter()
        .rev()
        .take(5)
        .rev()
        .map(|r| Attempt {
            what: format!(
                "見張り（{}{}、{}）で {} を確かめた",
                r.by,
                r.actor.as_deref().map(|a| format!(" {a}")).unwrap_or_default(),
                r.at.as_deref().unwrap_or("日時不明"),
                outcome.check
            ),
            why_failed: record_reason(r),
        })
        .collect();
    let last = chain.last().map(record_reason).unwrap_or_default();
    let report = StuckReport {
        id: format!("watch/{sid}/{}/{}", outcome.check, since.format("%Y%m%dT%H%M%S")),
        scenario: Some(sid.clone()),
        capability: scenario_line(project, sid).unwrap_or_else(|| sid.clone()),
        trigger,
        attempts,
        diagnosis: diagnosis(outcome.diagnosis.as_deref(), outcome.summary.as_deref().unwrap_or(&last)),
        choices: default_choices(&dependents(project, sid)),
        still_moving: still_moving(project, sid),
        finding: None,
    };
    let mut ledger = Ledger::load_for_root(root);
    Some(stuck::raise(root, report, &FileSink::for_root(root), &mut ledger))
}

/// 修正ループが上限まで試して通らなかったときの知らせ。`None` は設定で切っているとき。
#[allow(clippy::too_many_arguments)]
pub fn raise_for_fix(
    root: &Path,
    project: &Project,
    id: &str,
    scenario: &str,
    attempts: Vec<Attempt>,
    model_diagnosis: Option<&str>,
    last_reason: &str,
    started: DateTime<FixedOffset>,
    now: DateTime<FixedOffset>,
) -> Option<Result<RaiseOutcome, String>> {
    let cfg = NoticeConfig::load_for_root(root);
    let n = attempts.len() as u32;
    let situation = StuckSituation {
        attempts_total: n,
        attempts_failed: n,
        attempts_running: 0,
        since: Some(started),
        resolved: false,
    };
    let trigger = should_notify(&situation, &cfg.stuck, now)?;
    let report = StuckReport {
        id: id.to_string(),
        scenario: Some(scenario.to_string()),
        capability: scenario_line(project, scenario).unwrap_or_else(|| scenario.to_string()),
        trigger,
        attempts,
        diagnosis: diagnosis(model_diagnosis, last_reason),
        choices: default_choices(&dependents(project, scenario)),
        still_moving: still_moving(project, scenario),
        finding: None,
    };
    let mut ledger = Ledger::load_for_root(root);
    Some(stuck::raise(root, report, &FileSink::for_root(root), &mut ledger))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnosis_prefers_the_model() {
        let d = diagnosis(Some("PATH に sample-cli がない"), "exit 1");
        assert_eq!(d.confidence, MODEL_CONFIDENCE);
        assert!(d.cause.contains("sample-cli"));
        let h = diagnosis(None, "終了コード 1");
        assert_eq!(h.confidence, HEURISTIC_CONFIDENCE);
        assert!(h.cause.contains("終了コード 1"));
    }
}
