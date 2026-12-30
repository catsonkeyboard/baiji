//! Decide how to investigate a failed check. This is advice, never permission.
use super::{FailureKind, Report, Status, ToolStatus};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Strategy {
    Compile,
    Boundary,
    Reproduce,
    Trace,
    Lint,
    Inspect,
    Reconsider,
    Regression,
}

impl Strategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compile => "compile",
            Self::Boundary => "boundary",
            Self::Reproduce => "reproduce",
            Self::Trace => "trace",
            Self::Lint => "lint",
            Self::Inspect => "inspect",
            Self::Reconsider => "reconsider",
            Self::Regression => "regression",
        }
    }

    fn instructions(self) -> &'static str {
        match self {
            Self::Compile => {
                "Start with the earliest compiler diagnostic. Compare the declaration, imports and the actual call signature before editing. Preserve public compatibility."
            }
            Self::Boundary => {
                "Trace one failing input through each consumer and the implementation. Check units, argument order, defaults and exact boundary behavior against the approved contract. Leave the oracle unchanged."
            }
            Self::Reproduce => {
                "Read the failing assertion and its setup. Find the smallest failing example, contrast it with a passing case and correct the shared cause in production code."
            }
            Self::Trace => {
                "Inspect the first relevant workspace frame and trace the invalid value back to its producer. Preserve error handling and avoid hiding the exception."
            }
            Self::Lint => {
                "Check the specific reported rule and the neighboring convention. Make a minimal behavior-preserving edit without suppressing checks."
            }
            Self::Inspect => {
                "Inspect the failing check and its inputs before editing. If there is no code-level cause, report the blocker."
            }
            Self::Reconsider => {
                "The previous approach did not clear this failure or location. Inspect the latest diff and read the producer and caller before editing again. Test a different hypothesis against a counterexample. Do not repeat the same patch. If the cause is still unclear, report the missing evidence."
            }
            Self::Regression => {
                "A previously passing check now fails. Compare the most recent changes against that check. Correct only the offending change and preserve the user's edits and already passing behavior."
            }
        }
    }
}

impl Report {
    pub fn strategy(&self, previous: Option<&Report>) -> Option<Strategy> {
        let failed = self.checks.last()?;
        // A weak approved case suite must be reviewed by its owner. An
        // implementation repair cannot change cases or fault runners.
        if self.plan.runs_mutant(self.checks.len() - 1) {
            return None;
        }
        let kind = self.failure()?;
        if self.status != Status::Failed || failed.status != ToolStatus::Failed {
            return None;
        }
        let first = match kind {
            FailureKind::Build => Strategy::Compile,
            FailureKind::Behavior => Strategy::Boundary,
            FailureKind::Test => Strategy::Reproduce,
            FailureKind::Runtime => Strategy::Trace,
            FailureKind::Lint => Strategy::Lint,
            FailureKind::Command => Strategy::Inspect,
            _ => return None,
        };
        let Some(old) = previous.filter(|p| p.status == Status::Failed) else {
            return Some(first);
        };
        let index = self.checks.len() - 1;
        // Compare the same check (including its assertion), not the position
        // of unrelated checks added when a repair touched another module.
        if old.checks.get(index).is_some_and(|prior| {
            prior.status == ToolStatus::Success
                && prior.command == failed.command
                && old.plan.expected.get(&index) == self.plan.expected.get(&index)
                && old.plan.runs_cases(index) == self.plan.runs_cases(index)
        }) {
            return Some(Strategy::Regression);
        }
        if let Some(prior) = old.checks.last()
            && prior.status == ToolStatus::Failed
            && prior.command == failed.command
            && old.failure() == Some(kind)
            && old.plan.expected.get(&(old.checks.len() - 1)) == self.plan.expected.get(&index)
            && (prior.detail == failed.detail
                || prior
                    .location
                    .as_ref()
                    .zip(failed.location.as_ref())
                    .is_some_and(|(a, b)| a.path == b.path && a.line == b.line))
        {
            return Some(Strategy::Reconsider);
        }
        Some(first)
    }

    pub(super) fn investigation(&self, previous: Option<&Report>) -> Option<String> {
        self.strategy(previous)
            .map(|s| format!("Investigation: {}. {}", s.label(), s.instructions()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verification::{Check, Location};

    fn failed(line: usize, detail: &str) -> Report {
        let mut report = Report::stopped(Status::Failed, 1, "");
        report.plan.commands.push("cargo test".into());
        report.checks.push(Check {
            command: "cargo test".into(),
            status: ToolStatus::Failed,
            location: Some(Location {
                path: "src/lib.rs".into(),
                line,
                column: None,
            }),
            detail: detail.into(),
            duration_ms: 1,
        });
        report
    }

    #[test]
    fn different_log_noise_at_same_location_switches_strategy_without_replaying_old_data() {
        let mut old = failed(12, "private earlier input");
        let mut now = failed(12, "timing 15");
        assert_eq!(now.strategy(None), Some(Strategy::Reproduce));
        assert_eq!(now.strategy(Some(&old)), Some(Strategy::Reconsider));
        let feedback = now
            .repair_after(1, 2, Some(&old))
            .unwrap()
            .references
            .unwrap();
        assert!(feedback.context().contains("Investigation: reconsider"));
        assert!(!feedback.context().contains("private earlier"));
        now.checks[0].location.as_mut().unwrap().line = 13;
        assert_eq!(now.strategy(Some(&old)), Some(Strategy::Reproduce));
        old.checks[0].status = ToolStatus::Success;
        old.checks.extend(failed(45, "error").checks);
        assert_eq!(now.strategy(Some(&old)), Some(Strategy::Regression));
        now.checks[0].status = ToolStatus::TimedOut;
        assert!(now.strategy(Some(&old)).is_none());
        assert!(now.repair_after(1, 2, Some(&old)).is_none());
    }
}
