//! Local estimates only. Neither prompts nor tool output leave the harness.
use crate::{AgentHarness, compaction, stub};
use baiji_context::{estimate_text_tokens, estimate_tokens};

#[derive(Debug, Clone, Copy)]
pub struct ContextReport {
    pub system: usize,
    pub project: usize,
    pub schemas: usize,
    pub history: usize,
    pub results: usize,
    pub summaries: usize,
    pub stubs: usize,
    pub budget: usize,
    pub output_reserve: u32,
    pub compact_at: Option<usize>,
    pub keep_turns: usize,
    /// Compaction uses the historical usage anchor, which already includes
    /// provider overhead. Do not add it to the local component breakdown.
    pub compaction_load: usize,
}

impl ContextReport {
    pub fn total(&self, attachments: usize) -> usize {
        (self.system + self.project + self.schemas + self.history + self.results)
            .saturating_add(attachments)
    }

    pub fn remaining(&self, attachments: usize) -> Option<usize> {
        (self.budget != 0).then(|| self.budget.saturating_sub(self.total(attachments)))
    }
}

impl AgentHarness {
    pub fn context_report(&self) -> ContextReport {
        let messages = &self.session.messages;
        let history = estimate_tokens(messages);
        let project = self
            .project_instructions
            .as_deref()
            .map_or(0, estimate_text_tokens);
        let mut results = 0;
        let mut stubs = 0;
        for message in messages {
            if message.role == baiji_ai::Role::Tool && !message.content.is_empty() {
                results += estimate_text_tokens(&message.content);
            }
            for result in message.tool_results.iter().flatten() {
                results += estimate_text_tokens(&result.content);
                stubs += usize::from(result.content.starts_with(stub::STUB_PREFIX));
            }
        }
        let threshold = self.compaction.max_estimated_tokens;
        ContextReport {
            system: estimate_text_tokens(&self.system_prompt()).saturating_sub(project),
            project,
            schemas: self.runtime.tool_schema_tokens(),
            history: history.saturating_sub(results),
            results,
            summaries: messages
                .iter()
                .filter(|m| compaction::previous_summary(m).is_some())
                .count(),
            stubs,
            budget: self.context_budget(),
            output_reserve: self.runtime.max_tokens(),
            compact_at: (threshold != usize::MAX).then_some(threshold),
            keep_turns: self.compaction.keep_recent_turns,
            compaction_load: history.saturating_add(self.usage_offset()),
        }
    }

    pub(super) fn usage_offset(&self) -> usize {
        self.valid_usage_anchor()
            .map_or(0, |a| a.tokens.saturating_sub(a.estimated))
    }
}
