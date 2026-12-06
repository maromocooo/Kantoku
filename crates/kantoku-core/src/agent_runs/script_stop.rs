//! 開発役が「原因は台本の側」と報告したときに修正ループを止める仕組み（Gekidan の
//! `fix-stop-on-script`）。
//!
//! 1. 開発役は報告に原因の欄 `KANTOKU_CAUSE: <製品|台本|分からない>` を必ず書く
//!    （[`CAUSE_MARKER`]。英語の `product`・`script`・`unknown` も読む）。欄が無ければ「分からない」と同じ。
//! 2. 原因が「台本」なら、修正ループはその試行のあとの見張り直しも残りの試行も回さずに止まり、
//!    詰まりの知らせと Sakka への発見（`kind: stuck`）を置く。発見には目印
//!    [`FINDING_MARK`]（[`StopMark`]）を付け、あとでこの仕組みが読み返す。
//! 3. Sakka が `triage.md` でその発見を仕分けるまでは、`--scenario` を付けない修正ループに
//!    選ばれない（[`Hold::AwaitingSakka`]）。`[declined]`（台本の側ではない）でも `[applied]`
//!    （台本を直した）でも、修正ループの順番待ちに戻る（[`returned`]）。
//! 4. `[declined]` で戻ったあと、そのシナリオが通る前にまた「台本」と報告されたら、止めたうえで
//!    オーナーの判断待ちにする（[`Hold::AwaitingOwner`]。目印の `repeat_of` に前の発見）。
//!    この発見は `[declined]` と仕分けても順番待ちに戻らない（`[applied]` なら戻る）。
//!    ただし、原因の欄に書かれた食い違うチェック（[`parse_cause_checks`]）が前の発見のものと
//!    1 つも重ならなければ、違う食い違いとして Sakka の仕分け待ちにする（目印の `different_from` に
//!    前の発見。[`classify_followup`]）。どちらかに食い違うチェックが書かれていなければ、同じ食い違いとして扱う。
//! 5. どの「待ち」も、`--scenario` で名指しすれば止めずに回す。
//! 6. オーナーの判断待ちの発見には、ページ（`daihon view --serve`）の判断のカードの選択肢
//!    「修正ループの順番待ちに戻す」（[`REQUEUE_LABEL`]）を持たせる（発見の `choices`）。オーナーがそれを選ぶと、
//!    選んだことを表す発見（`from: human`、`choice` がその文、`answers` が元の発見）が置かれ、
//!    そのシナリオは修正ループの順番待ちに戻る（[`returned`] の `requeued_by_owner`）。
//!
//! シナリオが一度通ったら（自動のチェックがどれも、止めた日時より後に「通った」と記録されたら）、
//! それより前に止めた記録は数えない。

use chrono::{DateTime, FixedOffset};
use daihon_core::script::Disposition;
use daihon_core::{Finding, Project, RecordState};
use serde::{Deserialize, Serialize};

/// 開発役の報告の原因の欄の印。
pub const CAUSE_MARKER: &str = "KANTOKU_CAUSE:";
/// 発見に付ける目印のキー（発見の JSON の独自のキー）。
pub const FINDING_MARK: &str = "kantoku_fix_stop";
/// オーナーの判断待ちの発見の、ページの判断のカードの選択肢の文。
pub const REQUEUE_LABEL: &str = "修正ループの順番待ちに戻す";
/// [`REQUEUE_LABEL`] の、選ぶとどうなるかの 1 行。
pub const REQUEUE_HINT: &str =
    "台本の側ではないと決めて、このシナリオを修正ループの順番待ちに戻す（台本は変わらない。次の kantoku fix が開発役に製品を直させる）";
/// [`REQUEUE_LABEL`] を選んだことを表す発見の `suggestion`。
const REQUEUE_SUGGESTION: &str =
    "Kantoku が修正ループの順番待ちに戻す（台本は書き換えない。Sakka が台本に書くことは無い）";

/// 発見が持つ、ページの判断のカードに足す選択肢のキー（daihon-core の `choice::CHOICES_KEY` と同じ）。
pub const CHOICES_KEY: &str = "choices";

/// オーナーの判断待ちの発見に持たせる、判断のカードの選択肢（daihon-core の発見の `choices`）。
pub fn owner_choices_value() -> serde_json::Value {
    serde_json::json!([{ "label": REQUEUE_LABEL, "hint": REQUEUE_HINT, "suggestion": REQUEUE_SUGGESTION }])
}

/// 開発役が報告した原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedCause {
    /// 製品を直せば通る。
    Product,
    /// チェックの定義・再実行用スクリプト・試験台の原本と製品が食い違っていて、製品を直しても通らない。
    Script,
    /// 分からない（欄が無いときも同じ）。
    Unknown,
}

impl ReportedCause {
    pub fn label_ja(self) -> &'static str {
        match self {
            ReportedCause::Product => "製品",
            ReportedCause::Script => "台本",
            ReportedCause::Unknown => "分からない",
        }
    }

    fn parse(v: &str) -> Option<Self> {
        let v = v.trim().trim_matches(['`', '「', '」', '"', '\'', '。', '.']).trim();
        // 「台本（理由…）」のように後ろに書き足しても読む。
        let head: String = v.chars().take_while(|c| !matches!(c, ' ' | '（' | '(' | ':' | '：' | '、' | ',')).collect();
        match head.to_lowercase().as_str() {
            "製品" | "product" => Some(ReportedCause::Product),
            "台本" | "script" => Some(ReportedCause::Script),
            "分からない" | "わからない" | "不明" | "unknown" => Some(ReportedCause::Unknown),
            _ => None,
        }
    }
}

/// 開発役の答えから原因の欄を読む（最後の行。読めない値は「分からない」）。欄が無ければ `None`。
pub fn parse_cause(stdout: &str) -> Option<ReportedCause> {
    super::marker_value(stdout, CAUSE_MARKER).map(|v| ReportedCause::parse(&v).unwrap_or(ReportedCause::Unknown))
}

/// 原因の欄に書く、食い違うチェックの目印（`KANTOKU_CAUSE: 台本（食い違うチェック: s2-c1, s2-c2）`）。
pub const CHECKS_LABEL: &str = "食い違うチェック";
/// 英語の目印（`KANTOKU_CAUSE: script (checks: s2-c1)`）。
const CHECKS_LABEL_EN: &str = "checks";

/// 原因の欄（最後の行）に書かれた、食い違うチェックの id（書かれた順、重なりなし）。
/// 書き方は `KANTOKU_CAUSE: 台本（食い違うチェック: s2-c1, s2-c2）`。書かれていなければ空。
pub fn parse_cause_checks(stdout: &str) -> Vec<String> {
    let Some(v) = super::marker_value(stdout, CAUSE_MARKER) else { return Vec::new() };
    let rest = match (v.find(CHECKS_LABEL), v.to_ascii_lowercase().find(CHECKS_LABEL_EN)) {
        (Some(i), _) => &v[i + CHECKS_LABEL.len()..],
        // ASCII だけを小文字にするので、位置は変わらない。
        (None, Some(i)) => &v[i + CHECKS_LABEL_EN.len()..],
        _ => return Vec::new(),
    };
    let rest = rest.trim_start_matches([' ', ':', '：', '　']);
    let body: String = rest.chars().take_while(|c| !matches!(c, '）' | ')' | '。' | ';' | '；')).collect();
    let mut out: Vec<String> = Vec::new();
    for t in body.split([',', '、', ' ', '　', '/', '・', '`']) {
        let t = t.trim();
        if t.is_empty() || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')) {
            continue;
        }
        if !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// 「台本」の報告が、前の止まりのあとでどう扱われるか（[`classify_followup`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Followup {
    /// 同じ食い違いの繰り返し（食い違うチェックが重なる、またはどちらかに書かれていない）。オーナーの判断待ち。
    Same { finding: String, sakka_reason: String },
    /// 前の発見とは食い違うチェックが 1 つも重ならない、違う食い違い。Sakka の仕分け待ち。
    Different { finding: String, prev_checks: Vec<String> },
}

/// `[declined]` で戻ったあと（またはオーナーの判断待ちのあと）にまた「台本」と報告されたときの扱い。
/// 前の止まりがそれにあたらなければ `None`（ふつうの「台本」の報告として Sakka に渡す）。
pub fn classify_followup(project: &Project, scenario: &str, checks: &[String]) -> Option<Followup> {
    let (finding, sakka_reason) = escalate_from(project, scenario)?;
    let prev_checks = latest(project, scenario).map(|s| s.mark.checks).unwrap_or_default();
    let disjoint =
        !checks.is_empty() && !prev_checks.is_empty() && !checks.iter().any(|c| prev_checks.iter().any(|p| p == c));
    Some(if disjoint { Followup::Different { finding, prev_checks } } else { Followup::Same { finding, sakka_reason } })
}

/// 発見に付ける目印（[`FINDING_MARK`] の値）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopMark {
    /// いまは常に `script`。
    pub cause: ReportedCause,
    /// 開発役が書いた、どこがどう食い違うか（報告の文）。
    pub report: String,
    /// Sakka が前に台本の側ではないと仕分けた発見（また「台本」と報告されたとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_of: Option<String>,
    /// そのときの Sakka の理由。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sakka_reason: Option<String>,
    /// 開発役が原因の欄に書いた、食い違うチェックの id。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// Sakka が前に台本の側ではないと仕分けた発見のうち、食い違うチェックが 1 つも重ならなかったもの
    /// （違う食い違いなので Sakka の仕分け待ち。オーナーの判断待ちにはしない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub different_from: Option<String>,
}

impl StopMark {
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// Sakka の仕分け（`triage.md` の 1 行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StopTriage {
    pub disposition: Disposition,
    /// その行の説明。
    pub note: String,
}

/// 「台本」の報告で止めた記録 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScriptStop {
    /// 置いた発見の id。
    pub finding: String,
    /// 止めた日時（発見の `at`）。
    pub at: String,
    pub mark: StopMark,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage: Option<StopTriage>,
}

impl ScriptStop {
    /// オーナーの判断待ちの止まり（Sakka が台本の側ではないと仕分けたのに、また「台本」と報告された）か。
    pub fn is_repeat(&self) -> bool {
        self.mark.repeat_of.is_some()
    }

    fn disposition(&self) -> Option<Disposition> {
        self.triage.as_ref().map(|t| t.disposition)
    }
}

/// `--scenario` を付けない修正ループに選ばれない理由。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "hold", rename_all = "snake_case")]
pub enum Hold {
    /// 開発役が「台本」と報告して止まり、Sakka がまだ仕分けていない。
    AwaitingSakka { scenario: String, finding: String },
    /// Sakka が台本の側ではないと仕分けたのにまた「台本」と報告されて止まり、オーナーの判断を待っている。
    AwaitingOwner { scenario: String, finding: String },
}

impl Hold {
    pub fn scenario(&self) -> &str {
        match self {
            Hold::AwaitingSakka { scenario, .. } | Hold::AwaitingOwner { scenario, .. } => scenario,
        }
    }

    pub fn finding(&self) -> &str {
        match self {
            Hold::AwaitingSakka { finding, .. } | Hold::AwaitingOwner { finding, .. } => finding,
        }
    }

    /// 理由の 1 行（シナリオ名は含まない）。
    pub fn reason_ja(&self) -> String {
        match self {
            Hold::AwaitingSakka { finding, .. } => format!(
                "Sakka の仕分け待ち（発見 {finding}。開発役が原因を台本の側と報告して修正ループが止まった。sakka consult --finding {finding} で仕分ける）"
            ),
            Hold::AwaitingOwner { finding, .. } => format!(
                "オーナーの判断待ち（発見 {finding}。Sakka が台本の側ではないと仕分けたあとに、開発役がまた原因を台本の側と報告した）"
            ),
        }
    }
}

/// Sakka の仕分け（またはオーナーのページの選択）で修正ループの順番待ちに戻った理由。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Returned {
    /// 止めたときの発見（オーナーが戻したときは、オーナーの判断待ちだった発見）。
    pub finding: String,
    /// Sakka の仕分け（オーナーがページで戻したときは `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<Disposition>,
    /// オーナーがページの判断のカードで「修正ループの順番待ちに戻す」を選んだ発見（`from: human`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requeued_by_owner: Option<String>,
    /// `triage.md` のその行の説明。
    pub note: String,
    /// 止めたときの開発役の報告の文。
    pub report: String,
    /// 止めた日時。
    pub at: String,
}

impl Returned {
    pub fn reason_ja(&self) -> String {
        if let Some(h) = &self.requeued_by_owner {
            return format!(
                "オーナーがページで順番待ちに戻した（判断のカードの「{REQUEUE_LABEL}」を選んだ発見 {h}。オーナーの判断待ちだった発見 {}）",
                self.finding
            );
        }
        match self.disposition {
            Some(Disposition::Applied) => format!("Sakka が台本を直した（発見 {}）: {}", self.finding, self.note),
            _ => format!("Sakka が台本の側ではないと仕分けた（発見 {}）: {}", self.finding, self.note),
        }
    }
}

fn parse_at(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}

fn mark_of(f: &Finding) -> Option<StopMark> {
    f.extra.get(FINDING_MARK).and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// シナリオの自動のチェックが、どれも `at` より後に「通った」と記録されたか（そのあいだに一度通った）。
fn passed_since(project: &Project, scenario: &str, at: &DateTime<FixedOffset>) -> bool {
    let Some(entry) = project.script.scenario(scenario) else { return false };
    let state = project.script.state.scenarios.get(scenario);
    let mut any = false;
    for c in entry.checks().filter(|c| c.mode.counts_as_auto()) {
        any = true;
        let Some(ce) = state.and_then(|s| s.checks.get(&c.id)) else { return false };
        let passed_later = ce.result.iter().chain(ce.history.iter()).any(|r| {
            r.state == RecordState::Passed && r.at.as_deref().and_then(parse_at).is_some_and(|t| &t > at)
        });
        if !passed_later {
            return false;
        }
    }
    any
}

/// シナリオの「台本」の報告で止めた記録（古い順）。シナリオがそのあと一度通っていれば、それより前のものは除く。
pub fn stops(project: &Project, scenario: &str) -> Vec<ScriptStop> {
    let mut out: Vec<(DateTime<FixedOffset>, ScriptStop)> = project
        .script
        .state
        .findings
        .iter()
        .filter(|f| f.kind == "stuck" && f.scenario.as_deref() == Some(scenario))
        .filter_map(|f| {
            let mark = mark_of(f)?;
            let at = parse_at(&f.at)?;
            let triage = project.script.triage.iter().find(|t| t.finding == f.id).map(|t| StopTriage {
                disposition: t.disposition,
                note: t.note.clone(),
            });
            Some((at, ScriptStop { finding: f.id.clone(), at: f.at.clone(), mark, triage }))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.finding.cmp(&b.1.finding)));
    // 一番新しい止まりのあとに通っていれば、どれも数えない（それより前に通っていたものは、新しい止まりで上書きされる）。
    if out.last().is_some_and(|(at, _)| passed_since(project, scenario, at)) {
        return Vec::new();
    }
    out.into_iter().map(|(_, s)| s).collect()
}

/// 一番新しい止まり。
pub fn latest(project: &Project, scenario: &str) -> Option<ScriptStop> {
    stops(project, scenario).pop()
}

/// オーナーが、オーナーの判断待ちの発見 `finding` に、ページの判断のカードで「修正ループの順番待ちに戻す」を
/// 選んだ発見（id と日時）。
fn owner_requeue(project: &Project, finding: &str) -> Option<(String, String)> {
    project
        .script
        .state
        .findings
        .iter()
        .filter(|f| f.from == daihon_core::FindingFrom::Human)
        .filter(|f| f.extra.get("answers").and_then(|v| v.as_str()) == Some(finding))
        .filter(|f| f.extra.get("choice").and_then(|v| v.as_str()).map(str::trim) == Some(REQUEUE_LABEL))
        .max_by_key(|f| parse_at(&f.at))
        .map(|f| (f.id.clone(), f.at.clone()))
}

/// `--scenario` を付けない修正ループに選ばれない理由（選んでよければ `None`）。
pub fn hold(project: &Project, scenario: &str) -> Option<Hold> {
    let s = latest(project, scenario)?;
    let scenario = scenario.to_string();
    let finding = s.finding.clone();
    match (s.is_repeat(), s.disposition()) {
        (_, Some(Disposition::Applied)) => None,
        (false, Some(Disposition::Declined)) => None,
        (true, _) if owner_requeue(project, &finding).is_some() => None,
        (true, _) => Some(Hold::AwaitingOwner { scenario, finding }),
        (false, None) => Some(Hold::AwaitingSakka { scenario, finding }),
    }
}

/// Sakka の仕分け（またはオーナーのページの選択）で修正ループの順番待ちに戻っているか（戻っていればその理由）。
pub fn returned(project: &Project, scenario: &str) -> Option<Returned> {
    let s = latest(project, scenario)?;
    if s.is_repeat() && s.disposition() != Some(Disposition::Applied) {
        let (human, at) = owner_requeue(project, &s.finding)?;
        return Some(Returned {
            finding: s.finding,
            disposition: None,
            requeued_by_owner: Some(human),
            note: String::new(),
            report: s.mark.report,
            at,
        });
    }
    let t = s.triage.clone()?;
    Some(Returned {
        finding: s.finding,
        disposition: Some(t.disposition),
        requeued_by_owner: None,
        note: t.note,
        report: s.mark.report,
        at: s.at,
    })
}

/// 開発役がまた「台本」と報告したらオーナーの判断に回すときの、前の止まり（発見の id と Sakka の理由）。
/// Sakka が台本の側ではないと仕分けた止まり（とそのあとのオーナーの判断待ち）が一番新しいとき。
pub fn escalate_from(project: &Project, scenario: &str) -> Option<(String, String)> {
    let s = latest(project, scenario)?;
    match (s.is_repeat(), s.disposition()) {
        (_, Some(Disposition::Applied)) => None,
        (_, Some(Disposition::Declined)) => {
            let reason = s.triage.map(|t| t.note).unwrap_or_default();
            Some((s.finding, reason))
        }
        (true, None) => Some((s.finding, s.mark.sakka_reason.unwrap_or_default())),
        (false, None) => None,
    }
}

/// 開発役に渡すタスクの、報告の原因の欄の節。
pub fn cause_section() -> String {
    format!(
        "\n## 報告の原因の欄（必ず書く）\n\n\
         報告の最後に、`KANTOKU_SUMMARY` の行とは別に、原因の欄の行を必ず 1 行書いてください。書き方は次のとおりです。\n\n\
         ```text\n{CAUSE_MARKER} <製品|台本|分からない>\n```\n\n\
         - 値は `製品`・`台本`・`分からない` のどれか 1 つ（`{CAUSE_MARKER} 台本` のように書く）。\n\
         - `製品`: 製品（開発中のプロダクト）を直せば通る。直して通したときもこれ。\n\
         - `台本`: チェックの定義・再実行用スクリプト・試験台の原本と製品が食い違っていて、\
         製品を直しても通らない。\n  \
         このときは、どこがどう食い違うかを `KANTOKU_SUMMARY` に書いてください。修正ループは残りの試行を回さずに止まり、\
         詰まりとして Sakka に渡ります（台本の側かどうかは Sakka がオーナーと仕分けます）。\n  \
         食い違うチェックの id は、原因の欄に `{CAUSE_MARKER} 台本（{CHECKS_LABEL}: s2-c1, s2-c2）` のように書いてください\
         （複数なら `,` か `、` で区切る）。書いたチェックは、詰まりの知らせと発見に出ます。\
         Sakka が台本の側ではないと仕分けて戻ったあとにまた「台本」と報告したとき、食い違うチェックが前の報告と 1 つも重ならなければ\
         違う食い違いとして Sakka に、重なるか、どちらかに書かれていなければ同じ食い違いとしてオーナーに回ります。\n\
         - `分からない`: どちらか決められない。原因の欄が無い報告も、これと同じに扱います（見張り直して、落ちていれば次の試行に進みます）。\n"
    )
}

/// 前に「台本」の報告で止まっていたときの、タスクの節。止まりが無ければ空。
pub fn previous_stop_section(project: &Project, scenario: &str) -> String {
    let Some(s) = latest(project, scenario) else { return String::new() };
    let mut o = format!(
        "\n## 前の試行で開発役が台本の側と報告した\n\n\
         - 前の試行で、開発役が原因を台本の側と報告して修正ループが止まりました（発見 `{}`、{}）。\n\
         - そのときの報告の文: {}\n",
        s.finding,
        super::recheck::short_at(&s.at),
        s.mark.report
    );
    if !s.mark.checks.is_empty() {
        o.push_str(&format!("- そのとき開発役が書いた{CHECKS_LABEL}: {}\n", s.mark.checks.join(", ")));
    }
    if let Some(prev) = &s.mark.different_from {
        o.push_str(&format!(
            "- これは、Sakka が前に台本の側ではないと仕分けた発見 `{prev}` とは違う食い違い（{CHECKS_LABEL}が重ならない）として、Sakka の仕分け待ちになったものです。\n"
        ));
    }
    if let (Some(prev), Some(reason)) = (&s.mark.repeat_of, &s.mark.sakka_reason) {
        o.push_str(&format!(
            "- これは、Sakka が前に台本の側ではないと仕分けた（発見 `{prev}`、理由: {reason}）あとに、また台本の側と報告されたものです（オーナーの判断待ち）。\n"
        ));
    }
    match &s.triage {
        Some(StopTriage { disposition: Disposition::Declined, note }) => {
            o.push_str(&format!("- Sakka の仕分け: 台本の側ではない（`[declined]`）。理由: {note}\n"));
            o.push_str(
                "- 台本は変わっていません。Sakka の理由を読んで、製品を直して通してください。\
                 ここでまた原因を「台本」と報告すると、修正ループは止まります。食い違うチェックが前の報告と 1 つでも重なるか、\
                 書かれていなければ、Sakka ではなくオーナーの判断待ちになります（1 つも重ならない違う食い違いなら Sakka の仕分け待ち）。\n",
            );
        }
        Some(StopTriage { disposition: Disposition::Applied, note }) => {
            o.push_str(&format!("- Sakka の仕分け: 台本を直した（`[applied]`）。どう直したか: {note}\n"));
            o.push_str("- 直った台本（チェックの定義・手順）に合わせて、製品を直して通してください。\n");
        }
        None if s.is_repeat() => match owner_requeue(project, &s.finding) {
            Some((human, _)) => o.push_str(&format!(
                "- オーナーがページで順番待ちに戻しました（判断のカードの「{REQUEUE_LABEL}」を選んだ発見 `{human}`）。\
                 台本は変わっていません。台本の側ではないとして、製品を直して通してください。\n"
            )),
            None => o.push_str("- まだオーナーの判断待ちですが、`--scenario` で名指しされたので回しています。\n"),
        },
        None => {
            o.push_str("- Sakka はまだ仕分けていませんが、`--scenario` で名指しされたので回しています。\n");
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_cause_line() {
        assert_eq!(parse_cause("KANTOKU_SUMMARY: x\nKANTOKU_CAUSE: 台本\n"), Some(ReportedCause::Script));
        assert_eq!(parse_cause("- `KANTOKU_CAUSE: 製品`"), Some(ReportedCause::Product));
        assert_eq!(parse_cause("KANTOKU_CAUSE: script"), Some(ReportedCause::Script));
        assert_eq!(parse_cause("KANTOKU_CAUSE: 台本（s2-c1 の期待が違う）"), Some(ReportedCause::Script));
        assert_eq!(parse_cause("KANTOKU_CAUSE: 分からない"), Some(ReportedCause::Unknown));
        assert_eq!(parse_cause("KANTOKU_CAUSE: たぶん"), Some(ReportedCause::Unknown));
        assert_eq!(parse_cause("KANTOKU_SUMMARY: x"), None);
        // 最後の行を使う。
        assert_eq!(parse_cause("KANTOKU_CAUSE: 台本\nKANTOKU_CAUSE: 製品"), Some(ReportedCause::Product));
        assert_eq!(parse_cause("KANTOKU_CAUSE: 台本（食い違うチェック: s1-c2）"), Some(ReportedCause::Script));
    }

    #[test]
    fn reads_the_mismatched_checks() {
        assert_eq!(parse_cause_checks("KANTOKU_CAUSE: 台本（食い違うチェック: s1-c2）"), vec!["s1-c2"]);
        assert_eq!(parse_cause_checks("KANTOKU_CAUSE: 台本（食い違うチェック：s1-c2、s2-c1, s1-c2）"), vec!["s1-c2", "s2-c1"]);
        assert_eq!(parse_cause_checks("- `KANTOKU_CAUSE: 台本（食い違うチェック: `s3-c1`）`"), vec!["s3-c1"]);
        assert_eq!(parse_cause_checks("KANTOKU_CAUSE: script (checks: s2-c1 s2-c2)"), vec!["s2-c1", "s2-c2"]);
        assert!(parse_cause_checks("KANTOKU_CAUSE: 台本").is_empty());
        assert!(parse_cause_checks("KANTOKU_CAUSE: 台本（s2-c1 の期待が違う）").is_empty());
        assert!(parse_cause_checks("KANTOKU_SUMMARY: 食い違うチェック: s1-c1").is_empty());
    }

    #[test]
    fn the_cause_section_explains_the_values() {
        let s = cause_section();
        assert!(s.contains("必ず"));
        assert!(s.contains("`KANTOKU_CAUSE: 台本`"));
        assert!(s.contains("`KANTOKU_CAUSE: 台本（食い違うチェック: s2-c1, s2-c2）`"), "{s}");
        for v in ["製品", "台本", "分からない", "チェックの定義", "再実行用スクリプト", "原本", "直しても通らない", "重ならなければ"] {
            assert!(s.contains(v), "{v}");
        }
    }
}
