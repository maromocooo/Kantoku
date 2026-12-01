//! Compare two judges on the same questions (e.g. Jev vs a local judge),
//! lining records up by question hash.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::log::{is_correct, JudgeRecord, SCORE_TOLERANCE};
use crate::Answer;

/// Agreement numbers for one question kind.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KindAgreement {
    pub common: usize,
    pub both_answered: usize,
    pub agreements: usize,
}

/// One question the two judges answered differently.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disagreement {
    pub question_hash: String,
    pub summary: String,
    pub a: Answer,
    pub b: Answer,
}

/// Result of [`compare_logs`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// Most frequent judge name on each side.
    pub judge_a: String,
    pub judge_b: String,
    /// Questions in both logs.
    pub common: usize,
    pub only_a: usize,
    pub only_b: usize,
    /// Common questions where neither side said unknown.
    pub both_answered: usize,
    pub agreements: usize,
    /// `agreements / both_answered`.
    pub agreement_rate: Option<f64>,
    /// Unknown answers among the common questions.
    pub a_unknown: usize,
    pub b_unknown: usize,
    /// Common questions with a truth (from either log).
    pub labeled: usize,
    pub a_correct: usize,
    pub b_correct: usize,
    pub a_accuracy: Option<f64>,
    pub b_accuracy: Option<f64>,
    /// Mean time over the common questions.
    pub a_mean_elapsed_ms: Option<f64>,
    pub b_mean_elapsed_ms: Option<f64>,
    pub by_kind: BTreeMap<String, KindAgreement>,
    pub disagreements: Vec<Disagreement>,
}

/// Do two answers say the same thing? Same format and value (scores within
/// [`SCORE_TOLERANCE`]); probabilities are not compared.
pub fn answers_agree(a: &Answer, b: &Answer) -> bool {
    match (a, b) {
        (Answer::YesNo { value: x, .. }, Answer::YesNo { value: y, .. }) => x == y,
        (Answer::Choice { value: x, .. }, Answer::Choice { value: y, .. }) => x == y,
        (Answer::Score { value: x, .. }, Answer::Score { value: y, .. }) => (x - y).abs() <= SCORE_TOLERANCE,
        _ => false,
    }
}

fn latest_by_hash(records: &[JudgeRecord]) -> HashMap<&str, &JudgeRecord> {
    let mut m: HashMap<&str, &JudgeRecord> = HashMap::new();
    for r in records {
        match m.get(r.question_hash.as_str()) {
            Some(prev) if prev.ts > r.ts => {}
            _ => {
                m.insert(r.question_hash.as_str(), r);
            }
        }
    }
    m
}

fn main_judge(records: &[JudgeRecord]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in records {
        *counts.entry(r.judge.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, n)| *n)
        .map(|(j, _)| j.to_string())
        .unwrap_or_default()
}

fn ratio(n: usize, d: usize) -> Option<f64> {
    (d > 0).then(|| n as f64 / d as f64)
}

/// Compare two logs (one per judge). If a question appears several times in
/// a log, the latest record counts.
pub fn compare_logs(a: &[JudgeRecord], b: &[JudgeRecord]) -> Comparison {
    let ma = latest_by_hash(a);
    let mb = latest_by_hash(b);
    let mut c = Comparison {
        judge_a: main_judge(a),
        judge_b: main_judge(b),
        ..Default::default()
    };
    let mut hashes: Vec<&str> = ma.keys().copied().collect();
    hashes.sort_unstable();
    let (mut ta, mut tb) = (0.0, 0.0);
    for h in hashes {
        let ra = ma[h];
        let Some(rb) = mb.get(h) else {
            c.only_a += 1;
            continue;
        };
        c.common += 1;
        ta += ra.elapsed_ms as f64;
        tb += rb.elapsed_ms as f64;
        let k = c.by_kind.entry(ra.kind.as_str().to_string()).or_default();
        k.common += 1;
        c.a_unknown += usize::from(ra.answer.is_unknown());
        c.b_unknown += usize::from(rb.answer.is_unknown());
        if !ra.answer.is_unknown() && !rb.answer.is_unknown() {
            c.both_answered += 1;
            k.both_answered += 1;
            if answers_agree(&ra.answer, &rb.answer) {
                c.agreements += 1;
                k.agreements += 1;
            } else {
                c.disagreements.push(Disagreement {
                    question_hash: h.to_string(),
                    summary: ra.summary.clone(),
                    a: ra.answer.clone(),
                    b: rb.answer.clone(),
                });
            }
        }
        if let Some(t) = ra.truth.as_ref().or(rb.truth.as_ref()) {
            c.labeled += 1;
            c.a_correct += usize::from(is_correct(&ra.answer, &t.value));
            c.b_correct += usize::from(is_correct(&rb.answer, &t.value));
        }
    }
    c.only_b = mb.keys().filter(|h| !ma.contains_key(*h)).count();
    c.agreement_rate = ratio(c.agreements, c.both_answered);
    c.a_accuracy = ratio(c.a_correct, c.labeled);
    c.b_accuracy = ratio(c.b_correct, c.labeled);
    if c.common > 0 {
        c.a_mean_elapsed_ms = Some(ta / c.common as f64);
        c.b_mean_elapsed_ms = Some(tb / c.common as f64);
    }
    c
}

/// Compare two judges recorded in one log (e.g. a primary judge and its
/// shadow writing to the same file).
pub fn compare_judges(records: &[JudgeRecord], judge_a: &str, judge_b: &str) -> Comparison {
    let a: Vec<JudgeRecord> = records.iter().filter(|r| r.judge == judge_a).cloned().collect();
    let b: Vec<JudgeRecord> = records.iter().filter(|r| r.judge == judge_b).cloned().collect();
    let mut c = compare_logs(&a, &b);
    c.judge_a = judge_a.to_string();
    c.judge_b = judge_b.to_string();
    c
}

impl Comparison {
    /// Plain-text rendering for a terminal.
    pub fn to_text(&self) -> String {
        let pct = |x: Option<f64>| x.map_or("n/a".to_string(), |v| format!("{:.0}%", v * 100.0));
        let ms = |x: Option<f64>| x.map_or("n/a".to_string(), |v| format!("{v:.0} ms"));
        let mut s = format!(
            "{} vs {}\ncommon questions: {} (only {}: {}, only {}: {})\n\
             agreement: {} of {} answered by both ({})\n\
             unknown: {} {}, {} {}\n\
             accuracy on {} labeled: {} {}, {} {}\n\
             mean time: {} {}, {} {}\n",
            self.judge_a, self.judge_b,
            self.common, self.judge_a, self.only_a, self.judge_b, self.only_b,
            self.agreements, self.both_answered, pct(self.agreement_rate),
            self.judge_a, self.a_unknown, self.judge_b, self.b_unknown,
            self.labeled, self.judge_a, pct(self.a_accuracy), self.judge_b, pct(self.b_accuracy),
            self.judge_a, ms(self.a_mean_elapsed_ms), self.judge_b, ms(self.b_mean_elapsed_ms),
        );
        for (kind, k) in &self.by_kind {
            s.push_str(&format!(
                "  {kind}: {} of {} agree ({} common)\n",
                k.agreements, k.both_answered, k.common
            ));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{Truth, TruthValue};
    use crate::{Question, QuestionKind, Verdict};

    fn rec(prompt: &str, judge: &str, answer: Answer, ms: u64) -> JudgeRecord {
        let q = Question::new(QuestionKind::LogMatches, prompt);
        JudgeRecord::from_verdict(&q, &Verdict::new(judge, answer, ""), ms)
    }

    #[test]
    fn compares_by_hash() {
        let mut a = vec![
            rec("q1", "local", Answer::yes(0.9), 10),
            rec("q2", "local", Answer::no(0.8), 10),
            rec("q3", "local", Answer::Unknown, 10),
            rec("q4", "local", Answer::yes(0.6), 10),
        ];
        a[0].truth = Some(Truth::new(TruthValue::Bool(true)));
        let b = vec![
            rec("q1", "jev", Answer::yes(0.7), 30),
            rec("q2", "jev", Answer::yes(0.8), 30),
            rec("q3", "jev", Answer::yes(0.8), 30),
            rec("q5", "jev", Answer::yes(0.8), 30),
        ];
        let c = compare_logs(&a, &b);
        assert_eq!((c.judge_a.as_str(), c.judge_b.as_str()), ("local", "jev"));
        assert_eq!((c.common, c.only_a, c.only_b), (3, 1, 1));
        assert_eq!((c.both_answered, c.agreements), (2, 1));
        assert_eq!(c.agreement_rate, Some(0.5));
        assert_eq!((c.a_unknown, c.b_unknown), (1, 0));
        assert_eq!((c.labeled, c.a_correct, c.b_correct), (1, 1, 1));
        assert_eq!(c.a_mean_elapsed_ms, Some(10.0));
        assert_eq!(c.b_mean_elapsed_ms, Some(30.0));
        assert_eq!(c.disagreements.len(), 1);
        assert_eq!(c.by_kind["log_matches"].common, 3);
        assert!(c.to_text().contains("agreement: 1 of 2"));
    }

    #[test]
    fn one_log_two_judges_and_latest_wins() {
        let mut old = rec("q1", "local", Answer::no(0.9), 1);
        old.ts -= chrono::Duration::seconds(60);
        let recs = vec![
            old,
            rec("q1", "local", Answer::yes(0.9), 1),
            rec("q1", "cmd:x", Answer::yes(0.9), 1),
        ];
        let c = compare_judges(&recs, "local", "cmd:x");
        assert_eq!(c.agreements, 1);
        assert_eq!(c.judge_b, "cmd:x");
        assert_eq!(compare_logs(&[], &[]).agreement_rate, None);
    }

    #[test]
    fn agreement_rules() {
        assert!(answers_agree(&Answer::score(0.5, 0.1), &Answer::score(0.6, 0.9)));
        assert!(!answers_agree(&Answer::score(0.5, 0.1), &Answer::score(0.61, 0.9)));
        assert!(!answers_agree(&Answer::yes(0.5), &Answer::choice("yes", 0.5)));
        assert!(!answers_agree(&Answer::Unknown, &Answer::Unknown));
    }
}
