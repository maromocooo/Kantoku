//! Policy layer: turn a judge's answer (and whether a script result exists)
//! into the action the watcher should take. Pure functions, no I/O.
//!
//! The rule from the design memo (5.4) that this module pins down:
//! **reverting to "verify pending" is allowed broadly, promoting to "passed"
//! only with a passing script result or a high probability.**
//!
//! | question | reverts when | promotes when | escalates when |
//! |---|---|---|---|
//! | `log_matches` | script failed, or "no" with p >= `revert_min` | script passed and the judge does not say "no" (unknown is fine), or no script and "yes" with p >= `promote_without_script` | unknown (and no passing script), p < `escalate_below`, or script passed but judge weakly says "no" |
//! | `needs_reverify` | script failed, or P(yes) >= `reverify_min` (choice: p >= `reverify_min`) | never | unknown, or a low-confidence choice |
//! | `drift` / `stuck` | never | never | "yes", unknown, or a low-confidence "no" |
//! | `other` | never | never | unknown or p < `escalate_below` |
//!
//! Score answers are read as yes/no: `value >= score_pass` is "yes", with the
//! score's `probability` as the confidence.

use serde::{Deserialize, Serialize};

use crate::{Answer, JudgeError, QuestionKind};

/// What the watcher should do with the check after a judgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Put the check back to "検証待ち" (verify pending).
    RevertToPending,
    /// Mark the check "通った" (passed).
    PromoteToPassed,
    /// Hand the question to the strong model (tier 3).
    Escalate,
    /// Leave things as they are.
    Keep,
}

/// Whether a tier-1 script was re-run for this check, and how it went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptResult {
    /// No script result (no script yet, or not re-run).
    #[default]
    Absent,
    Passed,
    Failed,
}

/// Thresholds for [`decide`]. All values are probabilities in `0.0..=1.0`
/// and every comparison is inclusive (`p >= threshold`), except
/// `escalate_below`, which is strict (`p < escalate_below`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    /// Without a script result, a `log_matches` "yes" promotes only at or
    /// above this probability. Default 0.95.
    pub promote_without_script: f64,
    /// A `log_matches` "no" reverts at or above this probability. Default 0.6.
    pub revert_min: f64,
    /// A `needs_reverify` answer reverts when P(yes) (or the choice's
    /// probability) is at or above this. Low on purpose: reverting is cheap.
    /// Default 0.3.
    pub reverify_min: f64,
    /// Below this confidence, an answer that did not revert or promote is
    /// escalated to the strong model. Default 0.7.
    pub escalate_below: f64,
    /// Score answers count as "yes" at or above this value. Default 0.5.
    pub score_pass: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            promote_without_script: 0.95,
            revert_min: 0.6,
            reverify_min: 0.3,
            escalate_below: 0.7,
            score_pass: 0.5,
        }
    }
}

impl Thresholds {
    /// Check that every value is a probability and that promoting without a
    /// script is at least as strict as not escalating.
    pub fn validate(&self) -> Result<(), JudgeError> {
        let all = [
            ("promote_without_script", self.promote_without_script),
            ("revert_min", self.revert_min),
            ("reverify_min", self.reverify_min),
            ("escalate_below", self.escalate_below),
            ("score_pass", self.score_pass),
        ];
        for (name, v) in all {
            if !(0.0..=1.0).contains(&v) {
                return Err(JudgeError::Config(format!(
                    "threshold {name} must be within 0.0..=1.0 (got {v})"
                )));
            }
        }
        if self.promote_without_script < self.escalate_below {
            return Err(JudgeError::Config(format!(
                "promote_without_script ({}) must not be below escalate_below ({})",
                self.promote_without_script, self.escalate_below
            )));
        }
        Ok(())
    }
}

/// The policy's output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub action: Action,
    /// The check the action applies to when the judge picked one from
    /// candidates (choice answers); otherwise `None` = the question's check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Short reason, for logs and notifications.
    pub reason: String,
}

impl Decision {
    fn new(action: Action, reason: impl Into<String>) -> Self {
        Decision {
            action,
            target: None,
            reason: reason.into(),
        }
    }
}

/// Normalized view of an answer for the policy.
enum Read {
    Unknown,
    YesNo { yes: bool, p: f64 },
    Choice { value: String, p: f64 },
}

fn read(answer: &Answer, t: &Thresholds) -> Read {
    let Some(p) = answer.probability() else {
        return Read::Unknown;
    };
    match answer {
        Answer::YesNo { value, .. } => Read::YesNo { yes: *value, p },
        Answer::Score { value, .. } if value.is_finite() => Read::YesNo {
            yes: *value >= t.score_pass,
            p,
        },
        Answer::Choice { value, .. } => Read::Choice {
            value: value.clone(),
            p,
        },
        _ => Read::Unknown,
    }
}

/// Decide what to do. See the module docs for the full table.
pub fn decide(kind: QuestionKind, answer: &Answer, script: ScriptResult, t: &Thresholds) -> Decision {
    use Action::*;
    let r = read(answer, t);
    match kind {
        QuestionKind::LogMatches => {
            if script == ScriptResult::Failed {
                return Decision::new(RevertToPending, "script failed");
            }
            if let Read::YesNo { yes: false, p } = r {
                if p >= t.revert_min {
                    return Decision::new(
                        RevertToPending,
                        format!("judge: log does not match (p={p:.2})"),
                    );
                }
            }
            if script == ScriptResult::Passed {
                return match r {
                    Read::YesNo { yes: false, p } => Decision::new(
                        Escalate,
                        format!("script passed but judge leans 'does not match' (p={p:.2})"),
                    ),
                    Read::YesNo { yes: true, p } => {
                        Decision::new(PromoteToPassed, format!("script passed, judge agrees (p={p:.2})"))
                    }
                    _ => Decision::new(PromoteToPassed, "script passed"),
                };
            }
            match r {
                Read::YesNo { yes: true, p } if p >= t.promote_without_script => Decision::new(
                    PromoteToPassed,
                    format!("judge: log matches with high probability (p={p:.2})"),
                ),
                Read::Unknown => Decision::new(Escalate, "judge does not know"),
                Read::YesNo { p, .. } | Read::Choice { p, .. } if p < t.escalate_below => {
                    Decision::new(Escalate, format!("low confidence (p={p:.2})"))
                }
                Read::YesNo { p, .. } | Read::Choice { p, .. } => Decision::new(
                    Keep,
                    format!("not confident enough to promote without a script (p={p:.2})"),
                ),
            }
        }
        QuestionKind::NeedsReverify => {
            if script == ScriptResult::Failed {
                return Decision::new(RevertToPending, "script failed");
            }
            match r {
                Read::Unknown => Decision::new(Escalate, "judge does not know"),
                Read::YesNo { yes, p } => {
                    let p_yes = if yes { p } else { 1.0 - p };
                    if p_yes >= t.reverify_min {
                        Decision::new(
                            RevertToPending,
                            format!("may need re-verification (P(yes)={p_yes:.2})"),
                        )
                    } else {
                        Decision::new(Keep, format!("no re-verification needed (P(yes)={p_yes:.2})"))
                    }
                }
                Read::Choice { value, p } => {
                    if p >= t.reverify_min {
                        Decision {
                            action: RevertToPending,
                            reason: format!("judge picked {value} to re-verify (p={p:.2})"),
                            target: Some(value),
                        }
                    } else {
                        Decision::new(Escalate, format!("unsure which check to re-verify (p={p:.2})"))
                    }
                }
            }
        }
        QuestionKind::Drift | QuestionKind::Stuck => {
            let what = if kind == QuestionKind::Drift { "drift" } else { "stuck" };
            match r {
                Read::Unknown => Decision::new(Escalate, "judge does not know"),
                Read::YesNo { yes: true, p } => {
                    Decision::new(Escalate, format!("judge: {what} (p={p:.2})"))
                }
                Read::YesNo { yes: false, p } | Read::Choice { p, .. } if p < t.escalate_below => {
                    Decision::new(Escalate, format!("low confidence (p={p:.2})"))
                }
                _ => Decision::new(Keep, format!("judge: no {what}")),
            }
        }
        QuestionKind::Other => match r {
            Read::Unknown => Decision::new(Escalate, "judge does not know"),
            Read::YesNo { p, .. } | Read::Choice { p, .. } if p < t.escalate_below => {
                Decision::new(Escalate, format!("low confidence (p={p:.2})"))
            }
            _ => Decision::new(Keep, "no action for this question kind"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;
    use QuestionKind::*;
    use ScriptResult::*;

    fn act(kind: QuestionKind, a: Answer, s: ScriptResult) -> Action {
        decide(kind, &a, s, &Thresholds::default()).action
    }

    // ---- log_matches: promotion is guarded ----

    #[test]
    fn promote_without_script_needs_high_probability_boundary() {
        assert_eq!(act(LogMatches, Answer::yes(0.95), Absent), PromoteToPassed);
        assert_eq!(act(LogMatches, Answer::yes(1.0), Absent), PromoteToPassed);
        assert_eq!(act(LogMatches, Answer::yes(0.9499), Absent), Keep);
        assert_eq!(act(LogMatches, Answer::yes(0.7), Absent), Keep);
        assert_eq!(act(LogMatches, Answer::yes(0.6999), Absent), Escalate);
    }

    #[test]
    fn script_pass_promotes_unless_judge_says_no() {
        assert_eq!(act(LogMatches, Answer::Unknown, Passed), PromoteToPassed);
        assert_eq!(act(LogMatches, Answer::yes(0.51), Passed), PromoteToPassed);
        assert_eq!(act(LogMatches, Answer::no(0.6), Passed), RevertToPending);
        assert_eq!(act(LogMatches, Answer::no(0.5999), Passed), Escalate);
    }

    #[test]
    fn script_failure_always_reverts_and_never_promotes() {
        for a in [Answer::yes(1.0), Answer::yes(0.95), Answer::Unknown, Answer::no(0.1)] {
            assert_eq!(act(LogMatches, a.clone(), Failed), RevertToPending);
            assert_eq!(act(NeedsReverify, a, Failed), RevertToPending);
        }
    }

    #[test]
    fn revert_on_mismatch_boundary() {
        assert_eq!(act(LogMatches, Answer::no(0.6), Absent), RevertToPending);
        assert_eq!(act(LogMatches, Answer::no(0.5999), Absent), Escalate);
    }

    #[test]
    fn unknown_or_invalid_probability_escalates() {
        assert_eq!(act(LogMatches, Answer::Unknown, Absent), Escalate);
        assert_eq!(act(LogMatches, Answer::yes(f64::NAN), Absent), Escalate);
        assert_eq!(act(NeedsReverify, Answer::Unknown, Absent), Escalate);
        assert_eq!(act(Drift, Answer::Unknown, Absent), Escalate);
        assert_eq!(act(Stuck, Answer::Unknown, Absent), Escalate);
        assert_eq!(act(Other, Answer::Unknown, Absent), Escalate);
    }

    #[test]
    fn score_is_read_as_yes_no() {
        assert_eq!(act(LogMatches, Answer::score(0.5, 0.95), Absent), PromoteToPassed);
        assert_eq!(act(LogMatches, Answer::score(0.4999, 0.95), Absent), RevertToPending);
        assert_eq!(act(LogMatches, Answer::score(0.9, 0.5), Absent), Escalate);
        assert_eq!(act(LogMatches, Answer::score(f64::NAN, 0.9), Absent), Escalate);
    }

    // ---- needs_reverify: reverting is broad ----

    #[test]
    fn reverify_reverts_broadly_boundary() {
        assert_eq!(act(NeedsReverify, Answer::yes(0.3), Absent), RevertToPending);
        assert_eq!(act(NeedsReverify, Answer::yes(0.2999), Absent), Keep);
        // "no" with 0.7 confidence is P(yes)=0.3: still reverts.
        assert_eq!(act(NeedsReverify, Answer::no(0.7), Absent), RevertToPending);
        assert_eq!(act(NeedsReverify, Answer::no(0.71), Absent), Keep);
    }

    #[test]
    fn reverify_choice_targets_the_pick() {
        let d = decide(NeedsReverify, &Answer::choice("s1-c2", 0.3), Absent, &Thresholds::default());
        assert_eq!(d.action, RevertToPending);
        assert_eq!(d.target.as_deref(), Some("s1-c2"));
        assert_eq!(act(NeedsReverify, Answer::choice("s1-c2", 0.29), Absent), Escalate);
    }

    // ---- nothing but log_matches ever promotes ----

    #[test]
    fn only_log_matches_can_promote() {
        let answers = [
            Answer::yes(1.0),
            Answer::no(1.0),
            Answer::score(1.0, 1.0),
            Answer::choice("x", 1.0),
            Answer::Unknown,
        ];
        for kind in [NeedsReverify, Drift, Stuck, Other] {
            for s in [Absent, Passed, Failed] {
                for a in &answers {
                    assert_ne!(act(kind, a.clone(), s), PromoteToPassed, "{kind:?} {s:?} {a:?}");
                }
            }
        }
    }

    #[test]
    fn drift_and_stuck_escalate_unless_confident_no() {
        for kind in [Drift, Stuck] {
            assert_eq!(act(kind, Answer::yes(0.99), Absent), Escalate);
            assert_eq!(act(kind, Answer::yes(0.1), Absent), Escalate);
            assert_eq!(act(kind, Answer::no(0.7), Absent), Keep);
            assert_eq!(act(kind, Answer::no(0.6999), Absent), Escalate);
        }
    }

    #[test]
    fn custom_thresholds_are_respected() {
        let t = Thresholds {
            promote_without_script: 0.8,
            ..Thresholds::default()
        };
        assert_eq!(decide(LogMatches, &Answer::yes(0.8), Absent, &t).action, PromoteToPassed);
        assert_eq!(decide(LogMatches, &Answer::yes(0.79), Absent, &t).action, Keep);
    }

    #[test]
    fn threshold_validation() {
        assert!(Thresholds::default().validate().is_ok());
        let bad = Thresholds {
            revert_min: 1.2,
            ..Thresholds::default()
        };
        assert!(bad.validate().is_err());
        let inverted = Thresholds {
            promote_without_script: 0.5,
            escalate_below: 0.7,
            ..Thresholds::default()
        };
        assert!(inverted.validate().is_err());
    }
}
