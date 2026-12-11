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
    failing_chain_full(project, scenario, check).0
}

/// [`failing_chain`] と、並びが残っている記録のいちばん古いところまで落ち続けていたか
/// （`true` なら、記録の上限で切られた前から落ちていたかもしれず、記録だけでは落ち始めが分からない）。
fn failing_chain_full(project: &Project, scenario: &str, check: &str) -> (Vec<Record>, bool) {
    let Some(entry) = project.script.state.scenarios.get(scenario).and_then(|s| s.checks.get(check)) else {
        return (Vec::new(), false);
    };
    let Some(cur) = entry.result.clone().filter(|r| r.state == RecordState::Failed) else {
        return (Vec::new(), false);
    };
    let mut chain = vec![cur.clone()];
    let mut reached_start = true;
    for r in entry.history.iter().rev() {
        if r.state == RecordState::Failed && r.def_hash == cur.def_hash {
            chain.push(r.clone());
        } else {
            reached_start = false;
            break;
        }
    }
    chain.reverse();
    (chain, reached_start)
}

/// 見張りの落ち続けの控え（`.kantoku/watch/stuck-streaks.json`）。落ちた記録の並びは上限
/// （20 件）で古いものから消えるので、落ち始めの日時をここに控えて、同じ落ち続けのあいだは
/// 詰まりの知らせの id（`watch/<scenario>/<落ち始め>`）が動かないようにする。
const STREAKS_FILE: &str = "watch/stuck-streaks.json";

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Streaks {
    /// 鍵は `<scenario>/<check>`。
    #[serde(default)]
    checks: std::collections::BTreeMap<String, Streak>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Streak {
    def_hash: String,
    /// 落ち始め（いちばん古い落ちた記録の日時、RFC 3339）。
    since: String,
    /// 前に見たときのいちばん新しい落ちた記録の日時（RFC 3339）。
    last: String,
}

impl Streaks {
    fn path(root: &Path) -> std::path::PathBuf {
        crate::watch::state_dir_for(root).join(STREAKS_FILE)
    }

    fn load(root: &Path) -> Self {
        std::fs::read_to_string(Self::path(root)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self, root: &Path) {
        let p = Self::path(root);
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    /// 落ち続けの落ち始め。並びが記録の上限で切られていて（`reached_start`）、前に控えた
    /// 落ち続けと同じ定義で記録が重なっている（いまの並びのいちばん古い記録が、前に見た
    /// いちばん新しい記録より前か同じ）なら、同じ落ち続けとして控えた落ち始めを使う。
    /// そうでなければ並びのいちばん古い記録の日時。控えは書き換える。
    fn since(&mut self, key: &str, chain: &[Record], reached_start: bool) -> Option<DateTime<FixedOffset>> {
        let first = chain.first()?;
        let last = chain.last()?;
        let first_at = parse_at(first)?;
        let last_at = last.at.clone().unwrap_or_default();
        let kept = self.checks.get(key).filter(|s| {
            reached_start
                && s.def_hash == first.def_hash
                && DateTime::parse_from_rfc3339(&s.last).is_ok_and(|l| first_at <= l)
                && DateTime::parse_from_rfc3339(&s.since).is_ok_and(|since| since <= first_at)
        });
        let since = match kept.and_then(|s| DateTime::parse_from_rfc3339(&s.since).ok()) {
            Some(s) => s,
            None => first_at,
        };
        self.checks.insert(
            key.to_string(),
            Streak { def_hash: first.def_hash.clone(), since: since.to_rfc3339(), last: last_at },
        );
        Some(since)
    }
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
    // 落ち始めは控え（記録の上限で並びの古いほうが消えても、同じ落ち続けのあいだは動かない）から。
    let mut streaks = Streaks::load(root);
    let before = streaks.checks.clone();
    let mut since_of = |check: &str, chain: &[Record], reached_start: bool| {
        streaks.since(&format!("{scenario}/{check}"), chain, reached_start)
    };
    for o in &failed {
        let (chain, reached_start) = failing_chain_full(project, scenario, &o.check);
        let streak_since = since_of(&o.check, &chain, reached_start);
        let limited = o.repair.as_ref().filter(|r| r.outcome == crate::watch::RepairOutcome::Limited);
        if let Some(r) = limited {
            if !cfg.stuck.enabled || chain.is_empty() {
                continue;
            }
            repeated_repairs = Some(repeated_repairs.unwrap_or(0).max(r.recent_repairs));
            let since = streak_since.unwrap_or(now);
            stuck.push(StuckCheck { outcome: o, chain, since });
            continue;
        }
        // 1 回落ちただけでは「落ち続けている」としない。
        if chain.len() < 2 {
            continue;
        }
        let Some(since) = streak_since else { continue };
        let situation = StuckSituation { since: Some(since), ..Default::default() };
        if should_notify(&situation, &cfg.stuck, now).is_none() {
            continue;
        }
        stuck.push(StuckCheck { outcome: o, chain, since });
    }
    if streaks.checks != before {
        streaks.save(root);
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
    // 仕分けていない見張りの「止まっている」の発見がもうあれば、仕分けるまで足さない
    // （落ちた記録が入れ替わって鍵が変わっても同じ）。
    let pending = pending_watch_stuck(project, &ledger, scenario);
    if !pending.is_empty() {
        return Some(Ok(RaiseOutcome::Held { findings: pending }));
    }
    Some(stuck::raise(root, report, &FileSink::for_root(root), &mut ledger))
}

/// シナリオ `scenario` について、見張りの「落ち続けている」（[`raise_for_watch`]）が置いた
/// 「止まっている」の発見のうち、まだ `triage.md` で仕分けていないものの id（古い順）。
/// 見張りが置いたかどうかは、知らせの記録（鍵 `stuck:watch/<scenario>/<日時>`）で見分ける。
/// 修正ループ・デーモン・書き直しの打ち切りの発見は数えない。
pub fn pending_watch_stuck(project: &Project, ledger: &Ledger, scenario: &str) -> Vec<String> {
    let prefix = format!("stuck:watch/{scenario}/");
    let watch_findings: Vec<&str> = ledger
        .sent
        .iter()
        .filter(|(k, _)| k.strip_prefix(&prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains('/')))
        .filter_map(|(_, e)| e.finding.as_deref())
        .collect();
    let mut found: Vec<(&str, &str)> = daihon_core::untriaged_findings(&project.script)
        .into_iter()
        .filter(|f| {
            f.kind == "stuck"
                && f.from == daihon_core::FindingFrom::Watcher
                && f.scenario.as_deref() == Some(scenario)
                && watch_findings.contains(&f.id.as_str())
        })
        .map(|f| (f.at.as_str(), f.id.as_str()))
        .collect();
    found.sort();
    found.into_iter().map(|(_, id)| id.to_string()).collect()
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
        crate::watch::RewriteReason::AbsPath => "最後に絶対パスが当たった行（伏せ字）",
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

/// 開発役が「台本」と報告して止めたときの選択肢（Sakka の仕分け。最後は見送り）。
fn script_report_choices(project: &Project, scenario: &str, repeat: bool) -> Vec<crate::notice::stuck::Choice> {
    use crate::notice::stuck::{Choice, ChoiceKind};
    let mut choices = vec![
        Choice {
            kind: ChoiceKind::Alternative,
            plan: if repeat {
                format!(
                    "オーナーが台本の側ではないと決めたら、ページの判断のカードの「{}」を選ぶ（修正ループの順番待ちに戻る）。\
                     または Sakka が triage.md に [declined] と理由を書き、kantoku fix --scenario で名指しして回す（順番待ちには戻らない）",
                    super::script_stop::REQUEUE_LABEL
                )
            } else {
                "台本の側ではないなら、Sakka が triage.md に [declined] と理由を書く。修正ループの順番待ちに戻り、開発役が製品を直す".into()
            },
            impact: "台本は変わらない。理由は次のタスクに載る".into(),
        },
        Choice {
            kind: ChoiceKind::Narrow,
            plan: "台本の側なら、Sakka が台本（チェックの定義・手順）を直して triage.md に [applied] と書く。修正ループの順番待ちに戻る".into(),
            impact: "このシナリオのチェックの定義が変わり、再実行用スクリプトは作り直しになる".into(),
        },
    ];
    if let Some(skip) = default_choices(&dependents(project, scenario)).into_iter().find(|c| c.kind == ChoiceKind::Skip) {
        choices.push(skip);
    }
    choices
}

/// 修正ループの開発役が原因を「台本」と報告して止めたときの知らせ。知らせの設定にかかわらず出す。
/// 発見には目印（[`super::script_stop::StopMark`]）を付ける。`checks` は開発役が原因の欄に書いた
/// 食い違うチェック。`followup` は、Sakka が前に台本の側ではないと仕分けた発見のあとの報告のとき、
/// 同じ食い違い（オーナーの判断が要る）か違う食い違い（Sakka が仕分ける）か。
#[allow(clippy::too_many_arguments)]
pub fn raise_for_script_report(
    root: &Path,
    project: &Project,
    id: &str,
    scenario: &str,
    attempts: Vec<Attempt>,
    report: &str,
    checks: &[String],
    attempt: u32,
    max: u32,
    followup: Option<super::script_stop::Followup>,
) -> Result<RaiseOutcome, String> {
    use super::script_stop::{Followup, ReportedCause, StopMark, FINDING_MARK};
    use crate::redact::RedactedWrites;
    let (repeat_of, sakka_reason, different_from, prev_checks) = match &followup {
        Some(Followup::Same { finding, sakka_reason }) => (Some(finding.clone()), Some(sakka_reason.clone()), None, Vec::new()),
        Some(Followup::Different { finding, prev_checks }) => (None, None, Some(finding.clone()), prev_checks.clone()),
        None => (None, None, None, Vec::new()),
    };
    let repeat = repeat_of.is_some();
    let checks_text = |c: &[String]| if c.is_empty() { "書かれていない".to_string() } else { c.join(", ") };
    let mut failing_checks = vec![format!("開発役の報告（原因: 台本。どこがどう食い違うか）: {report}")];
    if !checks.is_empty() {
        failing_checks.push(format!("食い違うチェック（開発役の報告）: {}", checks.join(", ")));
    }
    if let Some(Followup::Same { finding: prev, sakka_reason: reason }) = &followup {
        failing_checks.push(format!("Sakka が前に台本の側ではないと仕分けた発見: {prev}（理由: {reason}）"));
        failing_checks.push("また台本の側と報告されたので、Sakka ではなくオーナーの判断が要る".into());
    }
    if let Some(prev) = &different_from {
        failing_checks.push(format!(
            "前の発見 {prev} とは違う食い違い（食い違うチェックが今回は {}、前は {} で、1 つも重ならない）なので、Sakka が仕分ける",
            checks_text(checks),
            checks_text(&prev_checks)
        ));
    }
    let mut report_v = StuckReport {
        id: id.to_string(),
        scenario: Some(scenario.to_string()),
        check: None,
        capability: scenario_line(project, scenario).unwrap_or_else(|| scenario.to_string()),
        trigger: Trigger::DeveloperReportedScript {
            attempt,
            max,
            repeat_of: repeat_of.clone(),
            sakka_reason: sakka_reason.clone(),
            checks: checks.to_vec(),
            different_from: different_from.clone(),
            prev_checks: prev_checks.clone(),
        },
        attempts,
        failing_checks,
        diagnosis: Diagnosis {
            cause: format!("開発役の報告では台本の側の食い違い: {}", one_line(report, 160)),
            confidence: HEURISTIC_CONFIDENCE,
            basis: Some("開発役の報告（KANTOKU_CAUSE: 台本）。Kantoku は確かめていない".into()),
        },
        choices: script_report_choices(project, scenario, repeat),
        still_moving: still_moving(project, scenario),
        finding: None,
    };
    let mut ledger = Ledger::load_for_root(root);
    if ledger.get(&format!("stuck:{id}")).is_none() {
        // 発見はここで置く（目印を付けるため）。stuck::raise は置いてある発見をそのまま使う。
        let mut project = Project::open(root).map_err(|e| e.to_string())?;
        if project.script.version == daihon_core::Version::V2 {
            let today = chrono::Local::now().format("%Y%m%d").to_string();
            let fid = stuck::next_finding_id(&project, Some(scenario), &today);
            let mut finding = report_v.to_finding(&fid);
            // 続けて止まっても、どちらが新しいかを `at` で見分けられるようにミリ秒まで書く。
            finding.at = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
            let checks_part =
                if checks.is_empty() { String::new() } else { format!("。食い違うチェック: {}", checks.join(", ")) };
            finding.summary = match &followup {
                None => format!(
                    "止まっている: {}（開発役が原因を台本の側と報告した: {}{checks_part}）",
                    one_line(&report_v.capability, 80),
                    one_line(report, 120)
                ),
                Some(Followup::Different { finding: prev, .. }) => format!(
                    "止まっている: {}（開発役が原因を台本の側と報告した: {}{checks_part}。Sakka が仕分けた前の発見 {prev}（食い違うチェック: {}）とは違う食い違いなので、Sakka の仕分け待ち）",
                    one_line(&report_v.capability, 80),
                    one_line(report, 120),
                    checks_text(&prev_checks)
                ),
                Some(Followup::Same { finding: prev, .. }) => format!(
                    "止まっている: {}（Sakka が台本の側ではないと仕分けた {prev} のあと、開発役がまた台本の側と報告した: {}。オーナーの判断が要る）",
                    one_line(&report_v.capability, 80),
                    one_line(report, 120)
                ),
            };
            let mark = StopMark {
                cause: ReportedCause::Script,
                report: report.to_string(),
                repeat_of,
                sakka_reason,
                checks: checks.to_vec(),
                different_from,
            };
            finding.extra.insert(FINDING_MARK.to_string(), mark.to_value());
            if repeat {
                // オーナーの判断待ち: ページの判断のカードに「修正ループの順番待ちに戻す」を並べる
                // （daihon-core の発見の `choices`。daihon-core の `choice::CHOICES_KEY`）。
                finding.extra.insert(super::script_stop::CHOICES_KEY.to_string(), super::script_stop::owner_choices_value());
            }
            project.add_finding_redacted(finding).map_err(|e| format!("発見を置けません: {e}"))?;
            report_v.finding = Some(fid);
        }
    }
    stuck::raise(root, report_v, &FileSink::for_root(root), &mut ledger)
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

    fn rec(at: &str, def: &str) -> Record {
        Record {
            state: RecordState::Failed,
            by: daihon_core::By::Script,
            actor: None,
            at: Some(at.into()),
            def_hash: def.into(),
            evidence: Default::default(),
            extra: Default::default(),
        }
    }

    fn at(min: u32) -> String {
        format!("2026-12-11T10:{min:02}:00+09:00")
    }

    /// 記録の上限で並びの古いほうが消えても、同じ落ち続けのあいだは落ち始めが動かない。
    #[test]
    fn streak_since_survives_history_truncation() {
        let mut s = Streaks::default();
        let first: Vec<Record> = (0..3).map(|m| rec(&at(m), "h")).collect();
        let since = s.since("a/s1-c1", &first, true).unwrap();
        assert_eq!(since.to_rfc3339(), at(0));
        // いちばん古い記録が消えて、並びが 1 分から始まる（上限で切られた）。
        let shifted: Vec<Record> = (1..4).map(|m| rec(&at(m), "h")).collect();
        assert_eq!(s.since("a/s1-c1", &shifted, true).unwrap().to_rfc3339(), at(0));
        let shifted: Vec<Record> = (2..5).map(|m| rec(&at(m), "h")).collect();
        assert_eq!(s.since("a/s1-c1", &shifted, true).unwrap().to_rfc3339(), at(0));
    }

    /// 落ち続けが途切れた（通った記録が前にある・定義が変わった・記録が重ならない）ら、新しい落ち始め。
    #[test]
    fn streak_since_restarts_after_a_break() {
        let mut s = Streaks::default();
        let first: Vec<Record> = (0..3).map(|m| rec(&at(m), "h")).collect();
        s.since("a/s1-c1", &first, true);
        // 通った記録が前にある（並びが記録の始まりまで届いていない）。
        let again: Vec<Record> = (10..12).map(|m| rec(&at(m), "h")).collect();
        assert_eq!(s.since("a/s1-c1", &again, false).unwrap().to_rfc3339(), at(10));
        // 定義が変わった。
        let redefined: Vec<Record> = (11..13).map(|m| rec(&at(m), "h2")).collect();
        assert_eq!(s.since("a/s1-c1", &redefined, true).unwrap().to_rfc3339(), at(11));
        // 前に見た記録と重ならない（見ていないあいだに並びが全部入れ替わった）。
        let gap: Vec<Record> = (30..32).map(|m| rec(&at(m), "h2")).collect();
        assert_eq!(s.since("a/s1-c1", &gap, true).unwrap().to_rfc3339(), at(30));
    }
}
