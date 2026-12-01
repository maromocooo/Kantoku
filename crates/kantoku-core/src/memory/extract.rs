//! Rule-based extraction of design decisions and glossary terms from
//! conversation text (Japanese and English).
//!
//! The overseer writes agreements in a lightly structured form
//! (`決定: ...` / `理由: ...` / `用語: X = Y`), and users tend to phrase
//! definitions as `「X」とは Y` or conclusions as `〜に決めました`. These rules
//! are intentionally conservative: a missed extraction can still be recorded
//! explicitly, while a false one would pollute long-term memory.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionDraft {
    pub title: String,
    pub conclusion: String,
    pub rationale: Option<String>,
    pub tradeoffs: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermDraft {
    pub term: String,
    pub meaning: String,
    pub context: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extracted {
    pub decisions: Vec<DecisionDraft>,
    pub terms: Vec<TermDraft>,
}

impl Extracted {
    pub fn is_empty(&self) -> bool {
        self.decisions.is_empty() && self.terms.is_empty()
    }
}

const DECISION_PREFIXES: &[&str] = &[
    "決定:", "決定：", "【決定】", "設計判断:", "設計判断：", "合意:", "合意：", "Decision:",
    "decision:", "ADR:",
];
const RATIONALE_PREFIXES: &[&str] = &[
    "理由:", "理由：", "根拠:", "根拠：", "背景:", "背景：", "Rationale:", "rationale:", "Why:",
];
const TRADEOFF_PREFIXES: &[&str] = &[
    "トレードオフ:", "トレードオフ：", "懸念:", "懸念：", "Tradeoffs:", "Tradeoff:",
    "tradeoffs:", "tradeoff:",
];
const TERM_PREFIXES: &[&str] = &["用語:", "用語：", "【用語】", "Term:", "term:", "Glossary:"];
const CONTEXT_PREFIXES: &[&str] = &["文脈:", "文脈：", "Context:", "context:"];
const DECISION_SUFFIXES: &[&str] = &[
    "に決定しました",
    "に決定した",
    "に決めました",
    "に決めた",
    "で合意しました",
    "で合意した",
    "することにしました",
    "することにした",
    "を採用しました",
    "を採用する",
];

fn strip_bullet(line: &str) -> &str {
    let t = line.trim();
    for b in ["- ", "* ", "・", "• "] {
        if let Some(rest) = t.strip_prefix(b) {
            return rest.trim_start();
        }
    }
    t
}

fn strip_any_prefix<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn clean_meaning(s: &str) -> String {
    let mut m = s.trim().trim_start_matches(['、', ',']).trim();
    loop {
        let before = m;
        for suffix in ["。", ".", "のことです", "のこと", "を指します", "です"] {
            if let Some(rest) = m.strip_suffix(suffix) {
                m = rest.trim_end();
            }
        }
        if m == before {
            break;
        }
    }
    m.to_string()
}

fn title_from(conclusion: &str) -> String {
    const MAX: usize = 60;
    let c = conclusion.trim().trim_end_matches('。');
    if c.chars().count() <= MAX {
        c.to_string()
    } else {
        let mut t: String = c.chars().take(MAX).collect();
        t.push('…');
        t
    }
}

/// Split `X = Y` style definitions on the first separator.
fn split_definition(s: &str) -> Option<(String, String)> {
    for sep in [" = ", "=", "＝", " — ", " - ", "：", ": ", ":"] {
        if let Some((term, meaning)) = s.split_once(sep) {
            let term = term.trim().trim_matches(['`', '「', '」', '『', '』']).trim();
            let meaning = clean_meaning(meaning);
            if !term.is_empty() && !meaning.is_empty() {
                return Some((term.to_string(), meaning));
            }
        }
    }
    None
}

/// `「X」とは Y` / `『X』とは Y` / `` `X` とは Y ``.
fn quoted_definition(sentence: &str) -> Option<(String, String)> {
    for (open, close) in [("「", "」"), ("『", "』"), ("`", "`")] {
        let Some(rest) = sentence.trim().strip_prefix(open) else {
            continue;
        };
        let Some((term, after)) = rest.split_once(close) else {
            continue;
        };
        let after = after.trim_start();
        let Some(meaning) = after.strip_prefix("とは") else {
            continue;
        };
        let term = term.trim();
        let meaning = clean_meaning(meaning);
        if !term.is_empty() && term.chars().count() <= 40 && !meaning.is_empty() {
            return Some((term.to_string(), meaning));
        }
    }
    None
}

fn sentences(line: &str) -> impl Iterator<Item = &str> {
    line.split_inclusive('。').map(str::trim).filter(|s| !s.is_empty())
}

/// Extract decisions and glossary terms from free-form conversation text.
pub fn extract_from_text(text: &str) -> Extracted {
    let mut out = Extracted::default();
    // Which list the last structured record went to, so that `理由:` /
    // `文脈:` follow-up lines attach to the right record.
    enum Last {
        None,
        Decision,
        Term,
    }
    let mut last = Last::None;

    for raw in text.lines() {
        let line = strip_bullet(raw);
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = strip_any_prefix(line, DECISION_PREFIXES) {
            out.decisions.push(DecisionDraft {
                title: title_from(rest),
                conclusion: rest.trim_end_matches('。').to_string(),
                rationale: None,
                tradeoffs: None,
            });
            last = Last::Decision;
            continue;
        }
        if let Some(rest) = strip_any_prefix(line, RATIONALE_PREFIXES) {
            match last {
                Last::Decision => {
                    let d = out.decisions.last_mut().expect("last decision");
                    append(&mut d.rationale, rest);
                }
                Last::Term => {
                    let t = out.terms.last_mut().expect("last term");
                    append(&mut t.context, rest);
                }
                Last::None => {}
            }
            continue;
        }
        if let Some(rest) = strip_any_prefix(line, TRADEOFF_PREFIXES) {
            if let (Last::Decision, Some(d)) = (&last, out.decisions.last_mut()) {
                append(&mut d.tradeoffs, rest);
            }
            continue;
        }
        if let Some(rest) = strip_any_prefix(line, CONTEXT_PREFIXES) {
            if let (Last::Term, Some(t)) = (&last, out.terms.last_mut()) {
                append(&mut t.context, rest);
            }
            continue;
        }
        if let Some(rest) = strip_any_prefix(line, TERM_PREFIXES) {
            if let Some((term, meaning)) = split_definition(rest) {
                push_term(&mut out.terms, term, meaning, None);
                last = Last::Term;
            }
            continue;
        }

        // Unstructured prose: look for definitions and conclusions sentence by sentence.
        last = Last::None;
        for sentence in sentences(line) {
            if let Some((term, meaning)) = quoted_definition(sentence) {
                push_term(&mut out.terms, term, meaning, Some(sentence.to_string()));
                continue;
            }
            let body = sentence.trim_end_matches(['。', '.', '!', '！']);
            if DECISION_SUFFIXES.iter().any(|s| body.ends_with(s)) {
                let rationale = body
                    .split_once("ため、")
                    .or_else(|| body.split_once("ので、"))
                    // `簡単なため` / `仕様のため` → drop the connective な / の.
                    .map(|(why, _)| {
                        let why = why.trim();
                        why.strip_suffix(['な', 'の']).unwrap_or(why).trim().to_string()
                    })
                    .filter(|s| !s.is_empty());
                out.decisions.push(DecisionDraft {
                    title: title_from(body),
                    conclusion: body.to_string(),
                    rationale,
                    tradeoffs: None,
                });
            }
        }
    }
    out
}

fn append(slot: &mut Option<String>, text: &str) {
    match slot {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(text);
        }
        None => *slot = Some(text.to_string()),
    }
}

fn push_term(terms: &mut Vec<TermDraft>, term: String, meaning: String, context: Option<String>) {
    // A later definition of the same term in one message wins.
    terms.retain(|t| !t.term.eq_ignore_ascii_case(&term));
    terms.push(TermDraft {
        term,
        meaning,
        context,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_decision_with_rationale_and_tradeoffs() {
        let ex = extract_from_text(
            "- 決定: 永続化には SQLite を使う。\n  理由: 単一ファイルでバックアップしやすい\n  トレードオフ: 同時書き込みに弱い",
        );
        assert_eq!(ex.decisions.len(), 1);
        let d = &ex.decisions[0];
        assert_eq!(d.conclusion, "永続化には SQLite を使う");
        assert_eq!(d.rationale.as_deref(), Some("単一ファイルでバックアップしやすい"));
        assert_eq!(d.tradeoffs.as_deref(), Some("同時書き込みに弱い"));
    }

    #[test]
    fn structured_terms_in_several_notations() {
        let ex = extract_from_text(
            "用語: ト書き = 親シナリオに付随する枝葉の条件\n文脈: daihon のシナリオ管理\nTerm: overseer: the single conversational agent",
        );
        assert_eq!(ex.terms.len(), 2);
        assert_eq!(ex.terms[0].term, "ト書き");
        assert_eq!(ex.terms[0].meaning, "親シナリオに付随する枝葉の条件");
        assert_eq!(ex.terms[0].context.as_deref(), Some("daihon のシナリオ管理"));
        assert_eq!(ex.terms[1].term, "overseer");
    }

    #[test]
    fn quoted_definitions_in_prose() {
        let ex = extract_from_text("「台本」とは、シナリオファイル一式のことです。ほかの話。");
        assert_eq!(ex.terms.len(), 1);
        assert_eq!(ex.terms[0].term, "台本");
        assert_eq!(ex.terms[0].meaning, "シナリオファイル一式");
        assert!(ex.terms[0].context.as_deref().unwrap().contains("台本"));
    }

    #[test]
    fn prose_conclusions_become_decisions() {
        let ex = extract_from_text("配布が簡単なため、Tauri を採用しました。");
        assert_eq!(ex.decisions.len(), 1);
        assert_eq!(ex.decisions[0].rationale.as_deref(), Some("配布が簡単"));
    }

    #[test]
    fn ordinary_chat_extracts_nothing() {
        for text in [
            "こんにちは、今日は何をしましょうか？",
            "それとはまた別の話です。",
            "ビルドが失敗したのでログを見てください",
            "理由: 前置きなしの理由行は無視される",
        ] {
            assert!(extract_from_text(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn duplicate_term_in_one_message_keeps_last() {
        let ex = extract_from_text("用語: A = one\n用語: a = two");
        assert_eq!(ex.terms.len(), 1);
        assert_eq!(ex.terms[0].meaning, "two");
    }
}
