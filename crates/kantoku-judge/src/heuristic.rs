//! [`HeuristicJudge`]: a model-free, local, deterministic judge.
//!
//! It answers what plain rules can answer and says so with a modest
//! probability; anything it is unsure about comes back as
//! [`Answer::Unknown`] or with a low probability, which the policy escalates
//! to the strong model. Its confidence is capped at [`MAX_CONFIDENCE`]
//! (0.9), below the default `promote_without_script` (0.95): on its own it
//! can revert checks but never promote one without a passing script.

use std::collections::HashMap;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::{Answer, AnswerFormat, Attempt, CheckRef, Judge, JudgeError, Question, QuestionKind, Verdict};

/// Highest probability the heuristic judge ever reports.
pub const MAX_CONFIDENCE: f64 = 0.9;

/// Log lines that usually mean something went wrong. Matched case-sensitively.
/// A marker is ignored when the expectation itself asks for it.
pub const ERROR_MARKERS: &[&str] = &[
    "panicked at",
    "Traceback (most recent call last)",
    "error:",
    "Error:",
    "ERROR",
    "FAILED",
    "Segmentation fault",
    "fatal:",
];

/// Tunables for [`HeuristicJudge`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HeuristicConfig {
    /// The same (normalized) error this many times in a row = stuck. Default 3.
    pub stuck_repeat: usize,
    /// This many attempts in a row with `progressed == Some(false)` = stuck. Default 3.
    pub no_progress_runs: usize,
    /// No progress for at least this many seconds = stuck. Default 1800.
    pub stall_secs: u64,
}

impl Default for HeuristicConfig {
    fn default() -> Self {
        HeuristicConfig {
            stuck_repeat: 3,
            no_progress_runs: 3,
            stall_secs: 1800,
        }
    }
}

/// Model-free judge. See the module docs.
#[derive(Debug, Clone, Default)]
pub struct HeuristicJudge {
    config: HeuristicConfig,
}

impl HeuristicJudge {
    pub fn new(config: HeuristicConfig) -> Self {
        HeuristicJudge { config }
    }

    fn verdict(&self, answer: Answer, rationale: impl Into<String>) -> Verdict {
        let answer = match answer {
            Answer::YesNo { value, probability } => Answer::YesNo {
                value,
                probability: probability.min(MAX_CONFIDENCE),
            },
            Answer::Choice { value, probability } => Answer::Choice {
                value,
                probability: probability.min(MAX_CONFIDENCE),
            },
            Answer::Score { value, probability } => Answer::Score {
                value,
                probability: probability.min(MAX_CONFIDENCE),
            },
            Answer::Unknown => Answer::Unknown,
        };
        Verdict::new("heuristic", answer, rationale)
    }

    fn unknown(&self, why: impl Into<String>) -> Verdict {
        Verdict::unknown("heuristic", why)
    }

    fn log_matches(&self, q: &Question) -> Verdict {
        if q.format == AnswerFormat::Choice {
            return self.unknown("log_matches does not support choice answers");
        }
        let Some(exp) = &q.context.expected else {
            return self.unknown("no expectation given");
        };
        let log = q.context.log.as_deref().unwrap_or("");
        let fold = |s: &str| {
            if exp.ignore_case {
                s.to_lowercase()
            } else {
                s.to_string()
            }
        };
        let hay = fold(log);

        let mut total = 0usize;
        let mut passed = 0usize;
        let mut failures: Vec<String> = Vec::new();
        let mut exit_mismatch = false;
        let mut text_criteria = 0usize;

        if let Some(want) = exp.exit_code {
            if let Some(got) = q.context.exit_code {
                total += 1;
                if got == want {
                    passed += 1;
                } else {
                    exit_mismatch = true;
                    failures.push(format!("exit code {got} (expected {want})"));
                }
            }
        }
        if q.context.log.is_some() {
            for phrase in &exp.contains {
                total += 1;
                text_criteria += 1;
                if hay.contains(&fold(phrase)) {
                    passed += 1;
                } else {
                    failures.push(format!("missing \"{}\"", short(phrase, 40)));
                }
            }
            for phrase in &exp.not_contains {
                total += 1;
                text_criteria += 1;
                if hay.contains(&fold(phrase)) {
                    failures.push(format!("unexpected \"{}\"", short(phrase, 40)));
                } else {
                    passed += 1;
                }
            }
            for pattern in &exp.regex {
                let re = match RegexBuilder::new(pattern)
                    .case_insensitive(exp.ignore_case)
                    .multi_line(true)
                    .build()
                {
                    Ok(re) => re,
                    Err(_) => {
                        return self.unknown(format!("invalid regex in expectation: {}", short(pattern, 40)))
                    }
                };
                total += 1;
                text_criteria += 1;
                if re.is_match(log) {
                    passed += 1;
                } else {
                    failures.push(format!("regex /{}/ did not match", short(pattern, 40)));
                }
            }
        }

        if total == 0 {
            return self.unknown("nothing in the expectation can be checked mechanically");
        }

        let fraction = passed as f64 / total as f64;
        if !failures.is_empty() {
            // A concrete, mechanical mismatch is strong evidence.
            let p = if exit_mismatch { MAX_CONFIDENCE } else { 0.85 };
            let why = format!("does not match: {}", failures.join("; "));
            return match q.format {
                AnswerFormat::Score => self.verdict(Answer::score(fraction, p), why),
                _ => self.verdict(Answer::no(p), why),
            };
        }

        // Everything listed passed. How sure are we that this means "matches"?
        let mut p: f64 = match (exp.exit_code.is_some() && q.context.exit_code.is_some(), text_criteria) {
            (true, n) if n > 0 => MAX_CONFIDENCE,
            (false, n) if n > 0 => 0.8,
            _ => 0.75, // only the exit code
        };
        let mut why = format!("all {total} expected criteria met");
        let markers: Vec<&str> = ERROR_MARKERS
            .iter()
            .copied()
            .filter(|m| log.contains(m))
            .filter(|m| !exp.contains.iter().any(|c| c.contains(m)))
            .collect();
        if !markers.is_empty() {
            p = 0.6;
            why.push_str(&format!(", but the log contains {}", markers.join(", ")));
        }
        match q.format {
            AnswerFormat::Score => self.verdict(Answer::score(1.0, p), why),
            _ => self.verdict(Answer::yes(p), why),
        }
    }

    fn needs_reverify(&self, q: &Question) -> Verdict {
        let changed = &q.context.changed_files;
        match q.format {
            AnswerFormat::Choice => {
                let candidates: Vec<&CheckRef> = if q.candidates.is_empty() {
                    q.context.checks.iter().collect()
                } else {
                    q.candidates
                        .iter()
                        .filter_map(|id| q.context.checks.iter().find(|c| &c.id == id))
                        .collect()
                };
                if candidates.is_empty() {
                    return self.unknown("no candidate checks with related paths");
                }
                if changed.is_empty() {
                    return self.unknown("no changed files to relate to checks");
                }
                let ranked = relevant_checks(changed, candidates.iter().copied());
                let Some((best, best_hits)) = ranked.first() else {
                    return self.unknown("no changed file touches any candidate check");
                };
                let total: usize = ranked.iter().map(|(_, n)| n).sum();
                let tie = ranked.get(1).is_some_and(|(_, n)| n == best_hits);
                // 0.5 .. 0.9 by share of the matching files; halved-ish on ties.
                let mut p = 0.5 + 0.4 * (*best_hits as f64 / total as f64);
                if tie {
                    p = p.min(0.5);
                }
                self.verdict(
                    Answer::choice(best.clone(), p),
                    format!(
                        "{best_hits} changed file(s) touch {best}{}",
                        if tie { " (tied with another check)" } else { "" }
                    ),
                )
            }
            AnswerFormat::Score => self.unknown("needs_reverify does not support score answers"),
            AnswerFormat::YesNo => {
                let Some(check) = q
                    .context
                    .check_id
                    .as_ref()
                    .and_then(|id| q.context.checks.iter().find(|c| &c.id == id))
                    .or_else(|| (q.context.checks.len() == 1).then(|| &q.context.checks[0]))
                else {
                    return self.unknown("the check and its related paths are not given");
                };
                if changed.is_empty() {
                    return self.verdict(Answer::no(0.8), "no files changed");
                }
                if check.related_paths.is_empty() {
                    // Unknown dependency: lean "yes" a little; reverting is cheap.
                    return self.verdict(
                        Answer::yes(0.5),
                        format!("{} has no related paths; files changed", check.id),
                    );
                }
                let hits: Vec<&String> = changed
                    .iter()
                    .filter(|f| check.related_paths.iter().any(|p| path_matches(p, f)))
                    .collect();
                if hits.is_empty() {
                    self.verdict(
                        Answer::no(0.75),
                        format!("none of {} changed file(s) relate to {}", changed.len(), check.id),
                    )
                } else {
                    self.verdict(
                        Answer::yes(MAX_CONFIDENCE),
                        format!("{} relates to {}", short(hits[0], 60), check.id),
                    )
                }
            }
        }
    }

    fn stuck(&self, q: &Question) -> Verdict {
        if q.format != AnswerFormat::YesNo {
            return self.unknown("stuck only supports yes/no answers");
        }
        let c = &self.config;
        let attempts = &q.context.attempts;

        if c.stuck_repeat >= 2 && attempts.len() >= c.stuck_repeat {
            let tail = &attempts[attempts.len() - c.stuck_repeat..];
            let errs: Vec<Option<String>> = tail
                .iter()
                .map(|a| a.error.as_deref().map(normalize_error))
                .collect();
            if let Some(Some(first)) = errs.first() {
                if !first.is_empty() && errs.iter().all(|e| e.as_deref() == Some(first.as_str())) {
                    return self.verdict(
                        Answer::yes(MAX_CONFIDENCE),
                        format!("same error {} times in a row", c.stuck_repeat),
                    );
                }
            }
        }
        if c.no_progress_runs >= 1 && attempts.len() >= c.no_progress_runs {
            let tail = &attempts[attempts.len() - c.no_progress_runs..];
            if tail.iter().all(|a| a.progressed == Some(false)) {
                return self.verdict(
                    Answer::yes(0.8),
                    format!("no progress in the last {} attempts", c.no_progress_runs),
                );
            }
        }
        if let Some(secs) = q.context.secs_since_progress {
            if secs >= c.stall_secs {
                return self.verdict(Answer::yes(0.75), format!("no progress for {secs}s"));
            }
        }
        match attempts.last() {
            Some(Attempt {
                progressed: Some(true),
                ..
            }) => self.verdict(Answer::no(0.8), "the latest attempt made progress"),
            _ if q.context.secs_since_progress.is_some_and(|s| s < c.stall_secs)
                && attempts.is_empty() =>
            {
                self.verdict(Answer::no(0.7), "recent progress")
            }
            _ if attempts.len() < 2 && q.context.secs_since_progress.is_none() => {
                self.unknown("not enough history")
            }
            _ => self.verdict(Answer::no(0.55), "no clear sign of being stuck"),
        }
    }

    fn drift(&self, q: &Question) -> Verdict {
        if q.format != AnswerFormat::YesNo {
            return self.unknown("drift only supports yes/no answers");
        }
        if q.context.log.as_deref().is_some_and(|l| l.contains("[DRIFT]")) {
            return self.verdict(Answer::yes(0.85), "the log contains a [DRIFT] warning");
        }
        let changed = &q.context.changed_files;
        let paths: Vec<&String> = q.context.checks.iter().flat_map(|c| &c.related_paths).collect();
        if changed.is_empty() {
            return self.unknown("no changed files");
        }
        if paths.is_empty() {
            return self.unknown("target checks have no related paths");
        }
        let unrelated: Vec<&String> = changed
            .iter()
            .filter(|f| !paths.iter().any(|p| path_matches(p, f)))
            .collect();
        let share = unrelated.len() as f64 / changed.len() as f64;
        if share == 0.0 {
            self.verdict(Answer::no(0.8), "every changed file relates to a target check")
        } else if share < 0.5 {
            self.verdict(
                Answer::no(0.7),
                format!("{} of {} changed file(s) unrelated", unrelated.len(), changed.len()),
            )
        } else if share < 0.8 {
            self.verdict(
                Answer::yes(0.55),
                format!("{} of {} changed file(s) unrelated", unrelated.len(), changed.len()),
            )
        } else {
            self.verdict(
                Answer::yes(0.65),
                format!(
                    "{} of {} changed file(s) unrelated to the target checks (e.g. {})",
                    unrelated.len(),
                    changed.len(),
                    short(unrelated[0], 60)
                ),
            )
        }
    }
}

impl Judge for HeuristicJudge {
    fn name(&self) -> &str {
        "heuristic"
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        Ok(match q.kind {
            QuestionKind::LogMatches => self.log_matches(q),
            QuestionKind::NeedsReverify => self.needs_reverify(q),
            QuestionKind::Stuck => self.stuck(q),
            QuestionKind::Drift => self.drift(q),
            QuestionKind::Other => self.unknown("the heuristic judge only answers built-in kinds"),
        })
    }
}

/// Rank checks by how many changed files fall under their related paths.
/// Only checks with at least one hit are returned, most hits first (ties keep
/// the input order).
pub fn relevant_checks<'a, I>(changed_files: &[String], checks: I) -> Vec<(String, usize)>
where
    I: IntoIterator<Item = &'a CheckRef>,
{
    let mut out: Vec<(String, usize)> = checks
        .into_iter()
        .map(|c| {
            let hits = changed_files
                .iter()
                .filter(|f| c.related_paths.iter().any(|p| path_matches(p, f)))
                .count();
            (c.id.clone(), hits)
        })
        .filter(|(_, n)| *n > 0)
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1)); // stable
    out
}

/// Does `file` fall under `pattern`?
///
/// - no glob characters: equal, or `file` is inside the directory `pattern`
///   (`src/ui` and `src/ui/` both match `src/ui/a.ts`);
/// - with `*`, `?`: glob over the whole path. `*` and `?` do not cross `/`,
///   `**` does (`src/**/*.ts` matches `src/a.ts` and `src/x/y/a.ts`).
///   A pattern without `/` matches the file name in any directory (`*.toml`).
pub fn path_matches(pattern: &str, file: &str) -> bool {
    let pattern = pattern.trim_start_matches("./");
    let file = file.trim_start_matches("./");
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains(['*', '?']) {
        let dir = pattern.trim_end_matches('/');
        return file == dir || (file.len() > dir.len() && file.starts_with(dir) && file.as_bytes()[dir.len()] == b'/');
    }
    let target = if pattern.contains('/') {
        file
    } else {
        file.rsplit('/').next().unwrap_or(file)
    };
    glob_regex(pattern).is_some_and(|re| re.is_match(target))
}

fn glob_regex(pattern: &str) -> Option<Regex> {
    let mut re = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    re.push_str("(?:.*/)?"); // `**/` = zero or more directories
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    re.push('$');
    Regex::new(&re).ok()
}

/// Normalize an error message for "same error again" comparison: lowercase,
/// numbers and hex ids replaced, whitespace collapsed.
pub fn normalize_error(s: &str) -> String {
    thread_local! {
        static CACHE: HashMap<&'static str, Regex> = HashMap::from([
            ("hex", Regex::new(r"0x[0-9a-fA-F]+|\b[0-9a-f]{7,}\b").expect("hex regex")),
            ("num", Regex::new(r"\d+").expect("num regex")),
            ("ws", Regex::new(r"\s+").expect("ws regex")),
        ]);
    }
    CACHE.with(|c| {
        let s = s.to_lowercase();
        let s = c["hex"].replace_all(&s, "#");
        let s = c["num"].replace_all(&s, "#");
        c["ws"].replace_all(s.trim(), " ").into_owned()
    })
}

fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, Expectation};

    fn judge(q: &Question) -> Verdict {
        HeuristicJudge::default().judge(q).unwrap()
    }

    fn log_q(exp: Expectation, log: &str, exit: Option<i32>) -> Question {
        Question::new(QuestionKind::LogMatches, "matches?").with_context(Context {
            expected: Some(exp),
            log: Some(log.into()),
            exit_code: exit,
            ..Default::default()
        })
    }

    // ---- path matching ----

    #[test]
    fn path_patterns() {
        assert!(path_matches("src/ui", "src/ui/a.ts"));
        assert!(path_matches("src/ui/", "src/ui/a.ts"));
        assert!(path_matches("src/ui/a.ts", "src/ui/a.ts"));
        assert!(!path_matches("src/ui", "src/uix/a.ts"));
        assert!(!path_matches("src/ui/a.ts", "src/ui/a.tsx"));
        assert!(path_matches("src/**/*.ts", "src/a.ts"));
        assert!(path_matches("src/**/*.ts", "src/x/y/a.ts"));
        assert!(!path_matches("src/*.ts", "src/x/a.ts"));
        assert!(path_matches("*.toml", "crates/a/Cargo.toml"));
        assert!(path_matches("./src", "src/main.rs"));
        assert!(!path_matches("", "src/main.rs"));
        assert!(path_matches("src/?.rs", "src/a.rs"));
        assert!(!path_matches("src/?.rs", "src/ab.rs"));
        assert!(path_matches("a.b", "a.b"));
        assert!(!path_matches("a.b*", "axb"));
    }

    // ---- log_matches ----

    #[test]
    fn log_all_criteria_with_exit_code_hits_the_cap() {
        let exp = Expectation {
            contains: vec!["listening on".into()],
            regex: vec![r"port \d+".into()],
            exit_code: Some(0),
            ..Default::default()
        };
        let v = judge(&log_q(exp, "server listening on port 8080", Some(0)));
        assert_eq!(v.answer, Answer::yes(MAX_CONFIDENCE));
        assert_eq!(v.judge, "heuristic");
    }

    #[test]
    fn heuristic_never_reaches_default_promotion_threshold() {
        assert!(MAX_CONFIDENCE < crate::Thresholds::default().promote_without_script);
    }

    #[test]
    fn log_text_only_and_exit_only_confidence() {
        let text = Expectation {
            contains: vec!["ok".into()],
            ..Default::default()
        };
        assert_eq!(judge(&log_q(text, "all ok", None)).answer, Answer::yes(0.8));
        let exit = Expectation {
            exit_code: Some(0),
            ..Default::default()
        };
        assert_eq!(judge(&log_q(exit, "", Some(0))).answer, Answer::yes(0.75));
    }

    #[test]
    fn log_mismatches() {
        let exp = Expectation {
            contains: vec!["ok".into()],
            exit_code: Some(0),
            ..Default::default()
        };
        assert_eq!(judge(&log_q(exp.clone(), "ok", Some(1))).answer, Answer::no(MAX_CONFIDENCE));
        assert_eq!(judge(&log_q(exp, "nope", Some(0))).answer, Answer::no(0.85));

        let forbidden = Expectation {
            not_contains: vec!["warning".into()],
            ..Default::default()
        };
        let v = judge(&log_q(forbidden, "a warning here", None));
        assert_eq!(v.answer, Answer::no(0.85));
        assert!(v.rationale.contains("unexpected"));
    }

    #[test]
    fn log_ignore_case() {
        let exp = Expectation {
            contains: vec!["READY".into()],
            ignore_case: true,
            ..Default::default()
        };
        assert_eq!(judge(&log_q(exp, "ready.", None)).answer, Answer::yes(0.8));
    }

    #[test]
    fn log_error_markers_lower_confidence_unless_expected() {
        let exp = Expectation {
            contains: vec!["done".into()],
            ..Default::default()
        };
        let v = judge(&log_q(exp, "done\nthread 'main' panicked at src/x.rs", None));
        assert_eq!(v.answer, Answer::yes(0.6));
        let exp2 = Expectation {
            contains: vec!["error: bad input".into()],
            ..Default::default()
        };
        assert_eq!(judge(&log_q(exp2, "error: bad input", None)).answer, Answer::yes(0.8));
    }

    #[test]
    fn log_unknown_cases() {
        let q = Question::new(QuestionKind::LogMatches, "?");
        assert!(judge(&q).answer.is_unknown());
        let empty = Expectation {
            description: Some("looks nice".into()),
            ..Default::default()
        };
        assert!(judge(&log_q(empty, "x", None)).answer.is_unknown());
        let bad = Expectation {
            regex: vec!["(".into()],
            ..Default::default()
        };
        assert!(judge(&log_q(bad, "x", None)).answer.is_unknown());
        // exit code expected but not given, and nothing else: unknown.
        let exit = Expectation {
            exit_code: Some(0),
            ..Default::default()
        };
        assert!(judge(&log_q(exit, "x", None)).answer.is_unknown());
    }

    #[test]
    fn log_score_format() {
        let exp = Expectation {
            contains: vec!["a".into(), "b".into(), "c".into(), "zzz".into()],
            ..Default::default()
        };
        let q = log_q(exp, "a b c", None).with_format(AnswerFormat::Score);
        assert_eq!(judge(&q).answer, Answer::score(0.75, 0.85));
    }

    // ---- needs_reverify ----

    fn checks() -> Vec<CheckRef> {
        vec![
            CheckRef {
                id: "s1-c1".into(),
                related_paths: vec!["src/ui".into()],
                ..Default::default()
            },
            CheckRef {
                id: "s1-c2".into(),
                related_paths: vec!["src/core/**/*.rs".into()],
                ..Default::default()
            },
            CheckRef {
                id: "s1-c3".into(),
                ..Default::default()
            },
        ]
    }

    fn reverify_q(check: &str, changed: &[&str]) -> Question {
        Question::new(QuestionKind::NeedsReverify, "reverify?").with_context(Context {
            check_id: Some(check.into()),
            checks: checks(),
            changed_files: changed.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
    }

    #[test]
    fn reverify_yes_no() {
        assert_eq!(
            judge(&reverify_q("s1-c1", &["src/ui/button.ts"])).answer,
            Answer::yes(MAX_CONFIDENCE)
        );
        assert_eq!(judge(&reverify_q("s1-c1", &["README.md"])).answer, Answer::no(0.75));
        assert_eq!(judge(&reverify_q("s1-c1", &[])).answer, Answer::no(0.8));
        assert_eq!(judge(&reverify_q("s1-c3", &["README.md"])).answer, Answer::yes(0.5));
        assert!(judge(&reverify_q("nope", &["x"])).answer.is_unknown());
    }

    #[test]
    fn reverify_policy_integration_is_broad_but_not_blind() {
        use crate::{decide, Action, ScriptResult, Thresholds};
        let t = Thresholds::default();
        let act = |q: &Question| decide(q.kind, &judge(q).answer, ScriptResult::Absent, &t).action;
        assert_eq!(act(&reverify_q("s1-c1", &["src/ui/a.ts"])), Action::RevertToPending);
        assert_eq!(act(&reverify_q("s1-c3", &["README.md"])), Action::RevertToPending);
        assert_eq!(act(&reverify_q("s1-c1", &["README.md"])), Action::Keep);
    }

    #[test]
    fn reverify_choice_picks_most_related() {
        let mut q = reverify_q("", &["src/core/a.rs", "src/core/x/b.rs", "src/ui/c.ts"])
            .with_format(AnswerFormat::Choice)
            .with_candidates(["s1-c1", "s1-c2", "s1-c3"]);
        q.context.check_id = None;
        let v = judge(&q);
        match v.answer {
            Answer::Choice { value, probability } => {
                assert_eq!(value, "s1-c2");
                // 0.5 + 0.4 * 2/3
                assert!((probability - (0.5 + 0.4 * 2.0 / 3.0)).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn reverify_choice_tie_and_no_hits() {
        let q = reverify_q("", &["src/core/a.rs", "src/ui/c.ts"])
            .with_format(AnswerFormat::Choice)
            .with_candidates(["s1-c1", "s1-c2"]);
        assert_eq!(judge(&q).answer, Answer::choice("s1-c1", 0.5));
        let none = reverify_q("", &["docs/x.md"])
            .with_format(AnswerFormat::Choice)
            .with_candidates(["s1-c1", "s1-c2"]);
        assert!(judge(&none).answer.is_unknown());
        // Single hit: share 1.0 -> capped at MAX_CONFIDENCE.
        let one = reverify_q("", &["src/ui/c.ts"])
            .with_format(AnswerFormat::Choice)
            .with_candidates(["s1-c1", "s1-c2"]);
        assert_eq!(judge(&one).answer, Answer::choice("s1-c1", MAX_CONFIDENCE));
    }

    // ---- stuck ----

    fn attempts(errors: &[Option<&str>], progressed: &[Option<bool>]) -> Vec<Attempt> {
        errors
            .iter()
            .zip(progressed)
            .map(|(e, p)| Attempt {
                error: e.map(String::from),
                progressed: *p,
                ..Default::default()
            })
            .collect()
    }

    fn stuck_q(a: Vec<Attempt>, secs: Option<u64>) -> Question {
        Question::new(QuestionKind::Stuck, "stuck?").with_context(Context {
            attempts: a,
            secs_since_progress: secs,
            ..Default::default()
        })
    }

    #[test]
    fn stuck_same_error_repeated_boundary() {
        let e = Some("error[E0308]: mismatched types at src/a.rs:12");
        let e2 = Some("error[E0308]: mismatched types at src/a.rs:40");
        let three = attempts(&[e, e2, e], &[None, None, None]);
        assert_eq!(judge(&stuck_q(three, None)).answer, Answer::yes(MAX_CONFIDENCE));
        // Only 2 in a row (threshold 3): not enough on its own.
        let two = attempts(&[Some("other"), e, e2], &[None, None, None]);
        assert_eq!(judge(&stuck_q(two, None)).answer, Answer::no(0.55));
    }

    #[test]
    fn stuck_no_progress_and_stall_boundary() {
        let a = attempts(&[None, None, None], &[Some(false), Some(false), Some(false)]);
        assert_eq!(judge(&stuck_q(a, None)).answer, Answer::yes(0.8));
        assert_eq!(judge(&stuck_q(vec![], Some(1800))).answer, Answer::yes(0.75));
        assert_eq!(judge(&stuck_q(vec![], Some(1799))).answer, Answer::no(0.7));
    }

    #[test]
    fn stuck_progress_and_unknown() {
        let a = attempts(&[Some("x"), None], &[Some(false), Some(true)]);
        assert_eq!(judge(&stuck_q(a, None)).answer, Answer::no(0.8));
        assert!(judge(&stuck_q(vec![], None)).answer.is_unknown());
        let one = attempts(&[Some("x")], &[None]);
        assert!(judge(&stuck_q(one, None)).answer.is_unknown());
    }

    #[test]
    fn normalize_error_ignores_numbers_and_ids() {
        assert_eq!(
            normalize_error("Timeout after 30s (id deadbeef12)"),
            normalize_error("timeout  after 45s (id 0123abcd99)")
        );
        assert_ne!(normalize_error("timeout"), normalize_error("refused"));
    }

    // ---- drift ----

    fn drift_q(changed: &[&str], log: Option<&str>) -> Question {
        Question::new(QuestionKind::Drift, "drift?").with_context(Context {
            checks: checks(),
            changed_files: changed.iter().map(|s| s.to_string()).collect(),
            log: log.map(String::from),
            ..Default::default()
        })
    }

    #[test]
    fn drift_by_unrelated_share_boundaries() {
        assert_eq!(judge(&drift_q(&["src/ui/a.ts"], None)).answer, Answer::no(0.8));
        // 1 of 3 unrelated (< 0.5)
        assert_eq!(
            judge(&drift_q(&["src/ui/a.ts", "src/ui/b.ts", "x.md"], None)).answer,
            Answer::no(0.7)
        );
        // exactly 0.5 unrelated
        assert_eq!(judge(&drift_q(&["src/ui/a.ts", "x.md"], None)).answer, Answer::yes(0.55));
        // exactly 0.8 unrelated
        assert_eq!(
            judge(&drift_q(&["src/ui/a.ts", "a", "b", "c", "d"], None)).answer,
            Answer::yes(0.65)
        );
        assert_eq!(judge(&drift_q(&[], Some("[DRIFT] off track"))).answer, Answer::yes(0.85));
        assert!(judge(&drift_q(&[], None)).answer.is_unknown());
    }

    #[test]
    fn other_kind_is_unknown() {
        assert!(judge(&Question::new(QuestionKind::Other, "?")).answer.is_unknown());
    }
}
