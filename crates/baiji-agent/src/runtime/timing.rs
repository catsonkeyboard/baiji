//! Observe provider polling only. Event delivery, local operations and approval
//! waits never spend the model's idle or response budget.
use super::{RunError, TaskBudget};
use baiji_ai::StreamChunk;
use std::{future::Future, time::Duration};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Limits {
    pub idle: Duration,
    pub response: Duration,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    First,
    Reasoning,
    Text,
    ToolInput,
    Finish,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Timeout {
    Idle,
    Response,
    Provider,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTiming {
    pub attempts: u32,
    pub wait_ms: u64,
    pub first_ms: u64,
    pub reasoning_ms: u64,
    pub text_ms: u64,
    pub tool_input_ms: u64,
    pub finish_ms: u64,
    pub max_gap_ms: u64,
    pub tool_batches_ms: u64,
    pub timeouts: u32,
    pub last_timeout: Option<Timeout>,
    pub timeout_phase: Option<Phase>,
}

fn ms(t: Duration) -> u64 {
    t.as_millis().min(u128::from(u64::MAX)) as u64
}

pub(super) struct Clock<'a> {
    budget: Option<&'a TaskBudget>,
    limits: Limits,
    waited: Duration,
    since_signal: Duration,
    longest: Duration,
    polling: Option<Instant>,
    phase: Phase,
    times: [Duration; 5],
    expired: Option<Timeout>,
}

impl<'a> Clock<'a> {
    pub fn new(budget: Option<&'a TaskBudget>, limits: Limits) -> Self {
        if let Some(task) = budget {
            task.set_activity(Some(Phase::First));
        }
        Self {
            budget,
            limits,
            waited: Duration::ZERO,
            since_signal: Duration::ZERO,
            longest: Duration::ZERO,
            polling: None,
            phase: Phase::First,
            times: [Duration::ZERO; 5],
            expired: None,
        }
    }

    fn charge(&mut self) {
        if let Some(start) = self.polling.take() {
            let delta = start.elapsed();
            self.waited += delta;
            self.since_signal += delta;
            self.longest = self.longest.max(self.since_signal);
            self.times[self.phase as usize] += delta;
        }
    }

    fn remaining(&self) -> Option<(Duration, Timeout)> {
        [
            (self.limits.idle, self.since_signal, Timeout::Idle),
            (self.limits.response, self.waited, Timeout::Response),
        ]
        .into_iter()
        .filter(|(max, _, _)| !max.is_zero())
        .map(|(max, used, kind)| (max.saturating_sub(used), kind))
        .min_by_key(|v| v.0)
    }

    pub async fn poll<F: Future>(&mut self, future: F) -> Result<F::Output, RunError> {
        let limit = self.remaining();
        self.polling = Some(Instant::now());
        let result = match limit {
            None => Ok(future.await),
            Some((d, kind)) if d.is_zero() => Err(kind),
            Some((d, kind)) => tokio::time::timeout(d, future).await.map_err(|_| kind),
        };
        self.charge();
        result.map_err(|kind| {
            self.expired = Some(kind);
            RunError::ModelTimeout(kind, self.phase)
        })
    }

    pub fn provider_timeout(&mut self) {
        self.expired.get_or_insert(Timeout::Provider);
    }

    pub fn observe(&mut self, chunk: &StreamChunk) {
        use StreamChunk::*;
        let phase = match chunk {
            Content(t) if !t.is_empty() => Phase::Text,
            ToolInputProgress | ToolCallStart { .. } => Phase::ToolInput,
            ToolCallArguments { arguments, .. } if !arguments.is_empty() => Phase::ToolInput,
            Reasoning(t) | ReasoningSignature(t) | ReasoningRedacted(t) if !t.is_empty() => {
                Phase::Reasoning
            }
            ModelProgress | ReasoningItem { .. } => Phase::Reasoning,
            Stop(_) | Done => Phase::Finish,
            _ => return,
        };
        if phase != self.phase {
            self.phase = phase;
            if let Some(task) = self.budget {
                task.set_activity(Some(phase));
            }
        }
        self.since_signal = Duration::ZERO;
    }
}

impl Drop for Clock<'_> {
    fn drop(&mut self) {
        self.charge();
        if let Some(task) = self.budget {
            task.set_activity(None);
            task.update_timing(|t| {
                t.attempts = t.attempts.saturating_add(1);
                t.wait_ms = t.wait_ms.saturating_add(ms(self.waited));
                for (field, delta) in [
                    &mut t.first_ms,
                    &mut t.reasoning_ms,
                    &mut t.text_ms,
                    &mut t.tool_input_ms,
                    &mut t.finish_ms,
                ]
                .into_iter()
                .zip(self.times)
                {
                    *field = field.saturating_add(ms(delta));
                }
                t.max_gap_ms = t.max_gap_ms.max(ms(self.longest));
                if let Some(kind) = self.expired {
                    t.timeouts = t.timeouts.saturating_add(1);
                    t.last_timeout = Some(kind);
                    t.timeout_phase = Some(self.phase);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn activity_is_transient_and_provider_wait_excludes_slow_consumers() {
        let task = TaskBudget::default();
        {
            let mut clock = Clock::new(
                Some(&task),
                Limits {
                    idle: Duration::from_millis(10),
                    response: Duration::from_millis(20),
                },
            );
            assert_eq!(task.model_activity().unwrap().0, Phase::First);
            clock.observe(&StreamChunk::Reasoning("private".into()));
            assert_eq!(task.model_activity().unwrap().0, Phase::Reasoning);
            tokio::time::sleep(Duration::from_millis(30)).await;
            clock.poll(std::future::ready(())).await.unwrap();
            assert!(clock.waited < Duration::from_millis(10));
            clock.observe(&StreamChunk::ToolInputProgress);
            assert_eq!(task.model_activity().unwrap().0, Phase::ToolInput);
            clock.observe(&StreamChunk::Done);
            assert_eq!(task.model_activity().unwrap().0, Phase::Finish);
        }
        assert!(task.model_activity().is_none());
        assert_eq!(task.usage().timing.attempts, 1);
        assert_eq!(task.usage().timing.timeouts, 0);
    }

    #[tokio::test]
    async fn empty_chunks_do_not_reset_idle_limit_and_cancel_does_not_count_as_timeout() {
        let task = TaskBudget::default();
        {
            let mut clock = Clock::new(
                Some(&task),
                Limits {
                    idle: Duration::from_secs(1),
                    response: Duration::ZERO,
                },
            );
            clock.since_signal = Duration::from_secs(1);
            clock.observe(&StreamChunk::Content(String::new()));
            clock.observe(&StreamChunk::Reasoning(String::new()));
            assert!(matches!(
                clock.poll(std::future::ready(())).await,
                Err(RunError::ModelTimeout(Timeout::Idle, Phase::First))
            ));
        }
        let timing = task.usage().timing;
        assert_eq!(timing.last_timeout, Some(Timeout::Idle));
        task.reset();
        {
            let mut clock = Clock::new(Some(&task), Limits::default());
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(1),
                    clock.poll(std::future::pending::<()>())
                )
                .await
                .is_err()
            );
        }
        let timing = task.usage().timing;
        assert_eq!((timing.timeouts, timing.attempts), (0, 1));
        assert_eq!(timing.last_timeout, None);
        assert!(task.model_activity().is_none());
    }
}
