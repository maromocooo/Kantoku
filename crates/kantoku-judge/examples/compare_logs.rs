//! Compare two judge logs by question hash.
//!
//! ```sh
//! # two log files (one per judge)
//! cargo run --example compare_logs -- jev.jsonl local.jsonl
//! # one log with two judges in it (e.g. primary + shadow)
//! cargo run --example compare_logs -- log.jsonl --judges heuristic cmd:local-judge
//! # no arguments: a self-contained demo with the heuristic judge and a mock "jev"
//! cargo run --example compare_logs
//! ```

use std::path::Path;

use kantoku_judge::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let comparison = match args.as_slice() {
        [log, flag, a, b] if flag == "--judges" => compare_judges(&read_log(Path::new(log))?, a, b),
        [a, b] => compare_logs(&read_log(Path::new(a))?, &read_log(Path::new(b))?),
        [] => demo()?,
        _ => {
            eprintln!("usage: compare_logs A.jsonl B.jsonl | compare_logs LOG.jsonl --judges A B");
            std::process::exit(2);
        }
    };
    print!("{}", comparison.to_text());
    for d in comparison.disagreements.iter().take(10) {
        println!("  differs: {} ({:?} vs {:?})", d.summary, d.a, d.b);
    }
    Ok(())
}

/// Ask the heuristic judge and a mock stand-in for Jev the same questions,
/// log both, label one answer, and compare.
fn demo() -> Result<Comparison, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("kantoku-judge-demo-{}", std::process::id()));
    let (path_a, path_b) = (dir.join("heuristic.jsonl"), dir.join("jev.jsonl"));
    let local = LoggedJudge::new(HeuristicJudge::default(), JudgeLog::new(&path_a));
    let jev = LoggedJudge::new(
        MockJudge::new([Answer::yes(0.97), Answer::yes(0.8), Answer::no(0.9)]).named("jev-mock"),
        JudgeLog::new(&path_b),
    );

    let expect = |s: &str| Expectation {
        contains: vec![s.into()],
        exit_code: Some(0),
        ..Default::default()
    };
    let questions = [
        ("server starts", expect("listening"), "listening on :8080", 0),
        ("migration runs", expect("migrated"), "migrated 3 tables", 0),
        ("tests pass", expect("test result: ok"), "test result: FAILED", 101),
    ];
    for (prompt, exp, log, code) in questions {
        let q = Question::new(QuestionKind::LogMatches, prompt).with_context(Context {
            expected: Some(exp),
            log: Some(log.into()),
            exit_code: Some(code),
            ..Default::default()
        });
        let _ = local.judge(&q);
        let _ = jev.judge(&q);
        if prompt == "tests pass" {
            // Later, the strong model or a person records the right answer.
            local
                .log()
                .set_truth(&question_hash(&q), &Truth::new(TruthValue::Bool(false)).by("human"))?;
        }
    }
    let c = compare_logs(&read_log(&path_a)?, &read_log(&path_b)?);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(c)
}
