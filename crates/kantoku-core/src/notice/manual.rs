//! 人の確認リスト（設計メモ 5.3）。
//!
//! 載せるもの（シナリオごと）:
//!
//! - `[manual:…]` のチェックのうち、そのシナリオの auto（`Other` を含む）が全部通っていて、
//!   まだ確かめていない（未検証・検証待ち）もの
//! - 土台確認が要るもの（`foundation_pending`）。ただし、そのシナリオが待っている先行調査の
//!   結果がまだ出ていないものは載せない（「先行調査で動いた時点で 1 回だけ」）。
//!   同じチェックが人の確認として載るときは、土台確認として別に載せず、人の確認の項目に
//!   「土台の確認も兼ねる」の印を付ける（製品で通したと記録すれば土台確認も済むため）
//! - 仮想で通って実機で落ちた記録（仮想テストの穴。`daihon check … --fail --gap <id>`）
//! - 条件つき可の先行調査（人の確認とは別の欄。件数には数えない）。条件の文と、可に上げる打ち方
//!   （`daihon check spike <id> --go --reason <根拠>`）つき。補助行 `spike:` でつながった人の確認が
//!   まだなら、この欄には出さず、その人の確認の項目に「この 1 回で済むもの」として添える。
//!   つながった人の確認がもう人の記録で通っていれば、通った記録を根拠にした打ち方を 1 つだけ出す
//!
//! 状態の導出は `daihon-core` の `status_report` を使う。リストの中身が前回の通知から
//! 変わったときだけ、試験用の出力先に 1 件出す（[`notify_if_changed`]）。

use std::path::Path;

use daihon_core::derive::{linked_go_reason, spike_go_command, ConditionalGuide};
use daihon_core::{status_report, CheckStatus, Dependency, Mode, Project, Status, StatusReport};
use serde::Serialize;

use super::{
    fingerprint, send_once, FileSink, Ledger, Notice, NoticeKind, NoticeResult, NoticeSink,
    SendOutcome,
};

/// 項目の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// `[manual]` の確認（リリース前の確認）。
    Manual,
    /// 土台確認（`[foundation]`。先行調査で動いた時点で 1 回）。
    Foundation,
}

/// 確認 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManualItem {
    pub check: String,
    pub kind: ItemKind,
    /// 人が要る理由（`physical-input` など）。
    pub reasons: Vec<String>,
    /// 理由の表示名（物理入力・OS のダイアログ・体感・見た目）。
    pub reason_labels: Vec<String>,
    /// 操作（区切りがなければ空）。
    pub operation: String,
    /// 期待。
    pub expect: String,
    /// チェックの今の状態（`pending`・`stale`）。土台確認では `foundation_pending`。
    pub status: String,
    /// 記録するコマンド（通った・落ちた）。
    pub record_pass: String,
    pub record_fail: String,
    /// 仮想で同じ要件を確かめている auto のチェック（食い違えば `--gap` に使う）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub virtual_pairs: Vec<String>,
    /// 人の確認で、土台の確認も兼ねる（`[foundation]` で土台確認がまだ）。製品で通したと
    /// 記録すれば土台確認も済むので、土台確認として別に載せない。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub also_foundation: bool,
    /// この人の確認を通せば残りの条件が満たされる、条件つき可の先行調査（補助行 `spike:`）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also_spikes: Vec<AlsoSpike>,
}

/// 人の確認 1 回で済む、先行調査の残りの条件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlsoSpike {
    pub spike: String,
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<String>,
}

/// 条件つき可の先行調査 1 件（人の確認とは別の欄）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpikeItem {
    pub spike: String,
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<String>,
    /// 残りの条件をもう確かめた人の確認（`<シナリオ>/<チェック>` と、通した日時）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_by: Option<ConfirmedBy>,
    /// 可に上げる打ち方。
    pub record_go: String,
}

/// 先行調査の残りの条件を確かめた、人が通した記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfirmedBy {
    pub scenario: String,
    pub check: String,
    pub at: String,
}

/// 仮想テストの穴 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GapItem {
    pub at: String,
    pub virtual_check: String,
    pub virtual_by: String,
    pub virtual_at: String,
    pub real_check: String,
    pub real_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
}

/// シナリオごとのまとまり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManualGroup {
    pub scenario: String,
    pub summary: String,
    pub items: Vec<ManualItem>,
    /// 仮想テストの穴。
    pub virtual_gaps: Vec<GapItem>,
}

/// 人の確認リスト。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManualList {
    pub title: String,
    pub groups: Vec<ManualGroup>,
    /// 確認の件数（穴は数えない）。
    pub items: usize,
    pub virtual_gaps: usize,
    /// 条件つき可の先行調査（人の確認の件数には数えない）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub spikes: Vec<SpikeItem>,
    /// 中身の指紋（変わったときだけ通知する）。
    pub fingerprint: String,
}

/// 理由の表示名。
pub fn reason_label(reason: &str) -> String {
    match reason {
        "physical-input" => "物理入力".into(),
        "os-dialog" => "OS のダイアログ".into(),
        "feel" => "体感".into(),
        "visual" => "見た目".into(),
        other => other.to_string(),
    }
}

fn quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// 台本からリストを作る。
pub fn build(project: &Project) -> ManualList {
    build_from(project, &status_report(&project.script))
}

/// 導出済みの状態からリストを作る（テストで日付を固定するため）。
pub fn build_from(project: &Project, report: &StatusReport) -> ManualList {
    let script = &project.script;
    let mut groups = Vec::new();
    for view in &report.scenarios {
        if matches!(view.status, Status::Declined | Status::Undetailed) {
            continue;
        }
        let Some(entry) = script.scenario(&view.id) else {
            continue;
        };
        let autos_passed = view
            .steps
            .iter()
            .flat_map(|s| s.checks.iter())
            .filter(|c| c.mode.counts_as_auto())
            .all(|c| c.status == CheckStatus::Passed);
        let waiting_on_spike = view
            .blocked_by
            .iter()
            .any(|d| matches!(d, Dependency::Spike(_)));
        let spike_box = entry
            .after
            .iter()
            .filter_map(|d| match d {
                Dependency::Spike(id) => report
                    .spikes
                    .iter()
                    .find(|s| &s.id == id)
                    .and_then(|s| s.r#box.clone()),
                Dependency::Scenario(_) => None,
            })
            .next();
        let mut items = Vec::new();
        let located: Vec<(usize, &daihon_core::derive::CheckView)> = view
            .steps
            .iter()
            .flat_map(|st| st.checks.iter().map(move |c| (st.number, c)))
            .collect();
        for &(step_no, c) in &located {
            let def = entry.check(&c.id);
            let operation = def.map(|d| d.operation.clone()).unwrap_or_default();
            let expect = def
                .map(|d| d.expect.clone())
                .unwrap_or_else(|| c.text.clone());
            let covers = def.map(|d| d.covers.clone()).unwrap_or_default();
            // 同じ要件（covers）を仮想で確かめている auto。同じステップのものを先に。
            let mut virtual_pairs: Vec<(bool, String)> = located
                .iter()
                .filter(|(_, o)| o.mode.counts_as_auto() && o.id != c.id)
                .filter(|(_, o)| {
                    entry
                        .check(&o.id)
                        .is_some_and(|d| d.covers.iter().any(|r| covers.contains(r)))
                })
                .map(|(n, o)| (*n != step_no, o.id.clone()))
                .collect();
            virtual_pairs.sort_by_key(|(other_step, _)| *other_step);
            let virtual_pairs: Vec<String> = virtual_pairs.into_iter().map(|(_, id)| id).collect();
            let base = format!("daihon check {} {}", view.id, c.id);
            let reason_labels: Vec<String> = c.reasons.iter().map(|r| reason_label(r)).collect();
            let manual_ready = c.mode == Mode::Manual
                && autos_passed
                && matches!(c.status, CheckStatus::Pending | CheckStatus::Stale);
            let foundation_due = c.foundation_confirmed == Some(false) && !waiting_on_spike;
            // 人の確認として載るなら、土台確認はそれで兼ねる（同じ操作を 2 回頼まない）。
            if foundation_due && !manual_ready {
                let target = spike_box
                    .as_deref()
                    .map(|b| format!(" --target {}", quote(b)))
                    .unwrap_or_default();
                items.push(ManualItem {
                    check: c.id.clone(),
                    kind: ItemKind::Foundation,
                    reasons: c.reasons.clone(),
                    reason_labels: c
                        .reasons
                        .iter()
                        .map(|r| reason_label(r))
                        .collect::<Vec<_>>(),
                    operation: operation.clone(),
                    expect: expect.clone(),
                    status: "foundation_pending".into(),
                    record_pass: format!("{base} --foundation --pass{target} --device '<実機>'"),
                    record_fail: format!("{base} --foundation --fail{target} --reason '<理由>'"),
                    virtual_pairs: Vec::new(),
                    also_foundation: false,
                    also_spikes: Vec::new(),
                });
            }
            if manual_ready {
                items.push(ManualItem {
                    check: c.id.clone(),
                    kind: ItemKind::Manual,
                    reasons: c.reasons.clone(),
                    reason_labels,
                    operation,
                    expect,
                    status: if c.status == CheckStatus::Stale {
                        "stale"
                    } else {
                        "pending"
                    }
                    .into(),
                    record_pass: format!("{base} --pass --device '<実機>'"),
                    record_fail: format!("{base} --fail --reason '<理由>'"),
                    virtual_pairs,
                    also_foundation: c.foundation_confirmed == Some(false),
                    also_spikes: c
                        .spikes
                        .iter()
                        .filter_map(|id| report.spikes.iter().find(|s| &s.id == id))
                        .filter(|s| {
                            matches!(s.conditional_guide(), Some(ConditionalGuide::Waiting(_)))
                        })
                        .map(|s| AlsoSpike {
                            spike: s.id.clone(),
                            question: s.question.clone(),
                            conditions: s.conditions.clone(),
                        })
                        .collect(),
                });
            }
        }
        let virtual_gaps: Vec<GapItem> = script
            .state
            .scenarios
            .get(&view.id)
            .map(|st| {
                st.virtual_gaps
                    .iter()
                    .map(|g| GapItem {
                        at: g.at.clone(),
                        virtual_check: g.virtual_side.check.clone(),
                        virtual_by: g.virtual_side.by.as_str().to_string(),
                        virtual_at: g.virtual_side.at.clone(),
                        real_check: g.real.check.clone(),
                        real_at: g.real.at.clone(),
                        summary: g.real.summary.clone(),
                        finding: g.finding.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if items.is_empty() && virtual_gaps.is_empty() {
            continue;
        }
        groups.push(ManualGroup {
            scenario: view.id.clone(),
            summary: view.summary.clone(),
            items,
            virtual_gaps,
        });
    }
    let items = groups.iter().map(|g| g.items.len()).sum();
    let virtual_gaps = groups.iter().map(|g| g.virtual_gaps.len()).sum();
    // 条件つき可の先行調査（つながった人の確認がまだのものは、その項目に添えたので出さない）。
    let spikes: Vec<SpikeItem> = report
        .spikes
        .iter()
        .filter_map(|s| {
            let confirmed_by = match s.conditional_guide()? {
                ConditionalGuide::Waiting(_) => return None,
                ConditionalGuide::Unlinked => None,
                ConditionalGuide::Confirmed(l) => Some(ConfirmedBy {
                    scenario: l.scenario.clone(),
                    check: l.check.clone(),
                    at: l.passed_at.clone().unwrap_or_default(),
                }),
            };
            let record_go = match &confirmed_by {
                Some(c) => spike_go_command(&s.id, &linked_go_reason(&c.scenario, &c.check)),
                None => spike_go_command(&s.id, "<根拠>"),
            };
            Some(SpikeItem {
                spike: s.id.clone(),
                question: s.question.clone(),
                conditions: s.conditions.clone(),
                confirmed_by,
                record_go,
            })
        })
        .collect();
    let mut parts: Vec<String> = Vec::new();
    for g in &groups {
        for i in &g.items {
            parts.push(format!(
                "{}/{}/{:?}{}/{}/{}",
                g.scenario,
                i.check,
                i.kind,
                if i.also_foundation { "+foundation" } else { "" },
                i.status,
                i.expect
            ));
        }
        for v in &g.virtual_gaps {
            parts.push(format!("gap/{}/{}/{}", g.scenario, v.real_check, v.at));
        }
    }
    for sp in &spikes {
        parts.push(format!("spike/{}/{}", sp.spike, sp.record_go));
    }
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    ManualList {
        title: report.title.clone(),
        groups,
        items,
        virtual_gaps,
        spikes,
        fingerprint: fingerprint(&refs),
    }
}

impl ManualList {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.spikes.is_empty()
    }

    /// 人が読むテキスト。
    pub fn render_text(&self) -> String {
        let mut o = self.render_manual();
        if !self.spikes.is_empty() {
            o.push_str(&format!(
                "\n条件つき可の先行調査（{} 件。条件が満たされたら可に上げる）\n",
                self.spikes.len()
            ));
            for sp in &self.spikes {
                o.push_str(&format!("  - {}: {}\n", sp.spike, sp.question));
                if let Some(c) = &sp.conditions {
                    o.push_str(&format!("    条件: {c}\n"));
                }
                match &sp.confirmed_by {
                    Some(c) => {
                        let at = if c.at.is_empty() {
                            String::new()
                        } else {
                            format!("、{}", c.at)
                        };
                        o.push_str(&format!(
                            "    残りの条件は {} の {} でもう確かめた（人が実機で通した記録{at}）\n",
                            c.scenario, c.check
                        ));
                        o.push_str(&format!("    可に上げる: {}\n", sp.record_go));
                    }
                    None => {
                        o.push_str(&format!("    可に上げる: {}\n", sp.record_go));
                        o.push_str(&format!("    相談: sakka consult --spike {}\n", sp.spike));
                    }
                }
            }
        }
        o
    }

    /// 人の確認の部分。
    fn render_manual(&self) -> String {
        if self.groups.is_empty() {
            return "人の確認が要る項目はありません。\n".into();
        }
        let mut o = format!("人の確認リスト（{} 件", self.items);
        if self.virtual_gaps > 0 {
            o.push_str(&format!("、仮想テストの穴 {} 件", self.virtual_gaps));
        }
        o.push_str("）\n");
        for g in &self.groups {
            o.push_str(&format!("\n■ {}: {}\n", g.scenario, g.summary));
            for i in &g.items {
                let kind = match i.kind {
                    ItemKind::Manual if i.also_foundation => "人の確認・土台の確認も兼ねる",
                    ItemKind::Manual => "人の確認",
                    ItemKind::Foundation => "土台確認（1 回だけ実機で）",
                };
                let why = if i.reason_labels.is_empty() {
                    String::new()
                } else {
                    format!("・理由: {}", i.reason_labels.join("・"))
                };
                o.push_str(&format!("  - {} [{kind}{why}]\n", i.check));
                if i.also_foundation || !i.also_spikes.is_empty() {
                    let mut also = Vec::new();
                    if i.also_foundation {
                        also.push("土台の確認".to_string());
                    }
                    for a in &i.also_spikes {
                        let cond = a
                            .conditions
                            .as_deref()
                            .map(|c| format!("（{c}）"))
                            .unwrap_or_default();
                        also.push(format!(
                            "先行調査 {}「{}」の残りの条件{cond}",
                            a.spike, a.question
                        ));
                    }
                    o.push_str(&format!("    この 1 回で済むもの: {}\n", also.join(" / ")));
                }
                if !i.operation.is_empty() {
                    o.push_str(&format!("    操作: {}\n", i.operation));
                }
                o.push_str(&format!("    期待: {}\n", i.expect));
                o.push_str(&format!("    通った: {}\n", i.record_pass));
                o.push_str(&format!("    落ちた: {}\n", i.record_fail));
                if let (ItemKind::Manual, Some(v)) = (i.kind, i.virtual_pairs.first()) {
                    o.push_str(&format!("      （仮想の {v} は通っているので、実機だけで落ちたなら --gap {v} を付けて仮想テストの穴として残す）\n"));
                }
            }
            for v in &g.virtual_gaps {
                let why = v
                    .summary
                    .as_deref()
                    .map(|s| format!("（{s}）"))
                    .unwrap_or_default();
                o.push_str(&format!(
                    "  ! 仮想テストの穴: 仮想では {} が通った（{}、{}）のに、実機の {} が落ちた{why}\n",
                    v.virtual_check, v.virtual_by, v.virtual_at, v.real_check
                ));
                if let Some(f) = &v.finding {
                    o.push_str(&format!("    発見: {f}（sakka consult --finding {f}）\n"));
                }
            }
        }
        o
    }

    /// 知らせ 1 件にする。鍵は `manual`、指紋はリストの中身から。
    pub fn to_notice(&self) -> Notice {
        let title = format!("人の確認が {} 件そろいました", self.items);
        Notice::new(NoticeKind::Manual, "manual", title, self.render_text())
            .with_fingerprint(self.fingerprint.clone())
            .with_data(serde_json::to_value(self).unwrap_or_default())
    }
}

/// [`notify_if_changed`] の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum NotifyOutcome {
    Sent {
        location: String,
    },
    /// 前回の通知と同じ中身。
    Unchanged {
        at: String,
    },
    /// 確認する項目がない。
    Empty,
}

/// リストの中身が前回の通知から変わっていれば、出力先に 1 件出す。
pub fn notify_if_changed(
    list: &ManualList,
    sink: &dyn NoticeSink,
    ledger: &mut Ledger,
) -> NoticeResult<NotifyOutcome> {
    if list.is_empty() {
        return Ok(NotifyOutcome::Empty);
    }
    Ok(match send_once(sink, ledger, &list.to_notice())? {
        SendOutcome::Sent(r) => NotifyOutcome::Sent {
            location: r.location,
        },
        SendOutcome::AlreadySent { at } => NotifyOutcome::Unchanged { at },
    })
}

/// `kantoku manual --notify` の中身（試験用の出力先）。
pub fn notify_for_root(root: &Path, list: &ManualList) -> NoticeResult<NotifyOutcome> {
    let mut ledger = Ledger::load_for_root(root);
    notify_if_changed(list, &FileSink::for_root(root), &mut ledger)
}
