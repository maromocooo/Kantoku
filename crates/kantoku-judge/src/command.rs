//! [`CommandJudge`]: ask an external command.
//!
//! The command gets one JSON request on stdin and must print one JSON
//! response on stdout, then exit 0. This is the slot for a local judge model
//! or a future Jev wrapper, without changing Kantoku's code.
//!
//! Request (one line, then stdin is closed):
//! `{"protocol":"kantoku-judge/1","question":{...Question...}}`
//!
//! Response: `{"answer":{...Answer...},"rationale":"...","model":"..."}`;
//! `rationale` and `model` are optional. If stdout has several lines and the
//! whole text is not JSON, the last non-empty line is tried.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{Answer, AnswerFormat, Judge, JudgeError, Question, Verdict};

/// Protocol id sent in every request.
pub const PROTOCOL: &str = "kantoku-judge/1";

/// Default timeout for one judgement.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_STDERR: usize = 500;

#[derive(Serialize)]
struct Request<'a> {
    protocol: &'static str,
    question: &'a Question,
}

/// What the command must print on stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResponse {
    pub answer: Answer,
    #[serde(default)]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Runs an external command per question. See the module docs.
#[derive(Debug, Clone)]
pub struct CommandJudge {
    name: String,
    program: String,
    args: Vec<String>,
    timeout: Duration,
    cwd: Option<PathBuf>,
}

impl CommandJudge {
    /// Name defaults to `cmd:<program file name>`; set a clearer one with
    /// [`CommandJudge::with_name`] when comparing judges.
    pub fn new<I, S>(program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let program = program.into();
        let base = program.rsplit('/').next().unwrap_or(&program).to_string();
        CommandJudge {
            name: format!("cmd:{base}"),
            program,
            args: args.into_iter().map(Into::into).collect(),
            timeout: DEFAULT_TIMEOUT,
            cwd: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn run(&self, input: Vec<u8>) -> Result<Vec<u8>, JudgeError> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|source| JudgeError::Spawn {
            program: self.program.clone(),
            source,
        })?;
        let deadline = Instant::now() + self.timeout;

        // Feed stdin, drain stdout and stderr on their own threads so a chatty
        // or non-reading child cannot deadlock us. Write errors (e.g. the
        // child exited without reading) are ignored.
        if let Some(mut stdin) = child.stdin.take() {
            thread::spawn(move || {
                let _ = stdin.write_all(&input);
                let _ = stdin.write_all(b"\n");
            });
        }
        let (out_tx, out_rx) = mpsc::channel();
        if let Some(mut stdout) = child.stdout.take() {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stdout.read_to_end(&mut buf);
                let _ = out_tx.send(buf);
            });
        }
        let (err_tx, err_rx) = mpsc::channel();
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stderr.read_to_end(&mut buf);
                let _ = err_tx.send(buf);
            });
        }

        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(JudgeError::Timeout(self.timeout));
            }
            thread::sleep(Duration::from_millis(5));
        };

        // The child has exited; its output should be complete very soon. A
        // grandchild still holding the pipe open counts as a timeout.
        let grace = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(200));
        if !status.success() {
            let stderr = err_rx.recv_timeout(grace).unwrap_or_default();
            let text = String::from_utf8_lossy(&stderr);
            let text: String = text.trim().chars().take(MAX_STDERR).collect();
            return Err(JudgeError::CommandFailed {
                status: status.to_string(),
                stderr: text,
            });
        }
        out_rx
            .recv_timeout(grace)
            .map_err(|_| JudgeError::Timeout(self.timeout))
    }
}

/// Parse the command's stdout into a response.
pub fn parse_response(stdout: &str) -> Result<CommandResponse, JudgeError> {
    let text = stdout.trim();
    if text.is_empty() {
        return Err(JudgeError::InvalidResponse("empty stdout".into()));
    }
    match serde_json::from_str::<CommandResponse>(text) {
        Ok(r) => Ok(r),
        Err(first) => {
            let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
            if last.len() < text.len() {
                if let Ok(r) = serde_json::from_str::<CommandResponse>(last.trim()) {
                    return Ok(r);
                }
            }
            Err(JudgeError::InvalidResponse(format!(
                "{first}; stdout starts with: {}",
                text.chars().take(80).collect::<String>()
            )))
        }
    }
}

/// Check an answer against the question: matching format, probabilities and
/// scores within `0.0..=1.0`, and a choice taken from the candidates.
/// [`Answer::Unknown`] is always valid.
pub fn validate_answer(q: &Question, answer: &Answer) -> Result<(), JudgeError> {
    let bad = |m: String| Err(JudgeError::InvalidResponse(m));
    let Some(format) = answer.format() else {
        return Ok(());
    };
    if format != q.format {
        return bad(format!("expected a {:?} answer, got {format:?}", q.format));
    }
    let p = match answer {
        Answer::YesNo { probability, .. }
        | Answer::Choice { probability, .. }
        | Answer::Score { probability, .. } => *probability,
        Answer::Unknown => return Ok(()),
    };
    if !(0.0..=1.0).contains(&p) {
        return bad(format!("probability {p} is outside 0..=1"));
    }
    match answer {
        Answer::Score { value, .. } if !(0.0..=1.0).contains(value) => {
            bad(format!("score {value} is outside 0..=1"))
        }
        Answer::Choice { value, .. }
            if q.format == AnswerFormat::Choice
                && !q.candidates.is_empty()
                && !q.candidates.contains(value) =>
        {
            bad(format!("choice {value:?} is not one of the candidates"))
        }
        _ => Ok(()),
    }
}

impl Judge for CommandJudge {
    fn name(&self) -> &str {
        &self.name
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        let input = serde_json::to_vec(&Request {
            protocol: PROTOCOL,
            question: q,
        })?;
        let out = self.run(input)?;
        let resp = parse_response(&String::from_utf8_lossy(&out))?;
        validate_answer(q, &resp.answer)?;
        Ok(Verdict {
            answer: resp.answer,
            rationale: resp.rationale,
            judge: self.name.clone(),
            model: resp.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuestionKind;

    #[test]
    fn parse_whole_or_last_line() {
        let r = parse_response(r#"{"answer":{"type":"unknown"}}"#).unwrap();
        assert!(r.answer.is_unknown());
        let r = parse_response("loading model...\n{\"answer\":{\"type\":\"yes_no\",\"value\":true,\"probability\":0.8},\"model\":\"m\"}\n").unwrap();
        assert_eq!(r.answer, Answer::yes(0.8));
        assert_eq!(r.model.as_deref(), Some("m"));
        assert!(parse_response("").is_err());
        assert!(parse_response("nope").is_err());
    }

    #[test]
    fn validation() {
        let q = Question::new(QuestionKind::NeedsReverify, "")
            .with_format(AnswerFormat::Choice)
            .with_candidates(["a", "b"]);
        assert!(validate_answer(&q, &Answer::choice("a", 0.5)).is_ok());
        assert!(validate_answer(&q, &Answer::choice("z", 0.5)).is_err());
        assert!(validate_answer(&q, &Answer::choice("a", 1.01)).is_err());
        assert!(validate_answer(&q, &Answer::yes(0.5)).is_err());
        assert!(validate_answer(&q, &Answer::Unknown).is_ok());
        let s = Question::new(QuestionKind::LogMatches, "").with_format(AnswerFormat::Score);
        assert!(validate_answer(&s, &Answer::score(1.0, 0.0)).is_ok());
        assert!(validate_answer(&s, &Answer::score(1.5, 0.5)).is_err());
        assert!(validate_answer(&s, &Answer::score(0.5, f64::NAN)).is_err());
    }

    #[test]
    fn default_name() {
        assert_eq!(CommandJudge::new("/opt/x/local-judge", ["-v"]).name(), "cmd:local-judge");
    }
}
