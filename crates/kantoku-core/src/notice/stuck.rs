//! 詰まりの知らせ（設計メモ 6.2）。
//!
//! 本文の形は固定する（1 画面で判断できるように）:
//!
//! 1. 止まっている「できること」（ユーザーから見える言葉。台本のシナリオの 1 行）
//! 2. 試したことと、だめだった理由（各 1 行）
//! 3. 原因の見立てと、その確からしさ
//! 4. 選択肢（別方式で続行・範囲を縮める・見送り）と、それぞれの影響
//! 5. 止まっている間も進んでいる作業
//!
//! 出す条件（[`should_notify`]）と本文の組み立て（[`StuckReport::render_text`]）は
//! 純粋な関数。出すとき（[`raise`]）は、同じ内容を Sakka への発見
//! （`state/findings/`、`daihon-core` の `add_finding`）にも置き、本文に
//! `sakka consult --finding <id>` の案内を入れる。同じ詰まり（同じ `id`）では
//! 2 回出さない。関係のないパーツは止めない（ここでは何も止めない）。

use std::path::Path;

use chrono::{DateTime, FixedOffset};
use daihon_core::{Dependency, Finding, FindingFrom, Project, Version};

use crate::redact::RedactedWrites;
use serde::{Deserialize, Serialize};

use super::{
    FileSink, Ledger, LedgerEntry, Notice, NoticeConfig, NoticeKind, NoticeResult, NoticeSink,
    Receipt,
};

/// 詰まりの知らせの設定（`.kantoku/notices.json` の `stuck`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StuckConfig {
    /// false なら詰まりの知らせを出さない。
    pub enabled: bool,
    /// 未解決のまま、この分数がたったら知らせる。【仮決め】120 分。
    pub unresolved_minutes: u64,
}

impl Default for StuckConfig {
    fn default() -> Self {
        StuckConfig {
            enabled: true,
            unresolved_minutes: 120,
        }
    }
}

/// 詰まりの今の様子（条件の判定の入力）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StuckSituation {
    /// 並列試行の数（パーツなら試行の回数）。
    pub attempts_total: u32,
    /// そのうち失敗で終わった数。
    pub attempts_failed: u32,
    /// まだ走っている数。
    pub attempts_running: u32,
    /// 詰まりに気づいた日時（未解決の時間を数える起点）。
    pub since: Option<DateTime<FixedOffset>>,
    /// もう解けているか。
    pub resolved: bool,
}

/// 知らせを出すきっかけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    /// 並列試行が全敗した。
    AllAttemptsFailed { attempts: u32 },
    /// 一定時間たっても未解決。
    Unresolved { minutes: u64 },
    /// 同じ定義のまま、再実行用スクリプトの作り直しが続いた（見張り）。
    ScriptRepairRepeated { repairs: u32 },
    /// 強いモデルが書いた再実行用スクリプトが、同じ見張りの中で上限まで
    /// 書き直させても置く前の確かめに通らなかった（見張り）。`failed` は
    /// 通らなかった確かめ（`検査に通らなかった` など）。
    ScriptRewritesExhausted { rewrites: u32, failed: String },
    /// 修正ループの開発役が、原因は台本の側（チェックの定義・再実行用スクリプト・試験台の
    /// 原本と製品の食い違い）と報告したので、残りの試行を回さずに止めた。`repeat_of` は、
    /// Sakka が前に台本の側ではないと仕分けた発見（また「台本」と報告されたとき。オーナーの判断が要る）。
    DeveloperReportedScript {
        attempt: u32,
        max: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_of: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sakka_reason: Option<String>,
        /// 開発役が原因の欄に書いた、食い違うチェックの id。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<String>,
        /// Sakka が前に台本の側ではないと仕分けた発見のうち、食い違うチェックが 1 つも重ならなかったもの
        /// （違う食い違いなので、オーナーではなく Sakka が仕分ける）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        different_from: Option<String>,
        /// `different_from` の発見の食い違うチェック。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prev_checks: Vec<String>,
    },
}

impl Trigger {
    pub fn describe(&self) -> String {
        match self {
            Trigger::AllAttemptsFailed { attempts } => {
                format!("並列試行 {attempts} 件がすべて失敗した")
            }
            Trigger::Unresolved { minutes } => format!("{minutes} 分たっても解けていない"),
            Trigger::ScriptRepairRepeated { repairs } => {
                format!("同じ定義のまま、再実行用スクリプトの作り直しが続いた（最近の作り直し {repairs} 回のあと、また作り直しが要ると診断された）")
            }
            Trigger::ScriptRewritesExhausted { rewrites, failed } => format!(
                "強いモデルが書いた再実行用スクリプトが、同じ見張りの中で {rewrites} 回書き直させても{failed}（スクリプトは置かず、通ったにしていない。書き直しはこの見張りで打ち切った）"
            ),
            Trigger::DeveloperReportedScript { attempt, max, repeat_of: None, checks, different_from: None, .. } => format!(
                "修正ループの開発役が、原因を台本の側（チェックの定義・再実行用スクリプト・試験台の原本と製品の食い違い）と報告したので、\
                 残りの試行を回さずに止めた（試行 {attempt}/{max}。見張り直していない{}）。台本の側かどうかを Sakka が仕分ける",
                checks_note(checks)
            ),
            Trigger::DeveloperReportedScript { attempt, max, repeat_of: None, checks, different_from: Some(prev), prev_checks, .. } => {
                format!(
                    "修正ループの開発役が、原因を台本の側と報告したので、残りの試行を回さずに止めた（試行 {attempt}/{max}。見張り直していない{}）。\
                     Sakka が前に台本の側ではないと仕分けた発見 {prev}（食い違うチェック: {}）とは違う食い違いなので、台本の側かどうかを Sakka が仕分ける",
                    checks_note(checks),
                    if prev_checks.is_empty() { "記録なし".to_string() } else { prev_checks.join(", ") }
                )
            }
            Trigger::DeveloperReportedScript { attempt, max, repeat_of: Some(prev), sakka_reason, checks, .. } => format!(
                "Sakka が前に台本の側ではないと仕分けた（発見 {prev}、理由: {}）のに、修正ループの開発役がまた原因を台本の側と報告したので、\
                 残りの試行を回さずに止めた（試行 {attempt}/{max}。見張り直していない{}）。オーナーの判断が要る",
                sakka_reason.as_deref().filter(|s| !s.is_empty()).unwrap_or("記録なし"),
                checks_note(checks)
            ),
        }
    }
}

/// 食い違うチェックの添え書き（`。食い違うチェック: s2-c1`。書かれていなければ空）。
fn checks_note(checks: &[String]) -> String {
    if checks.is_empty() {
        String::new()
    } else {
        format!("。食い違うチェック: {}", checks.join(", "))
    }
}

/// 知らせを出すか（出すならそのきっかけ）。純粋な関数。
///
/// - 解けている・設定で切っている → 出さない
/// - 試行が 1 件以上あり、全部が失敗で終わり、走っているものがない → 全敗
/// - 気づいてから `unresolved_minutes` 分以上たった → 未解決
pub fn should_notify(
    s: &StuckSituation,
    cfg: &StuckConfig,
    now: DateTime<FixedOffset>,
) -> Option<Trigger> {
    if s.resolved || !cfg.enabled {
        return None;
    }
    if s.attempts_total > 0 && s.attempts_failed >= s.attempts_total && s.attempts_running == 0 {
        return Some(Trigger::AllAttemptsFailed {
            attempts: s.attempts_total,
        });
    }
    let since = s.since?;
    let minutes = (now - since).num_minutes();
    (minutes >= 0 && minutes as u64 >= cfg.unresolved_minutes).then_some(Trigger::Unresolved {
        minutes: minutes as u64,
    })
}

/// 試したこと 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub what: String,
    pub why_failed: String,
}

/// 原因の見立て。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnosis {
    pub cause: String,
    /// 確からしさ（0〜1）。
    pub confidence: f64,
    /// 見立ての出どころ（`heuristic`・`model` など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
}

/// 選択肢の種類（決まった 3 つ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceKind {
    /// 別方式で続行。
    Alternative,
    /// 範囲を縮める。
    Narrow,
    /// 見送り。
    Skip,
}

impl ChoiceKind {
    pub fn label(self) -> &'static str {
        match self {
            ChoiceKind::Alternative => "別方式で続行",
            ChoiceKind::Narrow => "範囲を縮める",
            ChoiceKind::Skip => "見送り",
        }
    }
}

/// 選択肢 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub kind: ChoiceKind,
    pub plan: String,
    pub impact: String,
}

/// 詰まりの知らせの中身（形を固定する）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StuckReport {
    /// 同じ詰まりを見分ける鍵（例: `<plan>/<part>`）。
    pub id: String,
    /// 止まっているシナリオ（台本にあれば）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario: Option<String>,
    /// 止まっているチェック（1 つに決まるとき。発見の `check` になる）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// 止まっている「できること」（シナリオの 1 行）。
    pub capability: String,
    pub trigger: Trigger,
    pub attempts: Vec<Attempt>,
    /// 今落ちているチェック（`<check>: <理由>`）。見張りの知らせはシナリオごとに
    /// 1 件で、落ちているチェックはここに並べる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_checks: Vec<String>,
    pub diagnosis: Diagnosis,
    pub choices: Vec<Choice>,
    /// 止まっている間も進んでいる作業。
    pub still_moving: Vec<String>,
    /// 置いた発見の id（置けたとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
}

/// 確からしさの言葉。
pub fn confidence_label(p: f64) -> &'static str {
    if p >= 0.8 {
        "高い"
    } else if p >= 0.5 {
        "中くらい"
    } else {
        "低い"
    }
}

fn one_line(s: &str) -> String {
    let first = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = first.chars().take(160).collect();
    if first.chars().count() > 160 {
        out.push('…');
    }
    out
}

impl StuckReport {
    /// 題名（1 行）。
    pub fn title(&self) -> String {
        format!("詰まり: {}", one_line(&self.capability))
    }

    /// 人が読む 1 画面のテキスト。並びは固定。
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        let scen = self
            .scenario
            .as_deref()
            .map(|s| format!("（{s}）"))
            .unwrap_or_default();
        o.push_str(&format!(
            "■ 止まっている: {}{scen}\n",
            one_line(&self.capability)
        ));
        o.push_str(&format!("  きっかけ: {}\n", self.trigger.describe()));
        if !self.failing_checks.is_empty() {
            o.push_str("  落ちているチェック:\n");
            for c in &self.failing_checks {
                o.push_str(&format!("    - {}\n", one_line(c)));
            }
        }
        o.push_str("\n■ 試したこと\n");
        if self.attempts.is_empty() {
            o.push_str("  （記録なし）\n");
        }
        for (i, a) in self.attempts.iter().enumerate() {
            o.push_str(&format!(
                "  {}. {} → だめ: {}\n",
                i + 1,
                one_line(&a.what),
                one_line(&a.why_failed)
            ));
        }
        o.push_str("\n■ 原因の見立て\n");
        let basis = self
            .diagnosis
            .basis
            .as_deref()
            .map(|b| format!("、{b}"))
            .unwrap_or_default();
        o.push_str(&format!(
            "  {}（確からしさ: {} {:.0}%{basis}）\n",
            one_line(&self.diagnosis.cause),
            confidence_label(self.diagnosis.confidence),
            self.diagnosis.confidence.clamp(0.0, 1.0) * 100.0
        ));
        o.push_str("\n■ 選択肢\n");
        for (i, c) in self.choices.iter().enumerate() {
            let letter = (b'A' + i as u8) as char;
            o.push_str(&format!(
                "  {letter}. {}: {}\n     影響: {}\n",
                c.kind.label(),
                one_line(&c.plan),
                one_line(&c.impact)
            ));
        }
        o.push_str("\n■ 止まっている間も進んでいる作業\n");
        if self.still_moving.is_empty() {
            o.push_str("  （なし）\n");
        }
        for w in &self.still_moving {
            o.push_str(&format!("  - {}\n", one_line(w)));
        }
        o.push('\n');
        match &self.finding {
            Some(id) => o.push_str(&format!("相談: sakka consult --finding {id}\n")),
            None => o.push_str(
                "相談: 台本（v2）がないので発見は置いていません。sakka write で相談してください\n",
            ),
        }
        o
    }

    /// 発見（`kind: stuck`）の形にする。
    pub fn to_finding(&self, id: &str) -> Finding {
        let suggestion = self
            .choices
            .iter()
            .map(|c| format!("{}: {}（影響: {}）", c.kind.label(), c.plan, c.impact))
            .collect::<Vec<_>>()
            .join(" / ");
        Finding {
            daihon: 2,
            id: id.to_string(),
            at: String::new(),
            from: FindingFrom::Watcher,
            kind: "stuck".into(),
            summary: format!("止まっている: {}", one_line(&self.capability)),
            detail: Some(
                StuckReport {
                    finding: Some(id.to_string()),
                    ..self.clone()
                }
                .render_text(),
            ),
            suggestion: (!suggestion.is_empty()).then_some(suggestion),
            scenario: self.scenario.clone(),
            check: self.check.clone(),
            spike: None,
            persona: None,
            rehearsal: None,
            extra: Default::default(),
        }
    }

    /// 知らせ 1 件にする。指紋は `id` から作る（同じ詰まりは中身が少し変わっても 1 回）。
    pub fn to_notice(&self) -> Notice {
        Notice::new(
            NoticeKind::Stuck,
            format!("stuck:{}", self.id),
            self.title(),
            self.render_text(),
        )
        .with_fingerprint(super::fingerprint(&["stuck", &self.id]))
        .with_data(serde_json::to_value(self).unwrap_or_default())
    }
}

/// 決まった 3 つの選択肢（別方式・縮める・見送り）。`dependents` は、
/// このシナリオを待っている稼働中のシナリオ。
pub fn default_choices(dependents: &[String]) -> Vec<Choice> {
    let skip_impact = if dependents.is_empty() {
        "このできることは今回は入らない。待っているシナリオはない".to_string()
    } else {
        format!(
            "このできることは今回は入らない。待っているシナリオ（{}）も止まる",
            dependents.join("、")
        )
    };
    vec![
        Choice {
            kind: ChoiceKind::Alternative,
            plan: "別のやり方（別のエージェント・別の作り）で、もう一巡試す".into(),
            impact: "時間と使用量がもう一巡ぶんかかる。ほかのパーツはそのまま進む".into(),
        },
        Choice {
            kind: ChoiceKind::Narrow,
            plan: "通らない部分を後回しにして、残りを先に通す（台本の変更は Sakka と決める）"
                .into(),
            impact: "このシナリオの一部のチェックが後回しになる".into(),
        },
        Choice {
            kind: ChoiceKind::Skip,
            plan: "このシナリオを見送りにする（Sakka と決めて台本に残す）".into(),
            impact: skip_impact,
        },
    ]
}

/// `scenario` を `after:` に持つ稼働中のシナリオ。
pub fn dependents(project: &Project, scenario: &str) -> Vec<String> {
    let dep = Dependency::Scenario(scenario.to_string());
    project
        .script
        .active_scenarios()
        .filter(|e| e.after.contains(&dep))
        .map(|e| e.id.clone())
        .collect()
}

/// 台本の 1 行（シナリオの説明）。
pub fn scenario_line(project: &Project, scenario: &str) -> Option<String> {
    project.script.scenario(scenario).map(|e| e.summary.clone())
}

/// 次の発見の id（`f-<YYYYMMDD>-<シナリオ>-stuck-<n>`）。
pub fn next_finding_id(project: &Project, scenario: Option<&str>, today: &str) -> String {
    let base = format!("f-{today}-{}-stuck", scenario.unwrap_or("kantoku"));
    (1..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| {
            !project.script.state.findings.iter().any(|f| &f.id == id)
                && !project
                    .abs(&format!(
                        "{}/findings/{id}.json",
                        project.script.state_dir()
                    ))
                    .exists()
        })
        .unwrap_or(base)
}

/// [`raise`] の結果。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RaiseOutcome {
    Sent {
        receipt: Receipt,
        finding: Option<String>,
    },
    /// 同じ詰まりはもう知らせた。
    AlreadySent { at: String },
    /// 同じシナリオに仕分けていない見張りの「止まっている」の発見があるので、
    /// 発見も知らせも足さなかった（`findings` は仕分け待ちの発見の id）。
    Held { findings: Vec<String> },
}

/// 詰まりを知らせる。同じ `id` をもう知らせていれば何もしない。v2 の台本があれば
/// 発見を置いてから、案内つきの本文を出力先に送る。
pub fn raise(
    root: &Path,
    mut report: StuckReport,
    sink: &dyn NoticeSink,
    ledger: &mut Ledger,
) -> NoticeResult<RaiseOutcome> {
    let key = format!("stuck:{}", report.id);
    if let Some(e) = ledger.get(&key) {
        return Ok(RaiseOutcome::AlreadySent { at: e.at.clone() });
    }
    if report.finding.is_none() {
        if let Ok(mut project) = Project::open(root) {
            if project.script.version == Version::V2 {
                let today = chrono::Local::now().format("%Y%m%d").to_string();
                if report
                    .scenario
                    .as_deref()
                    .is_some_and(|s| project.script.scenario(s).is_none())
                {
                    report.scenario = None;
                }
                let id = next_finding_id(&project, report.scenario.as_deref(), &today);
                project
                    .add_finding_redacted(report.to_finding(&id))
                    .map_err(|e| format!("発見を置けません: {e}"))?;
                report.finding = Some(id);
            }
        }
    }
    let notice = report.to_notice();
    let receipt = sink.send(&notice)?;
    ledger.record(
        &key,
        LedgerEntry {
            fingerprint: notice.fingerprint.clone(),
            at: notice.at.clone(),
            finding: report.finding.clone(),
        },
    );
    ledger.save()?;
    Ok(RaiseOutcome::Sent {
        receipt,
        finding: report.finding,
    })
}

/// `kantoku notify --test` の見本（決まった内容）。
pub fn sample_report() -> StuckReport {
    StuckReport {
        id: "sample".into(),
        scenario: Some("hotkey-resume".into()),
        check: None,
        capability: "キーボードショートカット 1 つで、直前のセッションの状態を呼び出す".into(),
        trigger: Trigger::AllAttemptsFailed { attempts: 3 },
        attempts: vec![
            Attempt {
                what: "OS のグローバルショートカットの口で登録する".into(),
                why_failed: "入力監視の許可がないと登録が黙って無視される".into(),
            },
            Attempt {
                what: "常駐プロセスでキー入力を直接読む".into(),
                why_failed: "前に出ているアプリが入力を先に取り、届かない".into(),
            },
            Attempt {
                what: "仮想キーボードから送って確かめる".into(),
                why_failed: "仮想では届くが、実キーボードでは届かない".into(),
            },
        ],
        failing_checks: Vec::new(),
        diagnosis: Diagnosis {
            cause: "OS の入力監視の許可が、常駐プロセスに付いていない".into(),
            confidence: 0.6,
            basis: Some("見本".into()),
        },
        choices: default_choices(&[]),
        still_moving: vec![
            "session-start（作業セッションを作り、一覧で確かめる）の見張り".into(),
            "done-notify のパーツ「通知の文面」".into(),
        ],
        finding: Some("f-YYYYMMDD-hotkey-resume-stuck-1（見本。実際には置いていません）".into()),
    }
}

/// `kantoku notify --test`: 見本の知らせを試験用の出力先に 1 件出す（重複の判定はしない。
/// 発見も置かない）。
pub fn send_test(root: &Path) -> NoticeResult<(Notice, Receipt)> {
    let mut notice = sample_report().to_notice();
    notice.test = true;
    notice.key = "test:stuck".into();
    let receipt = FileSink::for_root(root).send(&notice)?;
    Ok((notice, receipt))
}

// ---------------------------------------------------------------------------
// オーケストレータの「パーツが試行を使い切って失敗した」経路からのつなぎ
// ---------------------------------------------------------------------------

/// 失敗したパーツから知らせを組み立てて出す（`orchestrator/parallel.rs` から呼ぶ）。
/// エラーは呼び出し側でログに残すだけにする（本筋は止めない）。
pub fn notify_failed_part(
    root: &Path,
    plan_id: &str,
    details: &crate::orchestrator::PlanDetails,
    part: &crate::orchestrator::parts::PartState,
) -> NoticeResult<Option<RaiseOutcome>> {
    use crate::orchestrator::parts::PartStatus;
    let cfg = NoticeConfig::load_for_root(root).stuck;
    let situation = StuckSituation {
        attempts_total: part.attempts.max(1),
        attempts_failed: part.attempts.max(1),
        attempts_running: 0,
        since: None,
        resolved: false,
    };
    let Some(trigger) = should_notify(&situation, &cfg, chrono::Local::now().fixed_offset()) else {
        return Ok(None);
    };
    let project = Project::open(root).ok();
    let scenario = details
        .daihon_scenario_id
        .clone()
        .or_else(|| details.target_scenario_id.clone());
    let line = project
        .as_ref()
        .zip(scenario.as_deref())
        .and_then(|(p, s)| scenario_line(p, s));
    let mut attempts: Vec<Attempt> = part
        .verification_results
        .iter()
        .filter(|v| !v.success)
        .map(|v| Attempt {
            what: format!("`{}` を実行", v.command),
            why_failed: {
                let tail = if v.stderr_tail.trim().is_empty() {
                    &v.stdout_tail
                } else {
                    &v.stderr_tail
                };
                let last = tail
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("");
                format!(
                    "終了コード {}{}",
                    v.exit_code.map_or("なし".into(), |c| c.to_string()),
                    if last.is_empty() {
                        String::new()
                    } else {
                        format!("。{last}")
                    }
                )
            },
        })
        .collect();
    let error = part.error.clone().unwrap_or_else(|| "失敗".into());
    attempts.insert(
        0,
        Attempt {
            what: format!("パーツ「{}」を {} 回試行", part.title, part.attempts),
            why_failed: error.clone(),
        },
    );
    let still_moving = details
        .parts
        .iter()
        .filter(|p| p.part_key != part.part_key)
        .filter(|p| {
            matches!(
                p.status,
                PartStatus::Running
                    | PartStatus::Verifying
                    | PartStatus::ReviewPending
                    | PartStatus::Approved
                    | PartStatus::Revising
                    | PartStatus::Merging
                    | PartStatus::Pending
            )
        })
        .map(|p| format!("パーツ「{}」（{}）", p.title, p.part_key))
        .collect();
    let deps = project
        .as_ref()
        .zip(scenario.as_deref())
        .map(|(p, s)| dependents(p, s))
        .unwrap_or_default();
    let report = StuckReport {
        id: format!("{plan_id}/{}", part.part_key),
        scenario: scenario.clone(),
        check: None,
        capability: line.unwrap_or_else(|| part.title.clone()),
        trigger,
        attempts,
        failing_checks: Vec::new(),
        diagnosis: Diagnosis {
            cause: one_line(&error),
            confidence: 0.3,
            basis: Some("最後の失敗からの推定。モデルは使っていない".into()),
        },
        choices: default_choices(&deps),
        still_moving,
        finding: None,
    };
    let mut ledger = Ledger::load_for_root(root);
    raise(root, report, &FileSink::for_root(root), &mut ledger).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn all_attempts_failed_triggers() {
        let s = StuckSituation {
            attempts_total: 3,
            attempts_failed: 3,
            ..Default::default()
        };
        assert_eq!(
            should_notify(&s, &StuckConfig::default(), t("2026-12-02T03:00:00+09:00")),
            Some(Trigger::AllAttemptsFailed { attempts: 3 })
        );
    }

    #[test]
    fn running_or_partial_failure_does_not_trigger() {
        let cfg = StuckConfig::default();
        let now = t("2026-12-02T03:00:00+09:00");
        let running = StuckSituation {
            attempts_total: 3,
            attempts_failed: 2,
            attempts_running: 1,
            ..Default::default()
        };
        assert_eq!(should_notify(&running, &cfg, now), None);
        let none = StuckSituation::default();
        assert_eq!(should_notify(&none, &cfg, now), None);
    }

    #[test]
    fn unresolved_after_threshold_triggers_and_threshold_is_configurable() {
        let since = t("2026-12-02T01:00:00+09:00");
        let s = StuckSituation {
            attempts_total: 2,
            attempts_failed: 1,
            attempts_running: 1,
            since: Some(since),
            resolved: false,
        };
        let cfg = StuckConfig::default();
        assert_eq!(
            should_notify(&s, &cfg, t("2026-12-02T02:59:00+09:00")),
            None
        );
        assert_eq!(
            should_notify(&s, &cfg, t("2026-12-02T03:00:00+09:00")),
            Some(Trigger::Unresolved { minutes: 120 })
        );
        let short = StuckConfig {
            unresolved_minutes: 30,
            ..cfg.clone()
        };
        assert_eq!(
            should_notify(&s, &short, t("2026-12-02T01:30:00+09:00")),
            Some(Trigger::Unresolved { minutes: 30 })
        );
    }

    #[test]
    fn resolved_or_disabled_never_triggers() {
        let now = t("2026-12-02T03:00:00+09:00");
        let s = StuckSituation {
            attempts_total: 1,
            attempts_failed: 1,
            resolved: true,
            ..Default::default()
        };
        assert_eq!(should_notify(&s, &StuckConfig::default(), now), None);
        let s = StuckSituation {
            attempts_total: 1,
            attempts_failed: 1,
            ..Default::default()
        };
        assert_eq!(
            should_notify(
                &s,
                &StuckConfig {
                    enabled: false,
                    ..Default::default()
                },
                now
            ),
            None
        );
    }

    #[test]
    fn render_has_fixed_sections_in_order() {
        let text = sample_report().render_text();
        let order = [
            "■ 止まっている:",
            "きっかけ:",
            "■ 試したこと",
            "■ 原因の見立て",
            "確からしさ: 中くらい 60%",
            "■ 選択肢",
            "別方式で続行",
            "範囲を縮める",
            "見送り",
            "■ 止まっている間も進んでいる作業",
            "相談: sakka consult --finding",
        ];
        let mut pos = 0;
        for want in order {
            let at = text[pos..]
                .find(want)
                .unwrap_or_else(|| panic!("`{want}` missing or out of order in:\n{text}"));
            pos += at + want.len();
        }
        assert!(
            text.contains("  1. OS のグローバルショートカット"),
            "{text}"
        );
        assert!(
            text.lines().count() <= 30,
            "1 画面に収める: {} 行",
            text.lines().count()
        );
    }

    #[test]
    fn render_keeps_each_attempt_on_one_line() {
        let mut r = sample_report();
        r.attempts = vec![Attempt {
            what: "a\nb".into(),
            why_failed: "\n  x\ny".into(),
        }];
        r.finding = None;
        let text = r.render_text();
        assert!(text.contains("  1. a → だめ: x\n"), "{text}");
        assert!(text.contains("発見は置いていません"), "{text}");
    }

    #[test]
    fn skip_choice_names_waiting_scenarios() {
        let c = default_choices(&["a".into(), "b".into()]);
        assert_eq!(
            c.iter().map(|c| c.kind).collect::<Vec<_>>(),
            [
                ChoiceKind::Alternative,
                ChoiceKind::Narrow,
                ChoiceKind::Skip
            ]
        );
        assert!(c[2].impact.contains("a、b"));
    }

    #[test]
    fn confidence_labels() {
        assert_eq!(confidence_label(0.9), "高い");
        assert_eq!(confidence_label(0.5), "中くらい");
        assert_eq!(confidence_label(0.2), "低い");
    }

    #[test]
    fn failed_part_builds_notice_and_keeps_other_parts_listed() {
        use crate::orchestrator::{PartState, PlanDetails};
        let dir = tempfile::tempdir().unwrap();
        let failed: PartState = serde_json::from_value(serde_json::json!({
            "part_key": "p-a", "title": "通知の送信", "status": "failed", "attempts": 3,
            "error": "パーツの最大試行回数に達しました",
            "verification_results": [{"command": "cargo test", "purpose": "", "exit_code": 101,
                "success": false, "stdout_tail": "", "stderr_tail": "test notify ... FAILED\n", "duration_ms": 5}]
        }))
        .unwrap();
        let running: PartState = serde_json::from_value(
            serde_json::json!({"part_key": "p-b", "title": "一覧の表示", "status": "running"}),
        )
        .unwrap();
        let details = PlanDetails {
            parts: vec![failed.clone(), running],
            ..Default::default()
        };
        let out = notify_failed_part(dir.path(), "plan-1", &details, &failed).unwrap();
        assert!(
            matches!(out, Some(RaiseOutcome::Sent { finding: None, .. })),
            "{out:?}"
        );
        let n = FileSink::for_root(dir.path()).read_all();
        assert_eq!(n.len(), 1);
        assert!(
            n[0].body.contains("並列試行 3 件がすべて失敗した"),
            "{}",
            n[0].body
        );
        assert!(
            n[0].body
                .contains("`cargo test` を実行 → だめ: 終了コード 101。test notify ... FAILED"),
            "{}",
            n[0].body
        );
        assert!(
            n[0].body.contains("パーツ「一覧の表示」（p-b）"),
            "{}",
            n[0].body
        );
        // the same part failing again does not notify twice
        let again = notify_failed_part(dir.path(), "plan-1", &details, &failed).unwrap();
        assert!(matches!(again, Some(RaiseOutcome::AlreadySent { .. })));
        // disabled by config
        std::fs::write(
            dir.path().join(".kantoku/notices.json"),
            r#"{"stuck":{"enabled":false}}"#,
        )
        .unwrap();
        let other = PartState {
            part_key: "p-c".into(),
            ..failed
        };
        assert_eq!(
            notify_failed_part(dir.path(), "plan-1", &details, &other).unwrap(),
            None
        );
    }

    #[test]
    fn raise_without_script_sends_once() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::for_root(dir.path());
        let mut ledger = Ledger::load_for_root(dir.path());
        let mut r = sample_report();
        r.finding = None;
        r.id = "p/x".into();
        let first = raise(dir.path(), r.clone(), &sink, &mut ledger).unwrap();
        assert!(matches!(first, RaiseOutcome::Sent { finding: None, .. }));
        let mut ledger = Ledger::load_for_root(dir.path());
        assert!(matches!(
            raise(dir.path(), r, &sink, &mut ledger).unwrap(),
            RaiseOutcome::AlreadySent { .. }
        ));
        assert_eq!(sink.read_all().len(), 1);
    }
}
