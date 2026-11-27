//! Pre-plan design clarifications & non-blocking execution blocker questions,
//! persisted in SQLite (`settings` key `kantoku.pending_questions`) and synced
//! cleanly with two-way `ntfy` smartphone notifications.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::parts::PartState;
use crate::llm::{ClarificationOption, ClarificationQuestion};
use crate::memory::{MemoryError, MemoryStore};
use crate::notify::{NtfyAction, NtfyClient};

const PENDING_QUESTIONS_KEY: &str = "kantoku.pending_questions";
const MAX_STORED_QUESTIONS: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingQuestionKind {
    /// Design clarification before drafting a plan (no cap on question count).
    PrePlan,
    /// Non-blocking blocker raised by a worker during execution.
    ExecutionBlocker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingQuestion {
    pub id: String,
    pub kind: PendingQuestionKind,
    pub project_id: String,
    pub session_id: String,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub part_key: Option<String>,
    pub original_request: String,
    #[serde(default)]
    pub intro: Option<String>,
    pub questions: Vec<ClarificationQuestion>,
    pub created_at: String,
    pub created_unix: i64,
    /// `"open"`, `"answered"`, or `"skipped"`.
    pub status: String,
    #[serde(default)]
    pub answers_summary: Option<String>,
    /// `"ui"`, `"chat"`, or `"ntfy"`.
    #[serde(default)]
    pub answered_via: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationAnswerInput {
    pub question_id: String,
    pub answer: String,
}

impl PendingQuestion {
    pub fn new_pre_plan(
        project_id: impl Into<String>,
        session_id: impl Into<String>,
        original_request: impl Into<String>,
        intro: Option<String>,
        questions: Vec<ClarificationQuestion>,
    ) -> Self {
        let now = Utc::now();
        let short = &Uuid::new_v4().simple().to_string()[..8];
        Self {
            id: format!("q-{short}"),
            kind: PendingQuestionKind::PrePlan,
            project_id: project_id.into(),
            session_id: session_id.into(),
            plan_id: None,
            part_key: None,
            original_request: original_request.into(),
            intro,
            questions,
            created_at: now.to_rfc3339(),
            created_unix: now.timestamp(),
            status: "open".into(),
            answers_summary: None,
            answered_via: None,
        }
    }

    pub fn new_execution_blocker(
        project_id: impl Into<String>,
        session_id: impl Into<String>,
        plan_id: impl Into<String>,
        part_key: Option<String>,
        part_title: &str,
        question_text: impl Into<String>,
        options: Vec<String>,
    ) -> Self {
        let now = Utc::now();
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let q = ClarificationQuestion {
            id: "q1".into(),
            question: question_text.into(),
            why: Some(format!("パーツ「{part_title}」の作業を進めるために判断が必要です")),
            options: options
                .into_iter()
                .enumerate()
                .map(|(i, label)| ClarificationOption {
                    label,
                    recommended: i == 0,
                    detail: None,
                })
                .collect(),
        };
        Self {
            id: format!("q-{short}"),
            kind: PendingQuestionKind::ExecutionBlocker,
            project_id: project_id.into(),
            session_id: session_id.into(),
            plan_id: Some(plan_id.into()),
            part_key,
            original_request: format!("パーツ「{part_title}」の実行中ブロッカー"),
            intro: Some(format!(
                "パーツ「{part_title}」の作業中に確認が必要な点が出ました（他の独立パーツは裏で継続しています）。"
            )),
            questions: vec![q],
            created_at: now.to_rfc3339(),
            created_unix: now.timestamp(),
            status: "open".into(),
            answers_summary: None,
            answered_via: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.status == "open"
    }
}

pub fn load_all_questions(store: &MemoryStore) -> Result<Vec<PendingQuestion>, MemoryError> {
    match store.get_setting(PENDING_QUESTIONS_KEY)? {
        Some(raw) => Ok(serde_json::from_str(&raw).unwrap_or_default()),
        None => Ok(Vec::new()),
    }
}

pub fn save_all_questions(store: &MemoryStore, mut items: Vec<PendingQuestion>) -> Result<(), MemoryError> {
    if items.len() > MAX_STORED_QUESTIONS {
        let drain = items.len() - MAX_STORED_QUESTIONS;
        items.drain(0..drain);
    }
    let json = serde_json::to_string(&items).map_err(|e| MemoryError::Invalid(e.to_string()))?;
    store.set_setting(PENDING_QUESTIONS_KEY, &json)
}

pub fn upsert_question(store: &MemoryStore, q: PendingQuestion) -> Result<PendingQuestion, MemoryError> {
    let mut items = load_all_questions(store)?;
    if let Some(slot) = items.iter_mut().find(|x| x.id == q.id) {
        *slot = q.clone();
    } else {
        items.push(q.clone());
    }
    save_all_questions(store, items)?;
    Ok(q)
}

pub fn list_open_questions(store: &MemoryStore, project_id: Option<&str>) -> Result<Vec<PendingQuestion>, MemoryError> {
    Ok(load_all_questions(store)?
        .into_iter()
        .filter(|q| q.is_open() && project_id.map_or(true, |pid| q.project_id == pid))
        .collect())
}

pub fn get_question(store: &MemoryStore, question_id: &str) -> Result<Option<PendingQuestion>, MemoryError> {
    Ok(load_all_questions(store)?.into_iter().find(|q| q.id == question_id))
}

/// Build recommended answers for every question in `q` (used by one-tap "おすすめで進める").
pub fn recommended_answers(q: &PendingQuestion) -> Vec<ClarificationAnswerInput> {
    q.questions
        .iter()
        .map(|item| {
            let pick = item
                .options
                .iter()
                .find(|o| o.recommended)
                .or_else(|| item.options.first())
                .map(|o| o.label.clone())
                .unwrap_or_else(|| "おすすめにお任せ".into());
            ClarificationAnswerInput {
                question_id: item.id.clone(),
                answer: pick,
            }
        })
        .collect()
}

/// Parse a free-form reply (from chat or `ntfy` phone reply) into structured
/// per-question answers. Handles single numbers (`"1"`), comma/space-separated
/// numbers (`"1, 2"`), or plain text.
pub fn parse_freeform_answers(q: &PendingQuestion, raw: &str) -> Vec<ClarificationAnswerInput> {
    let text = raw.trim();
    if q.questions.is_empty() {
        return Vec::new();
    }

    let resolve_choice = |item: &ClarificationQuestion, token: &str| -> String {
        let t = token.trim();
        if let Ok(num) = t.parse::<usize>() {
            if num >= 1 && num <= item.options.len() {
                return item.options[num - 1].label.clone();
            }
        }
        t.to_string()
    };

    if q.questions.len() == 1 {
        return vec![ClarificationAnswerInput {
            question_id: q.questions[0].id.clone(),
            answer: resolve_choice(&q.questions[0], text),
        }];
    }

    // Try matching comma / slash / newline separated tokens to each question.
    let tokens: Vec<&str> = text
        .split([',', '、', '\n', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() == q.questions.len() {
        return q
            .questions
            .iter()
            .zip(tokens)
            .map(|(item, tok)| {
                // Strip optional `Q1:` / `1:` prefix.
                let stripped = tok
                    .split_once([':', '：'])
                    .map(|(_, rhs)| rhs.trim())
                    .unwrap_or(tok);
                ClarificationAnswerInput {
                    question_id: item.id.clone(),
                    answer: resolve_choice(item, stripped),
                }
            })
            .collect();
    }

    // Otherwise attach the full free-form text to the first question as an overall answer.
    vec![ClarificationAnswerInput {
        question_id: q.questions[0].id.clone(),
        answer: text.to_string(),
    }]
}

/// Format answers into:
/// 1. A concise markdown summary for chat & the planner prompt
/// 2. `(title, conclusion)` pairs to persist as Decisions in SQLite memory.
pub fn format_answers_and_decisions(
    q: &PendingQuestion,
    answers: &[ClarificationAnswerInput],
) -> (String, Vec<(String, String)>) {
    let mut lines = Vec::new();
    let mut decisions = Vec::new();
    for item in &q.questions {
        if let Some(ans) = answers.iter().find(|a| a.question_id == item.id && !a.answer.trim().is_empty()) {
            let val = ans.answer.trim().to_string();
            lines.push(format!("- **{}**: {}", item.question, val));
            decisions.push((item.question.clone(), val));
        }
    }
    if lines.is_empty() {
        for ans in answers.iter().filter(|a| !a.answer.trim().is_empty()) {
            let val = ans.answer.trim().to_string();
            lines.push(format!("- {}", val));
            decisions.push((q.original_request.clone(), val));
        }
    }
    (lines.join("\n"), decisions)
}

/// Render a readable chat message for a `PendingQuestion`.
pub fn render_question_markdown(q: &PendingQuestion) -> String {
    let mut out = String::new();
    let heading = match q.kind {
        PendingQuestionKind::PrePlan => "💬 プランを作成する前に、いくつか確認させてください",
        PendingQuestionKind::ExecutionBlocker => "🙋 作業中の確認事項があります（他パーツは並列で進行中）",
    };
    out.push_str(&format!("{heading}\n\n"));
    if let Some(intro) = q.intro.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("{intro}\n\n"));
    }
    for (idx, item) in q.questions.iter().enumerate() {
        out.push_str(&format!("**Q{}. {}**\n", idx + 1, item.question));
        if let Some(why) = &item.why {
            out.push_str(&format!("- 確認理由: {why}\n"));
        }
        for (oi, opt) in item.options.iter().enumerate() {
            let rec = if opt.recommended { "（おすすめ）" } else { "" };
            let det = opt
                .detail
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            out.push_str(&format!("  {}. {}{rec}{det}\n", oi + 1, opt.label));
        }
        out.push('\n');
    }
    out.push_str("カードから選択して回答するか、そのままチャット（またはスマホ通知への返信）でお答えください。");
    out
}

/// Push an open question to the user's phone via `ntfy`, with up to 3 quick-tap
/// interactive reply buttons.
pub fn send_question_ntfy(
    client: &NtfyClient,
    q: &PendingQuestion,
    project_name: &str,
) -> Result<(), String> {
    let title = match q.kind {
        PendingQuestionKind::PrePlan => format!("[Kantoku] 設計の確認質問（{project_name}）"),
        PendingQuestionKind::ExecutionBlocker => format!("[Kantoku] 作業中の質問（{project_name}）"),
    };
    let mut body = String::new();
    for (idx, item) in q.questions.iter().enumerate() {
        body.push_str(&format!("Q{}: {}\n", idx + 1, item.question));
        for (oi, opt) in item.options.iter().enumerate() {
            let rec = if opt.recommended { " ★おすすめ" } else { "" };
            body.push_str(&format!("  {}. {}{rec}\n", oi + 1, opt.label));
        }
        body.push('\n');
    }
    body.push_str(&format!(
        "返信例: 番号（例: 1 や 1,2）や自由記述をそのまま送信 [ID: {}]",
        q.id
    ));

    let reply_url = client.reply_endpoint_url();
    let mut actions = Vec::new();
    if q.questions.len() == 1 && !q.questions[0].options.is_empty() {
        for (oi, opt) in q.questions[0].options.iter().take(3).enumerate() {
            actions.push(NtfyAction {
                label: format!("{}: {}", oi + 1, opt.label),
                url: reply_url.clone(),
                body: format!("KANTOKU_REPLY {} {}", q.id, oi + 1),
            });
        }
    } else {
        actions.push(NtfyAction {
            label: "おすすめで進める".into(),
            url: reply_url.clone(),
            body: format!("KANTOKU_REPLY {} recommended", q.id),
        });
        if q.kind == PendingQuestionKind::PrePlan {
            actions.push(NtfyAction {
                label: "お任せでプラン作成".into(),
                url: reply_url,
                body: format!("KANTOKU_REPLY {} skip", q.id),
            });
        }
    }
    client.send(&title, &body, &["question"], &actions)
}

/// Push a part-review notification to the user's phone via `ntfy`, with a
/// one-tap `OK（承認して統合）` action button.
pub fn send_part_review_ntfy(
    client: &NtfyClient,
    plan_id: &str,
    project_name: &str,
    part: &PartState,
) -> Result<(), String> {
    let title = format!("[Kantoku] パーツ確認待ち: {}（{project_name}）", part.title);
    let pass = part.verification_results.iter().filter(|r| r.success).count();
    let total = part.verification_results.len();
    let short_plan = &plan_id[..8.min(plan_id.len())];
    let body = format!(
        "パーツ `{}` の単体テストが通過しました（検証 {pass}/{total}・変更 {} ファイル）。\n要点: {}\n\nボタンまたは「OK」と返信すると承認して統合します。",
        part.part_key,
        part.changed_files.len(),
        part.summary.as_deref().unwrap_or("実装完了")
    );
    let actions = vec![NtfyAction {
        label: "OK（承認して統合）".into(),
        url: client.reply_endpoint_url(),
        body: format!("KANTOKU_PART_OK {short_plan} {}", part.part_key),
    }];
    client.send(&title, &body, &["eyes"], &actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numbered_and_freeform_replies() {
        let q = PendingQuestion::new_pre_plan(
            "p1",
            "s1",
            "アプリを作りたい",
            None,
            vec![
                ClarificationQuestion {
                    id: "q1".into(),
                    question: "対象 OS は？".into(),
                    why: None,
                    options: vec![
                        ClarificationOption { label: "macOS のみ".into(), recommended: true, detail: None },
                        ClarificationOption { label: "macOS + Windows".into(), recommended: false, detail: None },
                    ],
                },
                ClarificationQuestion {
                    id: "q2".into(),
                    question: "UI の形は？".into(),
                    why: None,
                    options: vec![
                        ClarificationOption { label: "CLI のみ".into(), recommended: false, detail: None },
                        ClarificationOption { label: "GUI 付き".into(), recommended: true, detail: None },
                    ],
                },
            ],
        );
        let a = parse_freeform_answers(&q, "1, 2");
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].answer, "macOS のみ");
        assert_eq!(a[1].answer, "GUI 付き");

        let rec = recommended_answers(&q);
        assert_eq!(rec[0].answer, "macOS のみ");
        assert_eq!(rec[1].answer, "GUI 付き");
    }
}
