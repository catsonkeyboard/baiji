//! Task-local counters. No paths, arguments, tool output or prompts in reports.
use crate::ToolStatus;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditIssue {
    Arguments,
    NotFound,
    Ambiguous,
    Conflict,
    Review,
    GroupAborted,
}

#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditFailures {
    pub arguments: u32,
    pub not_found: u32,
    pub ambiguous: u32,
    pub conflict: u32,
    pub review: u32,
    pub group_aborted: u32,
    pub denied: u32,
    pub interrupted: u32,
    pub other: u32,
}

impl EditFailures {
    pub fn total(self) -> u64 {
        [
            self.arguments,
            self.not_found,
            self.ambiguous,
            self.conflict,
            self.review,
            self.group_aborted,
            self.denied,
            self.interrupted,
            self.other,
        ]
        .into_iter()
        .map(u64::from)
        .sum()
    }
}

#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodingStats {
    pub reads: u32,
    pub repeated_reads: u32,
    pub read_tokens_saved: u64,
    pub successful_edits: u32,
    pub edit_failures: EditFailures,
}

impl CodingStats {
    pub(super) fn edit(&mut self, status: ToolStatus, issue: Option<EditIssue>) {
        let f = &mut self.edit_failures;
        let counter = match status {
            ToolStatus::Success => &mut self.successful_edits,
            s if s.is_denied() => &mut f.denied,
            ToolStatus::Cancelled | ToolStatus::Skipped => &mut f.interrupted,
            _ => match issue {
                Some(EditIssue::Arguments) => &mut f.arguments,
                Some(EditIssue::NotFound) => &mut f.not_found,
                Some(EditIssue::Ambiguous) => &mut f.ambiguous,
                Some(EditIssue::Conflict) => &mut f.conflict,
                Some(EditIssue::Review) => &mut f.review,
                Some(EditIssue::GroupAborted) => &mut f.group_aborted,
                None => &mut f.other,
            },
        };
        *counter = counter.saturating_add(1);
    }
}
