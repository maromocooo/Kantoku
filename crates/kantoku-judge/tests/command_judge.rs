//! CommandJudge against small shell scripts (no models, no network).
#![cfg(unix)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kantoku_judge::*;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Run fixtures through `sh` so the executable bit does not matter.
fn judge(script: &str) -> CommandJudge {
    CommandJudge::new("sh", [fixture(script)])
        .with_name("fixture")
        .with_timeout(Duration::from_secs(5))
}

fn log_question() -> Question {
    Question::new(QuestionKind::LogMatches, "did it start?").with_context(Context {
        log: Some("started".into()),
        ..Default::default()
    })
}

#[test]
fn normal_answer_is_parsed() {
    let v = judge("judge_ok.sh").judge(&log_question()).unwrap();
    assert_eq!(v.answer, Answer::yes(0.87));
    assert_eq!(v.judge, "fixture");
    assert_eq!(v.model.as_deref(), Some("fixture-model"));
    assert_eq!(v.rationale, "fixture");

    // The script really reads the question from stdin.
    let v = judge("judge_ok.sh")
        .judge(&Question::new(QuestionKind::Stuck, "stuck?"))
        .unwrap();
    assert_eq!(v.answer, Answer::no(0.87));
}

#[test]
fn timeout_kills_the_command() {
    let j = judge("judge_slow.sh").with_timeout(Duration::from_millis(300));
    let start = Instant::now();
    let err = j.judge(&log_question()).unwrap_err();
    assert!(matches!(err, JudgeError::Timeout(_)), "{err:?}");
    assert!(start.elapsed() < Duration::from_secs(3), "took {:?}", start.elapsed());
    // Callers that want an answer get unknown (= escalate), never a promotion.
    let v = judge_or_unknown(&j, &log_question());
    assert!(v.answer.is_unknown());
    let d = decide(QuestionKind::LogMatches, &v.answer, ScriptResult::Absent, &Thresholds::default());
    assert_eq!(d.action, Action::Escalate);
}

#[test]
fn broken_json_is_an_error() {
    let err = judge("judge_broken.sh").judge(&log_question()).unwrap_err();
    assert!(matches!(err, JudgeError::InvalidResponse(_)), "{err:?}");
}

#[test]
fn out_of_range_probability_is_an_error() {
    let err = judge("judge_bad_prob.sh").judge(&log_question()).unwrap_err();
    assert!(matches!(err, JudgeError::InvalidResponse(_)), "{err:?}");
}

#[test]
fn non_zero_exit_reports_stderr() {
    let err = judge("judge_fail.sh").judge(&log_question()).unwrap_err();
    match err {
        JudgeError::CommandFailed { stderr, .. } => assert!(stderr.contains("model not found")),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn missing_program_is_a_spawn_error() {
    let err = CommandJudge::new("/nonexistent/judge-binary", Vec::<String>::new())
        .judge(&log_question())
        .unwrap_err();
    assert!(matches!(err, JudgeError::Spawn { .. }), "{err:?}");
}

#[test]
fn configured_command_judge_logs_to_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = JudgeConfig::default();
    cfg.apply_use(&format!("cmd:sh '{}'", fixture("judge_ok.sh"))).unwrap();
    cfg.resolve_paths(dir.path());
    let j = build_judge(&cfg).unwrap();
    assert_eq!(j.name(), "cmd:sh");
    j.judge(&log_question()).unwrap();

    let recs = read_log(&dir.path().join(DEFAULT_LOG_PATH)).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].judge, "cmd:sh");
    assert_eq!(recs[0].model.as_deref(), Some("fixture-model"));
    assert_eq!(recs[0].question_hash, question_hash(&log_question()));
}
