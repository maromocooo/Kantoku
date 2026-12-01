//! Test judge ([`MockJudge`]) and the "no judge" judge ([`OffJudge`]).

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::{Answer, Judge, JudgeError, Question, Verdict};

/// Always answers [`Answer::Unknown`], so every question goes to the strong
/// model. This is "tier 2 turned off": script results still promote on their
/// own through the policy, everything else escalates.
#[derive(Debug, Clone, Copy, Default)]
pub struct OffJudge;

impl Judge for OffJudge {
    fn name(&self) -> &str {
        "off"
    }

    fn judge(&self, _q: &Question) -> Result<Verdict, JudgeError> {
        Ok(Verdict::unknown("off", "judge layer is off"))
    }
}

/// Returns pre-set answers in order (for tests). When the queue runs out it
/// answers [`Answer::Unknown`]. Every question it receives is recorded.
#[derive(Debug, Default)]
pub struct MockJudge {
    name: String,
    queue: Mutex<VecDeque<Result<Verdict, String>>>,
    seen: Mutex<Vec<Question>>,
}

impl MockJudge {
    pub fn new<I>(answers: I) -> Self
    where
        I: IntoIterator<Item = Answer>,
    {
        let name = "mock".to_string();
        let queue = answers
            .into_iter()
            .map(|a| Ok(Verdict::new(name.clone(), a, "mock answer")))
            .collect();
        MockJudge {
            name,
            queue: Mutex::new(queue),
            seen: Mutex::new(Vec::new()),
        }
    }

    /// Use a different judge name (e.g. to fake a `jev` log in a comparison).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        for v in self.queue.get_mut().expect("mock queue").iter_mut().flatten() {
            v.judge = name.clone();
        }
        self.name = name;
        self
    }

    /// Queue a full verdict.
    pub fn push_verdict(&self, mut v: Verdict) {
        v.judge = self.name.clone();
        self.queue.lock().expect("mock queue").push_back(Ok(v));
    }

    /// Queue an error (returned as [`JudgeError::InvalidResponse`]).
    pub fn push_error(&self, message: impl Into<String>) {
        self.queue
            .lock()
            .expect("mock queue")
            .push_back(Err(message.into()));
    }

    /// Questions received so far.
    pub fn seen(&self) -> Vec<Question> {
        self.seen.lock().expect("mock seen").clone()
    }
}

impl Judge for MockJudge {
    fn name(&self) -> &str {
        &self.name
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        self.seen.lock().expect("mock seen").push(q.clone());
        match self.queue.lock().expect("mock queue").pop_front() {
            Some(Ok(v)) => Ok(v),
            Some(Err(e)) => Err(JudgeError::InvalidResponse(e)),
            None => Ok(Verdict::unknown(self.name.clone(), "mock queue exhausted")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuestionKind;

    #[test]
    fn mock_returns_in_order_then_unknown() {
        let m = MockJudge::new([Answer::yes(0.9), Answer::no(0.7)]).named("jev");
        let q = Question::new(QuestionKind::LogMatches, "ok?");
        let a = m.judge(&q).unwrap();
        assert_eq!(a.answer, Answer::yes(0.9));
        assert_eq!(a.judge, "jev");
        assert_eq!(m.judge(&q).unwrap().answer, Answer::no(0.7));
        assert!(m.judge(&q).unwrap().answer.is_unknown());
        m.push_error("boom");
        assert!(m.judge(&q).is_err());
        assert_eq!(m.seen().len(), 4);
    }

    #[test]
    fn off_is_always_unknown() {
        let v = OffJudge
            .judge(&Question::new(QuestionKind::Stuck, ""))
            .unwrap();
        assert!(v.answer.is_unknown());
        assert_eq!(v.judge, "off");
    }
}
