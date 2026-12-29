//! Short-lived changes to the next model request. Never mutate the tool
//! messages used by persistence, hooks, loop detection or recovery.
use baiji_ai::{Message, Role, ToolStatus};
use baiji_context::estimate_text_tokens;
use std::collections::HashSet;

const DUPLICATE: &str =
    "[Repeated read: the identical output appears in a later result in this turn.]";
const REVIEW: &str = "\n[Edit review] Check each file's actual result. Re-read the affected range, resolve the mismatch and retry only outstanding changes. Do not claim the edit succeeded.";
const DENIED: &str = "\n[Edit review] A change was denied. Respect the decision, report the incomplete work and do not retry it without new permission.";

#[derive(Default)]
pub(super) struct RequestView {
    duplicates: Vec<(usize, usize)>,
    feedback: Option<(usize, &'static str)>,
    coordination: Option<(usize, String)>,
    pub(super) saved: usize,
}

impl RequestView {
    pub fn inspect(messages: &[Message], start: usize, compact_reads: bool) -> Self {
        let mut view = Self::default();
        let mut seen = HashSet::new();
        for i in (start.saturating_add(1)..messages.len()).rev() {
            let msg = &messages[i];
            if msg.role == Role::User {
                break;
            }
            let (Some(results), Some(calls)) = (&msg.tool_results, &messages[i - 1].tool_calls)
            else {
                continue;
            };
            if i + 1 == messages.len() {
                use crate::subagent::runs::{Decision, Votes, review_id};
                let mut reviews = std::collections::BTreeMap::<&str, Votes>::new();
                let mut paths = HashSet::new();
                let mut shared = HashSet::new();
                let (mut count, mut passed, mut last) = (0, 0, 0);
                for (j, (call, result)) in calls.iter().zip(results).enumerate() {
                    if call.name != "task" || call.id != result.tool_call_id {
                        continue;
                    }
                    last = j;
                    if let Some(key) = review_id(&call.arguments) {
                        reviews.entry(key).or_default().observe(
                            (result.status == Some(ToolStatus::Success))
                                .then_some(result.content.as_str()),
                        );
                    }
                    count += 1;
                    passed += usize::from(result.status == Some(ToolStatus::Success));
                    for path in crate::subagent::runs::focus(&call.arguments).unwrap_or_default() {
                        if !paths.insert(path.clone()) {
                            shared.insert(path);
                        }
                    }
                }
                let mut note = String::new();
                if count > 1 && !paths.is_empty() {
                    note = format!(
                        "\n[Batch review] {passed}/{count} investigations succeeded. {} distinct requested files, {} shared. Reconcile shared findings against current files before editing. Report gaps and check each affected module. Respect denials and budget limits.",
                        paths.len(),
                        shared.len()
                    );
                }
                for (key, votes) in reviews.iter().take(8) {
                    let decision = match votes.decision() {
                        Decision::Disputed => "disputed",
                        Decision::Inconclusive => "inconclusive",
                        Decision::Rejected => "rejected",
                        Decision::Confirmed => "confirmed",
                    };
                    note.push_str(&format!(
                        "\n[Cross-check {key}] {decision} ({} pass, {} fail, {} missing).",
                        votes.pass, votes.fail, votes.missing
                    ));
                }
                if !reviews.is_empty() {
                    if reviews.len() > 8 {
                        note.push_str(" Additional review groups omitted.");
                    }
                    note.push_str(" Inspect original locations or run targeted checks for contradictions, objections or missing evidence. Never decide by majority. Report unresolved differences. Agreement alone is not verification.");
                }
                if !note.is_empty() {
                    view.coordination = Some((last, note));
                }
            }
            for (j, (result, call)) in results.iter().zip(calls).enumerate().rev() {
                if result.tool_call_id != call.id {
                    continue;
                }
                if i + 1 == messages.len() && matches!(call.name.as_str(), "edit" | "write") {
                    match result.status {
                        Some(status) if status.is_denied() => view.feedback = Some((j, DENIED)),
                        Some(ToolStatus::Failed) if view.feedback.is_none() => {
                            view.feedback = Some((j, REVIEW))
                        }
                        _ => {}
                    }
                }
                if compact_reads
                    && result.status == Some(ToolStatus::Success)
                    && matches!(
                        call.name.as_str(),
                        "read" | "grep" | "search" | "find" | "ls" | "imports"
                    )
                    && result.content.len() >= 1024
                    && !seen.insert((&call.name, &call.arguments, &result.content))
                {
                    view.duplicates.push((i, j));
                    view.saved += estimate_text_tokens(&result.content)
                        .saturating_sub(estimate_text_tokens(DUPLICATE));
                }
            }
        }
        view
    }

    pub fn estimate(&self, original: usize) -> usize {
        original
            .saturating_sub(self.saved)
            .saturating_add(
                self.coordination
                    .as_ref()
                    .map_or(0, |(_, note)| estimate_text_tokens(note)),
            )
            .saturating_add(
                self.feedback
                    .map_or(0, |(_, text)| estimate_text_tokens(text)),
            )
    }

    pub fn apply(&self, messages: &mut [Message]) {
        for &(i, j) in &self.duplicates {
            if let Some(results) = &mut messages[i].tool_results {
                results[j].content = DUPLICATE.to_owned();
            }
        }
        if let Some((index, note)) = &self.coordination
            && let Some(results) = messages.last_mut().and_then(|m| m.tool_results.as_mut())
        {
            results[*index].content.push_str(note);
        }
        if let Some((index, note)) = self.feedback
            && let Some(results) = messages.last_mut().and_then(|m| m.tool_results.as_mut())
        {
            results[index].content.push_str(note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_ai::{ToolCall, ToolResult};
    use serde_json::json;

    fn batch(name: &str, id: &str, path: &str, text: &str, status: ToolStatus) -> [Message; 2] {
        let mut a = Message::assistant("");
        a.tool_calls = Some(vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: json!({"path":path}),
        }]);
        let mut t = Message::tool("");
        t.tool_results = Some(vec![ToolResult {
            tool_call_id: id.into(),
            content: text.into(),
            status: Some(status),
        }]);
        [a, t]
    }

    #[test]
    fn only_identical_successful_reads_are_shared_within_the_current_request_chain() {
        let text = "数据".repeat(512);
        let mut original = Vec::new();
        for (name, id, path, body, status) in [
            ("read", "a", "a", &text[..], ToolStatus::Success),
            ("read", "b", "b", &text, ToolStatus::Success),
            ("read", "c", "a", &text, ToolStatus::Failed),
            ("write", "d", "a", &text, ToolStatus::Success),
            ("read", "e", "a", &text, ToolStatus::Success),
        ] {
            original.extend(batch(name, id, path, body, status));
        }
        assert!(
            RequestView::inspect(&original, 0, false)
                .duplicates
                .is_empty()
        );
        let mut request = original.clone();
        let view = RequestView::inspect(&original, 0, true);
        view.apply(&mut request);
        let body = |i: usize| &request[i].tool_results.as_ref().unwrap()[0].content;
        assert_eq!(body(1), DUPLICATE);
        for i in [3, 5, 7, 9] {
            assert_eq!(body(i), &text);
        }
        assert_eq!(original[1].tool_results.as_ref().unwrap()[0].content, text);
        assert_eq!(
            view.estimate(baiji_context::estimate_tokens(&original)),
            baiji_context::estimate_tokens(&request)
        );
        assert_eq!(view.duplicates.len(), 1);
        assert!(
            RequestView::inspect(&original, 2, true)
                .duplicates
                .is_empty()
        );
        original.insert(8, Message::user("new direction"));
        assert!(
            RequestView::inspect(&original, 0, true)
                .duplicates
                .is_empty()
        );
    }

    #[test]
    fn failed_edits_and_denials_get_different_transient_guidance() {
        for (status, note) in [
            (ToolStatus::Failed, REVIEW),
            (ToolStatus::DeniedByUser, DENIED),
        ] {
            let history = batch("edit", "a", "main.rs", "problem", status);
            let mut request = history.clone();
            RequestView::inspect(&request, 0, true).apply(&mut request);
            assert!(
                request[1].tool_results.as_ref().unwrap()[0]
                    .content
                    .ends_with(note)
            );
            assert_eq!(
                history[1].tool_results.as_ref().unwrap()[0].content,
                "problem"
            );
        }
    }
}
