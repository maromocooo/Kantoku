//! 見張り・修正ループから詰まりの知らせ（`notice::stuck`、設計メモ 6.2）へのつなぎ。
//!
//! * 見張り: 同じチェック（同じ定義）が見張りのたびに落ち続け、最初に落ちてから
//!   `unresolved_minutes` 分たった → 「未解決のまま一定時間」。知らせは止まっている
//!   シナリオごとに 1 件で、落ちているチェックは本文に並べる。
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
    StuckSituation, Trigger,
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

/// 落ち続けているチェック 1 つ（見張りの知らせの材料）。
struct StuckCheck<'a> {
    outcome: &'a CheckOutcome,
    chain: Vec<Record>,
    since: DateTime<FixedOffset>,
}

/// 見張りで落ちたチェックのうち、シナリオ `scenario` のものについて、落ち続けていて
/// 一定時間たったものがあれば、そのシナリオ（止まっている「できること」）ごとに
/// 詰まりの知らせを 1 件出す。落ちているチェックは本文の中に並べる。
/// 同じ詰まりを見分ける鍵もシナリオ単位（`watch/<scenario>/<いちばん古い落ち始め>`）。
/// 出さなければ `None`。
pub fn raise_for_watch(
    root: &Path,
    project: &Project,
    scenario: &str,
    outcomes: &[CheckOutcome],
    cfg: &NoticeConfig,
    now: DateTime<FixedOffset>,
) -> Option<Result<RaiseOutcome, String>> {
    let failed: Vec<&CheckOutcome> = outcomes
        .iter()
        .filter(|o| o.scenario == scenario && o.result == crate::watch::CheckResult::Failed)
        .collect();
    let mut stuck: Vec<StuckCheck> = Vec::new();
    // スクリプトの作り直しが続いて作り直さなかったチェックは、落ちた回数や時間を待たずに知らせる。
    let mut repeated_repairs: Option<u32> = None;
    for o in &failed {
        let chain = failing_chain(project, scenario, &o.check);
        let limited = o.repair.as_ref().filter(|r| r.outcome == crate::watch::RepairOutcome::Limited);
        if let Some(r) = limited {
            if !cfg.stuck.enabled || chain.is_empty() {
                continue;
            }
            repeated_repairs = Some(repeated_repairs.unwrap_or(0).max(r.recent_repairs));
            let since = parse_at(&chain[0]).unwrap_or(now);
            stuck.push(StuckCheck { outcome: o, chain, since });
            continue;
        }
        // 1 回落ちただけでは「落ち続けている」としない。
        if chain.len() < 2 {
            continue;
        }
        let Some(since) = parse_at(&chain[0]) else { continue };
        let situation = StuckSituation { since: Some(since), ..Default::default() };
        if should_notify(&situation, &cfg.stuck, now).is_none() {
            continue;
        }
        stuck.push(StuckCheck { outcome: o, chain, since });
    }
    let since = stuck.iter().map(|s| s.since).min()?;
    let trigger = match repeated_repairs {
        Some(repairs) => Trigger::ScriptRepairRepeated { repairs },
        None => should_notify(&StuckSituation { since: Some(since), ..Default::default() }, &cfg.stuck, now)?,
    };

    // 試したこと: 見張り 1 回を 1 行に（新しい記録どうしを揃えて、古い順に最大 5 回）。
    let rounds = stuck.iter().map(|s| s.chain.len()).max().unwrap_or(0).min(5);
    let attempts: Vec<Attempt> = (0..rounds)
        .rev()
        .filter_map(|back| {
            let rows: Vec<(&str, &Record)> = stuck
                .iter()
                .filter(|s| s.chain.len() > back)
                .map(|s| (s.outcome.check.as_str(), &s.chain[s.chain.len() - 1 - back]))
                .collect();
            let (_, first) = rows.first()?;
            let checks: Vec<&str> = rows.iter().map(|(c, _)| *c).collect();
            Some(Attempt {
                what: format!(
                    "見張り（{}{}、{}）で {} を確かめた",
                    first.by,
                    first.actor.as_deref().map(|a| format!(" {a}")).unwrap_or_default(),
                    first.at.as_deref().unwrap_or("日時不明"),
                    checks.join("・")
                ),
                why_failed: if rows.len() == 1 {
                    record_reason(first)
                } else {
                    rows.iter().map(|(c, r)| format!("{c}: {}", record_reason(r))).collect::<Vec<_>>().join(" / ")
                },
            })
        })
        .collect();
    let failing_checks: Vec<String> = failed
        .iter()
        .map(|o| {
            let reason = o
                .summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| one_line(s, 160))
                .or_else(|| project.script.state.scenarios.get(scenario).and_then(|st| st.checks.get(&o.check)).and_then(|e| e.result.as_ref()).map(record_reason))
                .unwrap_or_else(|| "理由の記録なし".into());
            let note = if stuck.iter().any(|s| s.outcome.check == o.check) { "" } else { "（落ちたのは今回が初めて）" };
            format!("{}: {reason}{note}", o.check)
        })
        .collect();
    let first = &stuck[0];
    let last = first.chain.last().map(record_reason).unwrap_or_default();
    let model = stuck.iter().find_map(|s| s.outcome.diagnosis.as_deref());
    let report = StuckReport {
        id: format!("watch/{scenario}/{}", since.format("%Y%m%dT%H%M%S")),
        scenario: Some(scenario.to_string()),
        check: None,
        capability: scenario_line(project, scenario).unwrap_or_else(|| scenario.to_string()),
        trigger,
        attempts,
        failing_checks,
        diagnosis: diagnosis(model, first.outcome.summary.as_deref().unwrap_or(&last)),
        choices: default_choices(&dependents(project, scenario)),
        still_moving: still_moving(project, scenario),
        finding: None,
    };
    let mut ledger = Ledger::load_for_root(root);
    Some(stuck::raise(root, report, &FileSink::for_root(root), &mut ledger))
}

/// 強いモデルに書き直させるのを同じ見張りの中で打ち切ったチェック（`outcome` の
/// `rewrites_exhausted`）を、落ちた回数や時間を待たずに詰まりとして知らせる。
/// チェックごとに 1 件で、同じチェックは 1 日に 1 回まで（同じ詰まりを見分ける鍵は
/// `watch/<scenario>/<check>/rewrites-exhausted/<日付>`）。出さなければ `None`。
pub fn raise_for_rewrites(
    root: &Path,
    project: &Project,
    outcome: &CheckOutcome,
    cfg: &NoticeConfig,
    now: DateTime<FixedOffset>,
) -> Option<Result<RaiseOutcome, String>> {
    let ex = outcome.rewrites_exhausted.as_ref()?;
    if !cfg.stuck.enabled {
        return None;
    }
    let scenario = outcome.scenario.as_str();
    let failed = ex.reason.failed_ja();
    let attempts: Vec<Attempt> = ex
        .drafts
        .iter()
        .enumerate()
        .map(|(i, d)| Attempt {
            what: if i == 0 {
                format!("強いモデルに {} の再実行用スクリプトを書かせた", outcome.check)
            } else {
                format!("強いモデルに {} の再実行用スクリプトを書き直させた（{i} 回目）", outcome.check)
            },
            why_failed: one_line(d, 200),
        })
        .collect();
    let label = match ex.reason {
        crate::watch::RewriteReason::Lint => "最後に引っかかった行",
        crate::watch::RewriteReason::Rerun => "最後の 2 回の結果",
        crate::watch::RewriteReason::Slow => "最後にかかった時間",
        crate::watch::RewriteReason::Leftover => "最後に裏に残ったプロセス",
    };
    let report = StuckReport {
        id: format!("watch/{scenario}/{}/rewrites-exhausted/{}", outcome.check, now.format("%Y%m%d")),
        scenario: Some(scenario.to_string()),
        check: Some(outcome.check.clone()),
        capability: scenario_line(project, scenario).unwrap_or_else(|| scenario.to_string()),
        trigger: Trigger::ScriptRewritesExhausted { rewrites: ex.rewrites, failed: failed.to_string() },
        attempts,
        failing_checks: vec![format!("{}: {} 回書き直しても{}。{label}: {}", outcome.check, ex.rewrites, failed, ex.last)],
        diagnosis: diagnosis(outcome.diagnosis.as_deref(), &format!("{failed}: {}", ex.last)),
        choices: default_choices(&dependents(project, scenario)),
        still_moving: still_moving(project, scenario),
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
        check: None,
        capability: scenario_line(project, scenario).unwrap_or_else(|| scenario.to_string()),
        trigger,
        attempts,
        failing_checks: Vec::new(),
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
