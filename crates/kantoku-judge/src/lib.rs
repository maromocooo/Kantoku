//! Kantoku judge layer (tier 2 of the watcher, design memo 5.4).
//!
//! A judge only *judges*: it answers yes/no, a choice, or a score with a
//! probability. It never runs steps. The [`policy`] module turns an answer
//! into an action (revert to pending / promote / escalate / keep).
//!
//! ```
//! use kantoku_judge::*;
//!
//! let cfg = JudgeConfig::from_toml_str("kind = \"heuristic\"\nlog_path = \"\"").unwrap();
//! let judge = build_judge(&cfg).unwrap();
//! let q = Question::new(QuestionKind::LogMatches, "did the server start?").with_context(Context {
//!     expected: Some(Expectation { contains: vec!["listening".into()], exit_code: Some(0), ..Default::default() }),
//!     log: Some("listening on :8080".into()),
//!     exit_code: Some(0),
//!     ..Default::default()
//! });
//! let verdict = judge_or_unknown(judge.as_ref(), &q);
//! let d = decide(q.kind, &verdict.answer, ScriptResult::Absent, &cfg.thresholds);
//! // The heuristic judge alone (p <= 0.9) never promotes without a script.
//! assert_eq!(d.action, Action::Keep);
//! let d = decide(q.kind, &verdict.answer, ScriptResult::Passed, &cfg.thresholds);
//! assert_eq!(d.action, Action::PromoteToPassed);
//! ```

mod command;
pub mod compare;
mod config;
mod error;
pub mod heuristic;
pub mod log;
mod mock;
pub mod policy;
mod types;

pub use command::{parse_response, validate_answer, CommandJudge, CommandResponse, DEFAULT_TIMEOUT, PROTOCOL};
pub use compare::{answers_agree, compare_judges, compare_logs, Comparison, Disagreement, KindAgreement};
pub use config::{
    build_judge, split_command_line, CommandConfig, JudgeConfig, JudgeKind, ShadowJudge, DEFAULT_CONFIG_PATH,
    DEFAULT_LOG_PATH,
};
pub use error::JudgeError;
pub use heuristic::{HeuristicConfig, HeuristicJudge};
pub use log::{read_log, summarize, JudgeLog, JudgeRecord, JudgeStats, LogSummary, LoggedJudge, Truth, TruthValue};
pub use mock::{MockJudge, OffJudge};
pub use policy::{decide, Action, Decision, ScriptResult, Thresholds};
pub use types::{
    question_hash, Answer, AnswerFormat, Attempt, CheckRef, Context, Expectation, Question,
    QuestionKind, Verdict,
};

/// A judge. Implementations must be cheap to share across threads.
pub trait Judge: Send + Sync {
    /// Name recorded in verdicts and logs (`heuristic`, `off`, ...).
    fn name(&self) -> &str;

    /// Answer one question.
    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError>;
}

impl<J: Judge + ?Sized> Judge for Box<J> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        (**self).judge(q)
    }
}

/// Ask `judge`; turn any error into an [`Answer::Unknown`] verdict so the
/// policy escalates it instead of acting on it.
pub fn judge_or_unknown(judge: &dyn Judge, q: &Question) -> Verdict {
    judge
        .judge(q)
        .unwrap_or_else(|e| Verdict::unknown(judge.name(), format!("judge error: {e}")))
}
