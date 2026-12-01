//! Kantoku judge layer (tier 2 of the watcher, design memo 5.4).
//!
//! A judge only *judges*: it answers yes/no, a choice, or a score with a
//! probability. It never runs steps. The [`policy`] module turns an answer
//! into an action (revert to pending / promote / escalate / keep).
//!
//! Work in progress: `CommandJudge`, the judge log, log comparison, and the
//! config / builder are not written yet.

mod error;
pub mod heuristic;
mod mock;
pub mod policy;
mod types;

pub use error::JudgeError;
pub use heuristic::{HeuristicConfig, HeuristicJudge};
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

/// Ask `judge`; turn any error into an [`Answer::Unknown`] verdict so the
/// policy escalates it instead of acting on it.
pub fn judge_or_unknown(judge: &dyn Judge, q: &Question) -> Verdict {
    judge
        .judge(q)
        .unwrap_or_else(|e| Verdict::unknown(judge.name(), format!("judge error: {e}")))
}
