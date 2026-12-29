//! Voluntary cross-checks. Agreement is a review signal, never a test result.
use serde_json::Value;

pub(crate) fn id(args: &Value) -> Option<&str> {
    args["review_id"].as_str().filter(|v| {
        !v.is_empty()
            && v.len() <= 48
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Votes {
    pub pass: usize,
    pub fail: usize,
    pub missing: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Confirmed,
    Rejected,
    Disputed,
    Inconclusive,
}

impl Votes {
    pub(crate) fn observe(&mut self, answer: Option<&str>) {
        let value = answer
            .filter(|s| s.len() <= 8192)
            .and_then(|s| baiji_ai::parse_unique_json(s.as_bytes()).ok());
        let verdict = value
            .as_ref()
            .filter(|v| v.as_object().is_some_and(|o| o.len() == 2))
            .filter(|v| {
                v["evidence"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096)
            })
            .and_then(|v| v["verdict"].as_str());
        match verdict {
            Some("pass") => self.pass += 1,
            Some("fail") => self.fail += 1,
            _ => self.missing += 1,
        }
    }

    pub fn decision(&self) -> Decision {
        if self.pass > 0 && self.fail > 0 {
            Decision::Disputed
        } else if self.missing > 0 || self.pass + self.fail < 2 {
            Decision::Inconclusive
        } else if self.fail > 0 {
            Decision::Rejected
        } else {
            Decision::Confirmed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disagreement_always_requires_evidence_and_never_uses_a_majority_vote() {
        let mut votes = Votes::default();
        let yes = r#"{"verdict":"pass","evidence":"tests.rs:8"}"#;
        votes.observe(Some(yes));
        assert_eq!(votes.decision(), Decision::Inconclusive);
        votes.observe(Some(yes));
        assert_eq!(votes.decision(), Decision::Confirmed);
        for invalid in [
            None,
            Some("pass"),
            Some(r#"{"verdict":"pass","evidence":" "}"#),
            Some(r#"{"verdict":"pass","verdict":"pass","evidence":"ok"}"#),
        ] {
            votes.observe(invalid);
            assert_eq!(votes.decision(), Decision::Inconclusive);
        }
        votes.observe(Some(r#"{"verdict":"fail","evidence":"api.py:7"}"#));
        assert_eq!(votes.decision(), Decision::Disputed);
        assert_eq!((votes.pass, votes.fail, votes.missing), (2, 1, 4));
    }
}
