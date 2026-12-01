//! 先行調査の一覧（設計メモ 6.1）。
//!
//! 先行調査ごとに、問い・期限・結果（未決／可／条件つき可／不可）・期限切れか・
//! それを待っているシナリオを出す。期限を過ぎて未決のものは「続ける・方式を変える・
//! 範囲を縮める」を決めるよう促す。結果が不可なら「代替案か見送りを決める」、
//! 条件つき可なら条件を出して、どちらも `sakka consult --spike <id>` へ案内する
//! （期限切れのときと同じ形）。リスクフラグつきのシナリオが先行調査の結果待ちで
//! 着手できないという判定は `daihon-core` の `blocked_by`／`next_actionable` を使う
//! （自前では作らない）。

use std::path::Path;

use chrono::NaiveDate;
use daihon_core::{
    next_actionable, status_report_at, Dependency, Project, SpikeStatus, StatusReport,
};
use serde::Serialize;

use super::{
    fingerprint, send_once, FileSink, Ledger, Notice, NoticeKind, NoticeResult, NoticeSink,
    SendOutcome,
};

/// 先行調査 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpikeRow {
    pub id: String,
    pub question: String,
    pub deadline: Option<String>,
    /// `open`・`go`・`conditional`・`no_go`。
    pub status: SpikeStatus,
    /// 表示名（未決・可・条件つき可・不可）。
    pub status_label: String,
    pub overdue: bool,
    /// 結果はあるが定義が変わって古くなった（未決として扱われる）。
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<String>,
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    pub r#box: Option<String>,
    /// この先行調査を待っている稼働中のシナリオ。
    pub waiting: Vec<String>,
    /// 期限切れ・不可・条件つき可のときに促す 1 行（`sakka consult --spike` の案内つき）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// 先行調査のせいで着手できないシナリオ（結果待ち、または結果が不可）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedScenario {
    pub id: String,
    pub summary: String,
    pub risk: Vec<String>,
    /// 止めている先行調査（結果待ち・不可の両方）。
    pub spikes: Vec<String>,
    /// そのうち結果が不可のもの（待っても進まない。代替案か見送りを決める）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_go: Vec<String>,
}

/// `kantoku spike list` の中身。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpikeList {
    pub today: String,
    pub spikes: Vec<SpikeRow>,
    /// 先に片づける先行調査（未決で、待っているシナリオがあるもの。期限の早い順）。
    pub first: Vec<String>,
    /// 先行調査の結果待ちで着手できないシナリオ。
    pub blocked: Vec<BlockedScenario>,
    /// 次に着手できるシナリオ（`daihon_core::next_actionable`）。
    pub next_scenario: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_summary: Option<String>,
}

/// 期限切れのときに促す 1 行。
pub fn overdue_prompt(id: &str, deadline: Option<&str>) -> String {
    format!(
        "期限（{}）を過ぎて未決です。続ける・方式を変える・範囲を縮める、のどれにするか決めてください（sakka consult --spike {id}）",
        deadline.unwrap_or("?")
    )
}

/// 結果が不可のときに促す 1 行。
pub fn no_go_prompt(id: &str) -> String {
    format!("先行調査が不可。代替案か見送りを決める（sakka consult --spike {id}）")
}

/// 結果が条件つき可のときに出す 1 行（条件つき）。
pub fn conditional_prompt(id: &str, conditions: Option<&str>) -> String {
    format!(
        "条件つき可（条件: {}）。{}",
        conditions.map(str::trim).filter(|c| !c.is_empty()).unwrap_or("記録なし"),
        conditional_next(id)
    )
}

fn conditional_next(id: &str) -> String {
    format!("この条件で進めてよいか確かめる（sakka consult --spike {id}）")
}

/// 今日の日付で一覧を作る。
pub fn build(project: &Project) -> SpikeList {
    build_at(project, chrono::Local::now().date_naive())
}

/// 日付を決めて一覧を作る（テスト用）。
pub fn build_at(project: &Project, today: NaiveDate) -> SpikeList {
    let report = status_report_at(&project.script, today);
    build_from(project, &report, today)
}

fn build_from(project: &Project, report: &StatusReport, today: NaiveDate) -> SpikeList {
    let spikes: Vec<SpikeRow> = report
        .spikes
        .iter()
        .map(|s| SpikeRow {
            id: s.id.clone(),
            question: s.question.clone(),
            deadline: s.deadline.clone(),
            status: s.status,
            status_label: s.status.label().to_string(),
            overdue: s.overdue,
            stale: s.stale,
            conditions: s.conditions.clone(),
            r#box: s.r#box.clone(),
            waiting: s.scenarios.clone(),
            prompt: if s.overdue {
                Some(overdue_prompt(&s.id, s.deadline.as_deref()))
            } else {
                match s.status {
                    SpikeStatus::NoGo => Some(no_go_prompt(&s.id)),
                    SpikeStatus::Conditional => Some(conditional_prompt(&s.id, s.conditions.as_deref())),
                    _ => None,
                }
            },
        })
        .collect();
    let mut first: Vec<&SpikeRow> = spikes
        .iter()
        .filter(|s| s.status == SpikeStatus::Open && !s.waiting.is_empty())
        .collect();
    first.sort_by(|a, b| {
        let key = |s: &SpikeRow| {
            (
                !s.overdue,
                s.deadline.clone().unwrap_or_else(|| "9999".into()),
            )
        };
        key(a).cmp(&key(b))
    });
    let blocked = report
        .scenarios
        .iter()
        .filter_map(|v| {
            let spikes: Vec<String> = v
                .blocked_by
                .iter()
                .filter_map(|d| match d {
                    Dependency::Spike(id) => Some(id.clone()),
                    Dependency::Scenario(_) => None,
                })
                .collect();
            let no_go = spikes
                .iter()
                .filter(|id| report.spikes.iter().any(|s| &s.id == *id && s.status == SpikeStatus::NoGo))
                .cloned()
                .collect();
            (!spikes.is_empty()).then(|| BlockedScenario {
                id: v.id.clone(),
                summary: v.summary.clone(),
                risk: v.risk.clone(),
                spikes,
                no_go,
            })
        })
        .collect();
    let next_scenario = next_actionable(&project.script);
    let next_summary = next_scenario
        .as_deref()
        .and_then(|id| project.script.scenario(id))
        .map(|e| e.summary.clone());
    SpikeList {
        today: today.format("%Y-%m-%d").to_string(),
        first: first.iter().map(|s| s.id.clone()).collect(),
        spikes,
        blocked,
        next_scenario,
        next_summary,
    }
}

impl SpikeList {
    pub fn overdue(&self) -> impl Iterator<Item = &SpikeRow> {
        self.spikes.iter().filter(|s| s.overdue)
    }

    /// 人が読むテキスト。
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        if self.spikes.is_empty() {
            o.push_str("先行調査はありません。\n");
        } else {
            o.push_str(&format!(
                "先行調査（{} 件、{} 時点）\n",
                self.spikes.len(),
                self.today
            ));
        }
        for s in &self.spikes {
            let mut tags = vec![s.status_label.clone()];
            if s.overdue {
                tags.push("期限切れ".into());
            }
            if s.stale {
                tags.push("定義が変わったので結果は古い".into());
            }
            o.push_str(&format!(
                "\n- {} [{}] 期限 {}\n",
                s.id,
                tags.join("・"),
                s.deadline.as_deref().unwrap_or("なし")
            ));
            o.push_str(&format!("  問い: {}\n", s.question));
            if let Some(c) = &s.conditions {
                o.push_str(&format!("  条件: {c}\n"));
            }
            if let Some(b) = &s.r#box {
                o.push_str(&format!("  再現の箱: {b}\n"));
            }
            if !s.waiting.is_empty() {
                o.push_str(&format!("  待っているシナリオ: {}\n", s.waiting.join("、")));
            }
            if let Some(p) = &s.prompt {
                if s.status == SpikeStatus::Conditional && !s.overdue {
                    // 条件は上の「条件:」の行に出ているので、案内だけを出す。
                    o.push_str(&format!("  → {}\n", conditional_next(&s.id)));
                } else {
                    o.push_str(&format!("  ⚠ {p}\n"));
                }
            }
        }
        o.push('\n');
        if self.first.is_empty() {
            o.push_str("先に片づける先行調査: なし\n");
        } else {
            o.push_str(&format!(
                "先に片づける先行調査: {}\n",
                self.first.join("、")
            ));
        }
        for b in &self.blocked {
            let risk = if b.risk.is_empty() {
                String::new()
            } else {
                format!("、リスク: {}", b.risk.join(", "))
            };
            let waiting: Vec<&str> =
                b.spikes.iter().filter(|s| !b.no_go.contains(s)).map(String::as_str).collect();
            let mut parts = Vec::new();
            if !waiting.is_empty() {
                parts.push(format!("{} の結果待ち", waiting.join("、")));
            }
            for id in &b.no_go {
                parts.push(format!("先行調査 {id} が不可。代替案か見送りを決める"));
            }
            o.push_str(&format!("  着手待ち: {}（{}{risk}）\n", b.id, parts.join("／")));
            for id in &b.no_go {
                o.push_str(&format!("    相談: sakka consult --spike {id}\n"));
            }
        }
        match (&self.next_scenario, &self.next_summary) {
            (Some(id), Some(sum)) => {
                o.push_str(&format!("次に着手できるシナリオ: {id}（{sum}）\n"))
            }
            (Some(id), None) => o.push_str(&format!("次に着手できるシナリオ: {id}\n")),
            _ => o.push_str("次に着手できるシナリオ: なし\n"),
        }
        o
    }

    /// 期限切れがあれば、その知らせ。鍵は `spike_overdue`、指紋は期限切れの組。
    pub fn overdue_notice(&self) -> Option<Notice> {
        let rows: Vec<&SpikeRow> = self.overdue().collect();
        if rows.is_empty() {
            return None;
        }
        let mut body = format!("期限を過ぎて未決の先行調査が {} 件あります。\n", rows.len());
        let mut parts = Vec::new();
        for s in &rows {
            body.push_str(&format!("\n- {}: {}\n", s.id, s.question));
            if !s.waiting.is_empty() {
                body.push_str(&format!("  待っているシナリオ: {}\n", s.waiting.join("、")));
            }
            body.push_str(&format!("  {}\n", s.prompt.clone().unwrap_or_default()));
            parts.push(format!("{}@{}", s.id, s.deadline.as_deref().unwrap_or("")));
        }
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let title = format!(
            "先行調査の期限切れ: {}",
            rows.iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join("、")
        );
        Some(
            Notice::new(NoticeKind::SpikeOverdue, "spike_overdue", title, body)
                .with_fingerprint(fingerprint(&refs))
                .with_data(serde_json::to_value(&rows).unwrap_or_default()),
        )
    }
}

/// [`notify_overdue`] の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum NotifyOutcome {
    Sent {
        location: String,
    },
    /// 同じ期限切れをもう知らせた。
    AlreadySent {
        at: String,
    },
    /// 期限切れがない。
    NothingOverdue,
}

/// 期限切れを 1 回だけ知らせる。
pub fn notify_overdue(
    list: &SpikeList,
    sink: &dyn NoticeSink,
    ledger: &mut Ledger,
) -> NoticeResult<NotifyOutcome> {
    let Some(n) = list.overdue_notice() else {
        return Ok(NotifyOutcome::NothingOverdue);
    };
    Ok(match send_once(sink, ledger, &n)? {
        SendOutcome::Sent(r) => NotifyOutcome::Sent {
            location: r.location,
        },
        SendOutcome::AlreadySent { at } => NotifyOutcome::AlreadySent { at },
    })
}

/// `kantoku spike list --notify` の中身（試験用の出力先）。
pub fn notify_for_root(root: &Path, list: &SpikeList) -> NoticeResult<NotifyOutcome> {
    let mut ledger = Ledger::load_for_root(root);
    notify_overdue(list, &FileSink::for_root(root), &mut ledger)
}
