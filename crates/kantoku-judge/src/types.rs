//! Question / answer types shared by every judge.
//!
//! Everything here is plain data with serde derives so it can travel as JSON
//! (to a [`crate::CommandJudge`], into the judge log, or between processes).
//! Inputs are deliberately plain structs: this crate does not depend on the
//! Daihon scenario types. The caller copies what it knows into a [`Context`].

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What kind of judgement is being asked for.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// Does this check need to be verified again (e.g. after a change)?
    /// With [`AnswerFormat::Choice`]: which of the candidate checks should be
    /// re-verified first?
    NeedsReverify,
    /// Does the log (and exit code) match the expected result?
    LogMatches,
    /// Has the work drifted away from the scenario it should be serving?
    Drift,
    /// Is the work stuck (same error repeating, no progress)?
    Stuck,
    /// Anything else. Only external judges are expected to answer these.
    #[default]
    Other,
}

impl QuestionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            QuestionKind::NeedsReverify => "needs_reverify",
            QuestionKind::LogMatches => "log_matches",
            QuestionKind::Drift => "drift",
            QuestionKind::Stuck => "stuck",
            QuestionKind::Other => "other",
        }
    }
}

/// The shape of answer the caller wants back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerFormat {
    /// Yes / no plus the probability that the given value is right.
    #[default]
    YesNo,
    /// One of [`Question::candidates`] plus its probability.
    Choice,
    /// A score in `0.0..=1.0` plus a confidence.
    Score,
}

/// One question for a judge.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Question {
    /// Caller-side identifier (optional). Not part of the question hash, so
    /// the same question asked twice under different ids still compares equal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: QuestionKind,
    #[serde(default)]
    pub format: AnswerFormat,
    /// Short natural-language question, e.g. "Does the log show the app started?".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// Candidates for [`AnswerFormat::Choice`] (usually check ids).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    #[serde(default)]
    pub context: Context,
}

impl Question {
    pub fn new(kind: QuestionKind, prompt: impl Into<String>) -> Self {
        Question {
            kind,
            prompt: prompt.into(),
            ..Default::default()
        }
    }

    pub fn with_format(mut self, format: AnswerFormat) -> Self {
        self.format = format;
        self
    }

    pub fn with_candidates<I, S>(mut self, candidates: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.candidates = candidates.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_context(mut self, context: Context) -> Self {
        self.context = context;
        self
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }
}

/// Everything the caller knows that may help answer the question.
/// Every field is optional; judges use what is there.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Context {
    /// The check this question is about (Daihon check id, e.g. `"s1-c2"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_title: Option<String>,
    /// Expected result, for [`QuestionKind::LogMatches`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<Expectation>,
    /// Log / output to judge (already trimmed by the caller if huge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Exit code of the run that produced `log`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Files changed since the check last passed (repo-relative, `/`-separated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    /// Checks with the paths they depend on (for re-verify selection and drift).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckRef>,
    /// Recent attempts, oldest first (for stuck detection).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
    /// Seconds since the last observed progress (for stuck detection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs_since_progress: Option<u64>,
    /// Free-form extra data, passed through untouched to external judges.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

/// Expected result of a check run, as written in the scenario.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Expectation {
    /// Human description of the expected result (passed to model judges).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Phrases that must all appear in the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contains: Vec<String>,
    /// Phrases that must not appear in the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_contains: Vec<String>,
    /// Regular expressions that must all match somewhere in the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regex: Vec<String>,
    /// Expected exit code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Compare `contains` / `not_contains` case-insensitively.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore_case: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A check and the paths it depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CheckRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Path patterns: a file (`src/a.rs`), a directory prefix (`src/ui` or
    /// `src/ui/`), or a glob (`src/**/*.ts`, `*.toml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_paths: Vec<String>,
}

/// One past attempt of the work being watched.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Attempt {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// The main error message of the attempt, if it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether the attempt made observable progress (new passing check,
    /// meaningful diff, ...). `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progressed: Option<bool>,
}

/// A judge's answer.
///
/// `probability` is always the probability that **the given value** is right
/// (`0.0..=1.0`). For yes/no, `p_yes()` converts it to P(yes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    YesNo { value: bool, probability: f64 },
    Choice { value: String, probability: f64 },
    Score { value: f64, probability: f64 },
    /// The judge does not know. The policy hands these to the strong model.
    Unknown,
}

impl Answer {
    pub fn yes(probability: f64) -> Self {
        Answer::YesNo {
            value: true,
            probability,
        }
    }

    pub fn no(probability: f64) -> Self {
        Answer::YesNo {
            value: false,
            probability,
        }
    }

    pub fn choice(value: impl Into<String>, probability: f64) -> Self {
        Answer::Choice {
            value: value.into(),
            probability,
        }
    }

    pub fn score(value: f64, probability: f64) -> Self {
        Answer::Score { value, probability }
    }

    /// Confidence in the given value; `None` for [`Answer::Unknown`] or a
    /// probability that is not a finite number.
    pub fn probability(&self) -> Option<f64> {
        let p = match self {
            Answer::YesNo { probability, .. }
            | Answer::Choice { probability, .. }
            | Answer::Score { probability, .. } => *probability,
            Answer::Unknown => return None,
        };
        p.is_finite().then(|| p.clamp(0.0, 1.0))
    }

    /// P(yes) for a yes/no answer.
    pub fn p_yes(&self) -> Option<f64> {
        match self {
            Answer::YesNo { value, .. } => {
                let p = self.probability()?;
                Some(if *value { p } else { 1.0 - p })
            }
            _ => None,
        }
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Answer::Unknown)
    }

    /// The format of this answer (`None` for unknown).
    pub fn format(&self) -> Option<AnswerFormat> {
        match self {
            Answer::YesNo { .. } => Some(AnswerFormat::YesNo),
            Answer::Choice { .. } => Some(AnswerFormat::Choice),
            Answer::Score { .. } => Some(AnswerFormat::Score),
            Answer::Unknown => None,
        }
    }
}

/// A judge's answer plus who answered and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub answer: Answer,
    /// One short sentence explaining the answer.
    #[serde(default)]
    pub rationale: String,
    /// Name of the judge that answered (`heuristic`, `off`, a command name, ...).
    pub judge: String,
    /// Model reported by an external judge, if any (e.g. which local model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Verdict {
    pub fn new(judge: impl Into<String>, answer: Answer, rationale: impl Into<String>) -> Self {
        Verdict {
            answer,
            rationale: rationale.into(),
            judge: judge.into(),
            model: None,
        }
    }

    pub fn unknown(judge: impl Into<String>, rationale: impl Into<String>) -> Self {
        Verdict::new(judge, Answer::Unknown, rationale)
    }
}

/// Stable 64-bit FNV-1a hash of a question, ignoring [`Question::id`].
/// Returned as 16 lowercase hex digits. Used to line up the same question
/// across different judges' logs.
pub fn question_hash(q: &Question) -> String {
    #[derive(Serialize)]
    struct View<'a> {
        kind: QuestionKind,
        format: AnswerFormat,
        prompt: &'a str,
        candidates: &'a [String],
        context: &'a Context,
    }
    let view = View {
        kind: q.kind,
        format: q.format,
        prompt: &q.prompt,
        candidates: &q.candidates,
        context: &q.context,
    };
    // serde_json::Map is a BTreeMap without the `preserve_order` feature, and
    // struct fields serialize in declaration order, so this is deterministic.
    let bytes = serde_json::to_vec(&view).unwrap_or_default();
    format!("{:016x}", fnv1a64(&bytes))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_json_shape() {
        let a = Answer::yes(0.9);
        let j = serde_json::to_value(&a).unwrap();
        assert_eq!(
            j,
            serde_json::json!({"type": "yes_no", "value": true, "probability": 0.9})
        );
        let u: Answer = serde_json::from_str(r#"{"type":"unknown"}"#).unwrap();
        assert!(u.is_unknown());
        let c: Answer =
            serde_json::from_str(r#"{"type":"choice","value":"s1-c1","probability":0.7}"#).unwrap();
        assert_eq!(c, Answer::choice("s1-c1", 0.7));
    }

    #[test]
    fn p_yes_and_probability() {
        assert_eq!(Answer::no(0.8).p_yes().map(|p| (p * 100.0).round()), Some(20.0));
        assert_eq!(Answer::yes(1.5).probability(), Some(1.0));
        assert_eq!(Answer::yes(f64::NAN).probability(), None);
        assert_eq!(Answer::Unknown.probability(), None);
        assert_eq!(Answer::score(0.3, 0.6).p_yes(), None);
    }

    #[test]
    fn hash_ignores_id_but_not_content() {
        let q = Question::new(QuestionKind::LogMatches, "started?");
        let h1 = question_hash(&q);
        let h2 = question_hash(&q.clone().with_id("abc"));
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
        let mut q3 = q.clone();
        q3.context.log = Some("x".into());
        assert_ne!(h1, question_hash(&q3));
    }

    #[test]
    fn question_roundtrip_minimal_json() {
        let q: Question = serde_json::from_str(r#"{"kind":"stuck"}"#).unwrap();
        assert_eq!(q.kind, QuestionKind::Stuck);
        assert_eq!(q.format, AnswerFormat::YesNo);
        let back = serde_json::to_value(&q).unwrap();
        assert_eq!(back["kind"], "stuck");
    }
}
