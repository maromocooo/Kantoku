//! Judge log: one JSON line per judgement, appended as judgements happen.
//!
//! Records carry the question's hash so the same question can be lined up
//! across judges (see [`crate::compare`]), and a `truth` field that can be
//! filled in later (by the strong model or a person) with
//! [`JudgeLog::set_truth`].

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{question_hash, Answer, AnswerFormat, Judge, JudgeError, Question, QuestionKind, Verdict};

const SUMMARY_CHARS: usize = 120;

/// One judgement in the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeRecord {
    pub ts: DateTime<Utc>,
    /// [`question_hash`] of the question (ignores the question id).
    pub question_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    pub kind: QuestionKind,
    #[serde(default)]
    pub format: AnswerFormat,
    /// Short human summary of the question (kind, check id, prompt).
    pub summary: String,
    pub judge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub answer: Answer,
    #[serde(default)]
    pub rationale: String,
    pub elapsed_ms: u64,
    /// Set when the judge failed; `answer` is then `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The correct answer, filled in later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth: Option<Truth>,
}

/// The correct answer for a question, added after the fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Truth {
    /// `true`/`false` for yes/no, a candidate for choice, a number for score.
    pub value: TruthValue,
    /// Who decided it (`strong-model`, `human`, `script`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TruthValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

impl Truth {
    pub fn new(value: TruthValue) -> Self {
        Truth {
            value,
            by: None,
            note: None,
        }
    }

    pub fn by(mut self, who: impl Into<String>) -> Self {
        self.by = Some(who.into());
        self
    }
}

/// Score answers within this distance count as agreeing / correct.
pub const SCORE_TOLERANCE: f64 = 0.1;

/// Is `answer` right according to `truth`? Unknown is never right.
pub fn is_correct(answer: &Answer, truth: &TruthValue) -> bool {
    match (answer, truth) {
        (Answer::YesNo { value, .. }, TruthValue::Bool(t)) => value == t,
        (Answer::Choice { value, .. }, TruthValue::Text(t)) => value == t,
        (Answer::Score { value, .. }, TruthValue::Number(t)) => (value - t).abs() <= SCORE_TOLERANCE,
        _ => false,
    }
}

impl JudgeRecord {
    fn base(q: &Question, judge: &str, elapsed_ms: u64) -> Self {
        JudgeRecord {
            ts: Utc::now(),
            question_hash: question_hash(q),
            question_id: q.id.clone(),
            kind: q.kind,
            format: q.format,
            summary: summarize_question(q),
            judge: judge.to_string(),
            model: None,
            answer: Answer::Unknown,
            rationale: String::new(),
            elapsed_ms,
            error: None,
            truth: None,
        }
    }

    pub fn from_verdict(q: &Question, v: &Verdict, elapsed_ms: u64) -> Self {
        JudgeRecord {
            model: v.model.clone(),
            answer: v.answer.clone(),
            rationale: v.rationale.clone(),
            ..Self::base(q, &v.judge, elapsed_ms)
        }
    }

    pub fn from_error(q: &Question, judge: &str, err: &JudgeError, elapsed_ms: u64) -> Self {
        JudgeRecord {
            error: Some(err.to_string()),
            ..Self::base(q, judge, elapsed_ms)
        }
    }
}

/// `"<kind> [<check id>] <prompt>"`, cut to 120 characters.
pub fn summarize_question(q: &Question) -> String {
    let mut s = q.kind.as_str().to_string();
    if let Some(id) = &q.context.check_id {
        s.push_str(&format!(" [{id}]"));
    }
    if !q.prompt.is_empty() {
        s.push(' ');
        s.push_str(&q.prompt);
    }
    if s.chars().count() > SUMMARY_CHARS {
        s = s.chars().take(SUMMARY_CHARS).collect::<String>() + "…";
    }
    s
}

/// A JSONL judge log file.
#[derive(Debug)]
pub struct JudgeLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl JudgeLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        JudgeLog {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one record (creates the file and its directories).
    pub fn append(&self, rec: &JudgeRecord) -> Result<(), JudgeError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut line = serde_json::to_vec(rec)?;
        line.push(b'\n');
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        f.write_all(&line)?;
        Ok(())
    }

    /// Read every record. See [`read_log`].
    pub fn read(&self) -> Result<Vec<JudgeRecord>, JudgeError> {
        read_log(&self.path)
    }

    /// Fill in `truth` on every record of `question_hash` (all judges).
    /// Rewrites the file atomically (temp file + rename). Returns how many
    /// records were updated. Lines that do not parse are kept as they are.
    pub fn set_truth(&self, question_hash: &str, truth: &Truth) -> Result<usize, JudgeError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut out = String::with_capacity(text.len() + 64);
        let mut updated = 0;
        for line in text.lines() {
            match serde_json::from_str::<JudgeRecord>(line) {
                Ok(mut rec) if rec.question_hash == question_hash => {
                    rec.truth = Some(truth.clone());
                    out.push_str(&serde_json::to_string(&rec)?);
                    updated += 1;
                }
                _ => out.push_str(line),
            }
            out.push('\n');
        }
        if updated > 0 {
            let tmp = self.path.with_extension("jsonl.tmp");
            fs::write(&tmp, out)?;
            fs::rename(&tmp, &self.path)?;
        }
        Ok(updated)
    }
}

/// Read a JSONL judge log. A missing file is an empty log; lines that do not
/// parse (e.g. a line cut short by a crash) are skipped.
pub fn read_log(path: &Path) -> Result<Vec<JudgeRecord>, JudgeError> {
    let f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for line in BufReader::new(f).lines() {
        let line = line?;
        if let Ok(rec) = serde_json::from_str::<JudgeRecord>(&line) {
            out.push(rec);
        }
    }
    Ok(out)
}

/// Wraps a judge and logs every judgement (including failures).
/// Log write failures never fail the judgement itself.
pub struct LoggedJudge<J: Judge> {
    inner: J,
    log: JudgeLog,
}

impl<J: Judge> LoggedJudge<J> {
    pub fn new(inner: J, log: JudgeLog) -> Self {
        LoggedJudge { inner, log }
    }

    pub fn log(&self) -> &JudgeLog {
        &self.log
    }
}

impl<J: Judge> Judge for LoggedJudge<J> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        let start = Instant::now();
        let result = self.inner.judge(q);
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let rec = match &result {
            Ok(v) => JudgeRecord::from_verdict(q, v, ms),
            Err(e) => JudgeRecord::from_error(q, self.inner.name(), e, ms),
        };
        let _ = self.log.append(&rec);
        result
    }
}

/// Per-judge numbers for `kantoku judge log`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JudgeStats {
    pub total: usize,
    pub unknown: usize,
    pub errors: usize,
    pub mean_elapsed_ms: f64,
    /// Records with a `truth`.
    pub labeled: usize,
    pub correct: usize,
    /// `correct / labeled` (unknown counts as wrong); `None` if nothing is labeled.
    pub accuracy: Option<f64>,
    pub by_kind: BTreeMap<String, usize>,
}

/// Summary of a whole log, per judge name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LogSummary {
    pub total: usize,
    pub by_judge: BTreeMap<String, JudgeStats>,
}

pub fn summarize(records: &[JudgeRecord]) -> LogSummary {
    let mut s = LogSummary {
        total: records.len(),
        ..Default::default()
    };
    for r in records {
        let st = s.by_judge.entry(r.judge.clone()).or_default();
        st.total += 1;
        st.unknown += usize::from(r.answer.is_unknown());
        st.errors += usize::from(r.error.is_some());
        st.mean_elapsed_ms += r.elapsed_ms as f64;
        if let Some(t) = &r.truth {
            st.labeled += 1;
            st.correct += usize::from(is_correct(&r.answer, &t.value));
        }
        *st.by_kind.entry(r.kind.as_str().to_string()).or_default() += 1;
    }
    for st in s.by_judge.values_mut() {
        st.mean_elapsed_ms /= st.total as f64;
        st.accuracy = (st.labeled > 0).then(|| st.correct as f64 / st.labeled as f64);
    }
    s
}

impl LogSummary {
    /// Plain-text rendering, one line per judge.
    pub fn to_text(&self) -> String {
        let mut out = format!("{} judgement(s)\n", self.total);
        for (name, st) in &self.by_judge {
            out.push_str(&format!(
                "{name}: {} total, {} unknown, {} error(s), mean {:.0} ms, accuracy {}\n",
                st.total,
                st.unknown,
                st.errors,
                st.mean_elapsed_ms,
                match st.accuracy {
                    Some(a) => format!("{:.0}% of {} labeled", a * 100.0, st.labeled),
                    None => "n/a (no labels)".into(),
                }
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MockJudge, OffJudge};

    #[test]
    fn logged_judge_appends_and_truth_can_be_added() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/log.jsonl");
        let j = LoggedJudge::new(
            MockJudge::new([Answer::yes(0.9)]),
            JudgeLog::new(&path),
        );
        let q = Question::new(QuestionKind::LogMatches, "started?").with_id("q1");
        j.judge(&q).unwrap();
        j.inner.push_error("broken");
        assert!(j.judge(&q).is_err());

        let recs = read_log(&path).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].answer, Answer::yes(0.9));
        assert_eq!(recs[0].question_id.as_deref(), Some("q1"));
        assert_eq!(recs[0].summary, "log_matches started?");
        assert!(recs[1].answer.is_unknown());
        assert!(recs[1].error.as_deref().unwrap().contains("broken"));

        let n = j
            .log()
            .set_truth(&question_hash(&q), &Truth::new(TruthValue::Bool(true)).by("human"))
            .unwrap();
        assert_eq!(n, 2);
        let recs = j.log().read().unwrap();
        assert!(recs.iter().all(|r| r.truth.as_ref().unwrap().by.as_deref() == Some("human")));

        let s = summarize(&recs);
        let st = &s.by_judge["mock"];
        assert_eq!((st.total, st.unknown, st.errors, st.labeled, st.correct), (2, 1, 1, 2, 1));
        assert_eq!(st.accuracy, Some(0.5));
        assert!(s.to_text().contains("mock: 2 total"));
    }

    #[test]
    fn read_skips_bad_lines_and_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        assert!(read_log(&path).unwrap().is_empty());
        let log = JudgeLog::new(&path);
        let q = Question::new(QuestionKind::Stuck, "");
        log.append(&JudgeRecord::from_verdict(&q, &OffJudge.judge(&q).unwrap(), 1)).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"truncated\n")
            .unwrap();
        assert_eq!(read_log(&path).unwrap().len(), 1);
        assert_eq!(log.set_truth("nohash", &Truth::new(TruthValue::Bool(false))).unwrap(), 0);
    }

    #[test]
    fn truth_values_json_and_correctness() {
        let t: TruthValue = serde_json::from_str("true").unwrap();
        assert_eq!(t, TruthValue::Bool(true));
        let t: TruthValue = serde_json::from_str("\"s1-c2\"").unwrap();
        assert!(is_correct(&Answer::choice("s1-c2", 0.4), &t));
        assert!(is_correct(&Answer::score(0.75, 0.4), &TruthValue::Number(0.8)));
        assert!(!is_correct(&Answer::score(0.6, 0.4), &TruthValue::Number(0.8)));
        assert!(!is_correct(&Answer::Unknown, &TruthValue::Bool(true)));
    }
}
