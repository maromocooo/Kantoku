//! Rule-based routing of a chat message to the right overseer behaviour.

use serde::{Deserialize, Serialize};

use crate::workers::WorkerKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    /// 「xxx プロジェクトの xxx ってどういう意味だっけ？」 — answered from memory
    /// without touching the current work context.
    MemoryQuestion,
    /// 「こういう物が欲しい」 — produce a plan, do not implement yet.
    DevRequest,
    /// Feedback on a plan that is waiting for approval → re-plan.
    RefinePlan,
    /// Approval of the plan that is waiting for approval.
    ApprovePlan,
    /// 「追加で〇〇を調べて／確認して」 — spawn a background read-only
    /// investigation subagent in a separate process and report back to chat.
    Investigate,
    Chat,
}

const QUESTION_MARKERS: &[&str] = &[
    "どういう意味", "ってなに", "って何", "とは何", "とはなに", "なんだっけ", "何だっけ", "だっけ",
    "でしたっけ", "教えて", "なぜ", "なんで", "どうして", "理由", "経緯", "背景", "意味", "what is",
    "what's", "what does", "why did", "meaning",
];
const STRONG_QUESTION_MARKERS: &[&str] = &[
    "どういう意味", "だっけ", "でしたっけ", "って何", "ってなに", "とは何", "とはなに", "理由は", "経緯",
];
const MEMORY_LOOKUP_MARKERS: &[&str] = &[
    "プロジェクト", "だっけ", "でしたっけ", "どういう意味", "って何", "ってなに", "とは何", "とはなに",
    "理由は", "経緯", "背景", "決めた理由", "選んだ理由", "what is", "what's", "meaning",
];
const DEV_MARKERS: &[&str] = &[
    "欲しい", "ほしい", "作って", "作りたい", "つくって", "実装して", "追加して", "開発して", "作成して",
    "構築して", "を作る", "を実装", "続きを進めて", "続きをやって", "続きをお願い", "残りを進めて",
    "残りをやって", "残りを仕上げて", "仕上げて", "通し切って", "通るまで", "直して", "修正して",
    "解消して", "不足分", "やり残し", "全部通して", "自動チェックを通", "build me", "i want",
    "i need", "please build", "please create", "implement ", "continue working", "finish the remaining",
];
const APPROVAL_PREFIXES: &[&str] = &[
    "承認", "ok", "okay", "はい", "それで", "このプランで", "この内容で", "進めて", "お願いします",
    "lgtm", "approve", "いいです", "良いです", "問題ない", "go",
];
const INVESTIGATE_MARKERS: &[&str] = &[
    "調べて", "調査して", "調査お願い", "確認して", "検証して", "チェックして", "見てきて",
    "見てみて", "原因を調べ", "原因を探", "コードを見て", "ログを見て", "試してみて",
    "実行してみて", "動かしてみて", "investigate", "look into", "check why",
];

fn has_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

/// If the user explicitly asks for a specific agent (`claude で調べて`, `codex で確認`),
/// honour that choice.
pub fn requested_worker_hint(text: &str) -> Option<WorkerKind> {
    let lower = text.to_ascii_lowercase();
    for (kw, kind) in [
        ("claude", WorkerKind::Claude),
        ("codex", WorkerKind::Codex),
        ("agy", WorkerKind::Agy),
    ] {
        if lower.contains(kw) {
            return Some(kind);
        }
    }
    None
}

/// Classify a user message. `plan_pending` is true when the current project
/// has a plan waiting for approval.
pub fn classify_intent(text: &str, plan_pending: bool) -> Intent {
    let has_attachments = crate::attachments::has_attachments_block(text);
    let stripped = if has_attachments {
        crate::attachments::strip_attachments_block(text)
    } else {
        text.to_string()
    };
    let t = crate::memory::normalize_text(stripped.trim());
    if t.is_empty() && has_attachments {
        // Attachment-only message (e.g., pasted screenshot without text) should be
        // inspected by the overseer in chat (or refine a pending plan).
        return if plan_pending { Intent::RefinePlan } else { Intent::Chat };
    }
    let is_question_form = t.ends_with('?') || t.ends_with('？');

    if plan_pending
        && !has_attachments
        && t.chars().count() <= 40
        && !is_question_form
        && APPROVAL_PREFIXES.iter().any(|p| t.starts_with(p))
    {
        return Intent::ApprovePlan;
    }

    let dev = has_any(&t, DEV_MARKERS);
    let investigate = has_any(&t, INVESTIGATE_MARKERS);
    let question = has_any(&t, QUESTION_MARKERS);

    // Explicit investigation / verification request while no unapproved plan
    // is pending (and not a memory lookup like `〜ってどういう意味だっけ？`).
    if !plan_pending
        && investigate
        && !dev
        && !has_any(&t, STRONG_QUESTION_MARKERS)
        && !has_any(&t, &["プロジェクト", "だっけ", "でしたっけ"])
    {
        return Intent::Investigate;
    }

    // When screenshots or files are attached, route questions like
    // 「このエラー教えて」 to the multimodal overseer (Chat / RefinePlan)
    // instead of SQLite-only memory search — unless the user explicitly asks
    // about cross-project recorded terminology / decisions.
    let explicit_memory_lookup = has_any(&t, &["プロジェクト", "だっけ", "でしたっけ", "どういう意味"]);
    if question
        && (!has_attachments || explicit_memory_lookup)
        && (!dev || (is_question_form && has_any(&t, STRONG_QUESTION_MARKERS)))
    {
        if !plan_pending || has_any(&t, MEMORY_LOOKUP_MARKERS) {
            return Intent::MemoryQuestion;
        }
        return Intent::RefinePlan;
    }
    if dev {
        return if plan_pending && !has_any(&t, &["別の", "新しく", "新規"]) {
            Intent::RefinePlan
        } else {
            Intent::DevRequest
        };
    }
    if plan_pending {
        return Intent::RefinePlan;
    }
    Intent::Chat
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_typical_messages() {
        assert_eq!(
            classify_intent("seguito プロジェクトのト書きってどういう意味だっけ？", false),
            Intent::MemoryQuestion
        );
        assert_eq!(classify_intent("SQLite を選んだ理由を教えて", false), Intent::MemoryQuestion);
        assert_eq!(
            classify_intent("名前を渡すと挨拶する CLI が欲しい", false),
            Intent::DevRequest
        );
        assert_eq!(classify_intent("承認します", true), Intent::ApprovePlan);
        assert_eq!(classify_intent("OK、このプランで進めて", true), Intent::ApprovePlan);
        assert_eq!(classify_intent("承認します", false), Intent::Chat);
        assert_eq!(classify_intent("ステップ 3 は不要です", true), Intent::RefinePlan);
        assert_eq!(classify_intent("なぜ Python を使うの？", true), Intent::RefinePlan);
        assert_eq!(classify_intent("ステップ 3 について教えて", true), Intent::RefinePlan);
        assert_eq!(
            classify_intent("設定の永続化を SQLite にした理由は？", true),
            Intent::MemoryQuestion
        );
        assert_eq!(
            classify_intent("seguito プロジェクトのト書きってどういう意味だっけ？", true),
            Intent::MemoryQuestion
        );
        assert_eq!(classify_intent("こんにちは", false), Intent::Chat);
        assert_eq!(
            classify_intent("ト書きを表示する機能が欲しいけど、ト書きってどういう意味だっけ？", false),
            Intent::MemoryQuestion
        );
        assert_eq!(
            classify_intent("追加で stream --dry-run が落ちた原因を調べておいて", false),
            Intent::Investigate
        );
        assert_eq!(
            classify_intent("今のコードで BlackHole 周りがどうなっているか agy で調査して", false),
            Intent::Investigate
        );
        assert_eq!(requested_worker_hint("codex でテストを確認して"), Some(WorkerKind::Codex));
        assert_eq!(classify_intent("ステップ 3 を確認して", true), Intent::RefinePlan);
        assert_eq!(classify_intent("調査結果を表示する画面を作って", false), Intent::DevRequest);
        assert_eq!(classify_intent("続きを進めて", false), Intent::DevRequest);
        assert_eq!(classify_intent("シナリオを通し切って", false), Intent::DevRequest);
        assert_eq!(classify_intent("不足分を自動で仕上げて", false), Intent::DevRequest);

        // Attachment-only message and screenshot questions go to the multimodal overseer,
        // never falsely triggering ApprovePlan or SQLite-only MemoryQuestion.
        let att_only = "[添付ファイル]\n- [image/png | 12KB] ok-screen.png (`/tmp/ok-screen.png`)";
        assert_eq!(classify_intent(att_only, false), Intent::Chat);
        assert_eq!(classify_intent(att_only, true), Intent::RefinePlan);
        let att_q = format!("このエラーの原因教えて\n\n{att_only}");
        assert_eq!(classify_intent(&att_q, false), Intent::Chat);
        let att_dev = format!("この画面崩れを直して欲しい\n\n{att_only}");
        assert_eq!(classify_intent(&att_dev, false), Intent::DevRequest);
    }
}
