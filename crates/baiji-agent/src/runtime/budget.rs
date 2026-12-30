//! One budget per manual request, shared by its automatic continuations.
//! Fingerprints live in memory only and never include transient call IDs.
use super::RunError;
use baiji_ai::{ToolCall, ToolResult, ToolStatus};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug)]
pub struct TaskLimits {
    /// Zero disables the corresponding guard.
    pub tokens: u64,
    pub repeated_batches: u32,
    pub stagnant_turns: u32,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            tokens: 0,
            repeated_batches: 3,
            stagnant_turns: 4,
        }
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct TaskUsage {
    pub timing: super::ModelTiming,
    pub coding: super::CodingStats,
    pub turns: u32,
    pub tokens: u64,
    pub estimated: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub stagnant_runs: u32,
}

impl TaskUsage {
    /// Shared by the task guard and the local ledger. Input already includes
    /// cache hits and writes from the protocol adapters.
    pub fn completion(
        reported: Option<baiji_ai::TokenUsage>,
        input: usize,
        text: &str,
        calls: Option<&[ToolCall]>,
        reasoning: &[baiji_ai::ReasoningBlock],
    ) -> Self {
        if let Some(u) = reported.filter(|u| u.input_tokens != 0 || u.output_tokens != 0) {
            return Self {
                turns: 1,
                input_tokens: u.input_tokens.into(),
                output_tokens: u.output_tokens.into(),
                cache_read_tokens: u.cache_read_tokens.into(),
                cache_write_tokens: u.cache_write_tokens.into(),
                tokens: u64::from(u.input_tokens) + u64::from(u.output_tokens),
                ..Default::default()
            };
        }
        let mut output = baiji_context::estimate_text_tokens(text);
        for call in calls.unwrap_or_default() {
            output = output
                .saturating_add(baiji_context::estimate_text_tokens(&call.name))
                .saturating_add(baiji_context::estimate_text_tokens(
                    &call.arguments.to_string(),
                ));
        }
        for block in reasoning {
            output = output.saturating_add(baiji_context::estimate_text_tokens(&block.text));
        }
        Self {
            turns: 1,
            input_tokens: input as u64,
            output_tokens: output as u64,
            tokens: input.saturating_add(output) as u64,
            estimated: true,
            ..Default::default()
        }
    }
}

#[derive(Default, Debug)]
struct State {
    usage: TaskUsage,
    effort: super::EffortUsage,
    active: Option<(super::ModelPhase, std::time::Instant)>,
    recent: VecDeque<u64>,
    reads: VecDeque<u64>,
    repeated: u32,
    stagnant: u32,
}

#[derive(Default, Debug)]
pub struct TaskBudget {
    pub(crate) pool: Option<std::sync::Arc<super::pool::Pool>>,
    limits: TaskLimits,
    state: Mutex<State>,
}

impl TaskBudget {
    pub fn new(limits: TaskLimits) -> Self {
        Self {
            limits,
            ..Default::default()
        }
    }
    pub(crate) fn child(pool: &std::sync::Arc<super::pool::Pool>) -> Self {
        Self {
            pool: (pool.cap != 0).then(|| pool.clone()),
            limits: TaskLimits {
                tokens: 0,
                repeated_batches: 0,
                stagnant_turns: 0,
            },
            ..Self::default()
        }
    }
    pub fn limits(&self) -> TaskLimits {
        self.limits
    }
    /// Live phase age for the foreground UI. It is not persisted.
    pub fn model_activity(&self) -> Option<(super::ModelPhase, std::time::Duration)> {
        self.state
            .lock()
            .unwrap()
            .active
            .map(|(phase, start)| (phase, start.elapsed()))
    }

    pub(super) fn set_activity(&self, phase: Option<super::ModelPhase>) {
        self.state.lock().unwrap().active = phase.map(|p| (p, std::time::Instant::now()));
    }

    pub(super) fn repeat_warning(&self) -> bool {
        self.limits.repeated_batches > 2
            && self.state.lock().unwrap().repeated == self.limits.repeated_batches - 1
    }

    pub(super) fn update_timing(&self, update: impl FnOnce(&mut super::ModelTiming)) {
        update(&mut self.state.lock().unwrap().usage.timing);
    }

    pub(super) fn record_effort(&self, level: baiji_ai::ThinkingLevel, reason: &'static str) {
        self.state.lock().unwrap().effort.record(level, reason);
    }
    pub fn effort(&self) -> super::EffortUsage {
        self.state.lock().unwrap().effort
    }
    pub fn usage(&self) -> TaskUsage {
        self.state.lock().unwrap().usage
    }
    pub fn reset(&self) {
        *self.state.lock().unwrap() = State::default();
    }

    pub fn observe_followup(&self, advanced: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        let n = &mut state.usage.stagnant_runs;
        *n = if advanced { 0 } else { n.saturating_add(1) };
        self.limits.stagnant_turns != 0 && *n >= self.limits.stagnant_turns
    }

    pub(super) fn redirected(&self) {
        let mut s = self.state.lock().unwrap();
        s.recent.clear();
        s.reads.clear();
        s.repeated = 0;
        s.stagnant = 0;
        s.usage.stagnant_runs = 0;
    }

    pub(super) fn begin(&self, input: usize, max_output: u32) -> Result<u32, RunError> {
        let mut s = self.state.lock().unwrap();
        let cap = self.limits.tokens;
        let mut output = max_output;
        if cap != 0 {
            let remaining = cap
                .saturating_sub(s.usage.tokens)
                .saturating_sub(input as u64);
            if remaining == 0 {
                return Err(RunError::TokenLimit(cap));
            }
            output = remaining.min(u64::from(max_output)) as u32;
        }
        s.usage.turns = s.usage.turns.saturating_add(1);
        Ok(output)
    }

    #[cfg(test)]
    fn charge(
        &self,
        reported: Option<baiji_ai::TokenUsage>,
        input: usize,
        text: &str,
        calls: Option<&[ToolCall]>,
        reasoning: &[baiji_ai::ReasoningBlock],
    ) -> Result<(), RunError> {
        self.add(TaskUsage::completion(
            reported, input, text, calls, reasoning,
        ))
    }
    pub(super) fn add(&self, usage: TaskUsage) -> Result<(), RunError> {
        let mut s = self.state.lock().unwrap();
        s.usage.input_tokens = s.usage.input_tokens.saturating_add(usage.input_tokens);
        s.usage.output_tokens = s.usage.output_tokens.saturating_add(usage.output_tokens);
        s.usage.cache_read_tokens = s
            .usage
            .cache_read_tokens
            .saturating_add(usage.cache_read_tokens);
        s.usage.cache_write_tokens = s
            .usage
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens);
        s.usage.estimated |= usage.estimated;
        s.usage.tokens = s.usage.input_tokens.saturating_add(s.usage.output_tokens);
        if self.limits.tokens != 0 && s.usage.tokens > self.limits.tokens {
            return Err(RunError::TokenLimit(self.limits.tokens));
        }
        Ok(())
    }

    pub(super) fn check_tools_allowed(&self) -> Result<(), RunError> {
        if let Some(pool) = &self.pool
            && pool.usage().1 >= pool.cap
        {
            return Err(RunError::TokenLimit(pool.cap));
        }
        let cap = self.limits.tokens;
        if cap != 0 && self.usage().tokens >= cap {
            return Err(RunError::TokenLimit(cap));
        }
        Ok(())
    }

    pub(super) fn observe_edit(&self, status: ToolStatus, issue: Option<super::EditIssue>) {
        self.state.lock().unwrap().usage.coding.edit(status, issue);
    }

    pub(super) fn saved_reads(&self, saved: usize) {
        let mut state = self.state.lock().unwrap();
        let n = &mut state.usage.coding.read_tokens_saved;
        *n = n.saturating_add(saved as u64);
    }

    // Fingerprints are for counts only. Never use them to serve file data.
    fn observe_reads(&self, calls: &[ToolCall], results: &[ToolResult]) {
        for (call, result) in calls.iter().zip(results) {
            if call.name != "read"
                || call.id != result.tool_call_id
                || result.status != Some(ToolStatus::Success)
            {
                continue;
            }
            let mut h = DefaultHasher::new();
            call.arguments.hash(&mut h);
            result.content.hash(&mut h);
            let key = h.finish();
            let mut s = self.state.lock().unwrap();
            let repeated = s.reads.contains(&key);
            if s.reads.len() >= 64 {
                s.reads.pop_front();
            }
            s.reads.push_back(key);
            let c = &mut s.usage.coding;
            c.reads = c.reads.saturating_add(1);
            c.repeated_reads = c.repeated_reads.saturating_add(u32::from(repeated));
        }
    }

    // Decide only after a whole batch. The caller commits both matching
    // messages before returning the error, even on a loop guard trip.
    pub(super) fn tools(&self, calls: &[ToolCall], results: &[ToolResult]) -> Result<(), RunError> {
        self.observe_reads(calls, results);
        if results.iter().any(|r| {
            r.status.is_some_and(|s| {
                s.is_denied() || matches!(s, ToolStatus::Cancelled | ToolStatus::Skipped)
            })
        }) {
            self.redirected();
            return Ok(());
        }
        let mut hasher = DefaultHasher::new();
        for (call, result) in calls.iter().zip(results) {
            call.name.hash(&mut hasher);
            call.arguments.hash(&mut hasher);
            result.status.map(|s| s.as_str()).hash(&mut hasher);
            result.content.hash(&mut hasher);
        }
        let signature = hasher.finish();
        let mut s = self.state.lock().unwrap();
        s.repeated = if s.recent.back() == Some(&signature) {
            s.repeated.saturating_add(1)
        } else {
            1
        };
        let stalled = s.recent.contains(&signature)
            || results
                .iter()
                .all(|r| r.status.is_some_and(|status| status.is_error()));
        s.stagnant = if stalled {
            s.stagnant.saturating_add(1)
        } else {
            0
        };
        if s.recent.len() >= 16 {
            s.recent.pop_front();
        }
        s.recent.push_back(signature);
        if self.limits.repeated_batches != 0 && s.repeated >= self.limits.repeated_batches {
            return Err(RunError::RepeatedTools(s.repeated));
        }
        if self.limits.stagnant_turns != 0 && s.stagnant >= self.limits.stagnant_turns {
            return Err(RunError::NoProgress(s.stagnant));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn observe(m: &TaskBudget, id: &str, filename: &str, result: &str) -> Result<(), RunError> {
        m.tools(
            &[ToolCall {
                id: id.into(),
                name: "read".into(),
                arguments: json!({"path":filename}),
            }],
            &[ToolResult {
                tool_call_id: id.into(),
                content: result.into(),
                status: Some(ToolStatus::Success),
            }],
        )
    }

    #[test]
    fn ids_do_not_obscure_loops_but_new_results_and_user_input_reset_them() {
        let m = TaskBudget::default();
        observe(&m, "a", "a.rs", "one").unwrap();
        assert!(!m.repeat_warning());
        observe(&m, "b", "a.rs", "one").unwrap();
        assert!(m.repeat_warning());
        observe(&m, "c", "a.rs", "new").unwrap();
        assert!(!m.repeat_warning());
        observe(&m, "d", "a.rs", "new").unwrap();
        assert!(matches!(
            observe(&m, "e", "a.rs", "new"),
            Err(RunError::RepeatedTools(3))
        ));
        m.redirected();
        observe(&m, "f", "a.rs", "new").unwrap();
        assert_eq!(
            (m.usage().coding.reads, m.usage().coding.repeated_reads),
            (6, 3)
        );
        m.reset();
        observe(&m, "a", "a.rs", "new").unwrap();
        assert_eq!(
            (m.usage().coding.reads, m.usage().coding.repeated_reads),
            (1, 0)
        );
    }

    #[test]
    fn alternating_loops_and_followups_have_independent_stall_counters() {
        let m = TaskBudget::new(TaskLimits {
            stagnant_turns: 2,
            ..Default::default()
        });
        for f in ["a", "b", "a"] {
            observe(&m, f, f, f).unwrap();
        }
        assert!(matches!(
            observe(&m, "b", "b", "b"),
            Err(RunError::NoProgress(2))
        ));
        assert!(!m.observe_followup(false));
        assert!(!m.observe_followup(true));
        assert!(!m.observe_followup(false));
        assert!(m.observe_followup(false));
    }

    #[test]
    fn token_cap_clamps_output_prevents_new_requests_and_counts_estimates() {
        let m = TaskBudget::new(TaskLimits {
            tokens: 100,
            ..Default::default()
        });
        assert_eq!(m.begin(30, 4096).unwrap(), 70);
        m.charge(
            Some(baiji_ai::TokenUsage {
                input_tokens: 70,
                output_tokens: 20,
                cache_read_tokens: 9,
                cache_write_tokens: 2,
            }),
            30,
            "answer",
            None,
            &[],
        )
        .unwrap();
        let usage = m.usage();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (70, 20, 9, 2)
        );
        assert!(matches!(m.begin(12, 99), Err(RunError::TokenLimit(100))));
        assert_eq!(m.usage().tokens, 90);
        assert_eq!(m.usage().turns, 1);
        m.reset();
        m.charge(None, 9, "test", None, &[]).unwrap();
        assert!(m.usage().estimated && m.usage().tokens > 9);
        assert!(
            m.charge(
                Some(baiji_ai::TokenUsage {
                    input_tokens: 99,
                    ..Default::default()
                }),
                0,
                "",
                None,
                &[]
            )
            .is_err()
        );
    }
}
