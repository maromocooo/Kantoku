use std::time::Duration;

/// Errors a judge (or its setup) can return.
///
/// A judge error is never a reason to promote anything: callers that just
/// want an answer should use [`crate::judge_or_unknown`], which turns errors
/// into [`crate::Answer::Unknown`] (= hand off to the strong model).
#[derive(Debug, thiserror::Error)]
pub enum JudgeError {
    #[error("failed to start judge command `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("judge command timed out after {0:?}")]
    Timeout(Duration),
    #[error("judge command exited with {status}: {stderr}")]
    CommandFailed { status: String, stderr: String },
    #[error("invalid judge response: {0}")]
    InvalidResponse(String),
    #[error("invalid judge config: {0}")]
    Config(String),
    #[error("judge I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("judge JSON error: {0}")]
    Json(#[from] serde_json::Error),
}
