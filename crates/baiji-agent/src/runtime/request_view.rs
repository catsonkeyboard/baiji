//! Short-lived changes to the next model request. Never mutate the tool
//! messages used by persistence, hooks, loop detection or recovery.
use baiji_ai::{Message, Role, ToolStatus};
use baiji_context::estimate_text_tokens;
use std::collections::{HashMap, HashSet};

const DUPLICATE: &str =
    "[Repeated read: the identical output appears in a later result in this turn.]";
const REVIEW: &str = "\n[Edit review] Check which changes landed. Follow the specific error, retry only outstanding changes and avoid repeating the same failed arguments.";
const RECONSIDER: &str = "\n[Edit review] Another edit to this target failed. Stop replaying replacements. Inspect a small current range with read mode=versioned. Check the target and revision, then use a guarded line_range or a unique exact match. Do not overwrite the file to bypass a conflict. Report a blocker if you cannot establish the correct change.";
const DENIED: &str = "\n[Edit review] A change was denied. Respect the decision, report the incomplete work and do not retry it without new permission.";

#[derive(Default)]
pub(super) struct RequestView {
    replacements: HashMap<(usize, usize), String>,
    feedback: Option<(usize, &'static str)>,
    coordination: Option<(usize, String)>,
    pub(super) saved: usize,
}

impl RequestView {
    pub fn inspect(messages: &[Message], start: usize, compact_reads: bool) -> Self {
        let mut view = Self::default();
        let mut seen = HashSet::new();
        let mut failed_targets = std::collections::HashMap::new();
        let mut pages = super::read_pages::Pages::default();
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
                // Match actual failed calls by path, never by error text supplied by tools.
                if matches!(call.name.as_str(), "edit" | "write")
                    && let Some(path) = call.arguments["path"].as_str()
                {
                    if let Some(latest) = failed_targets.remove(path)
                        && result.status == Some(ToolStatus::Failed)
                        && !view.feedback.is_some_and(|(_, note)| note == DENIED)
                    {
                        view.feedback = Some((latest, RECONSIDER));
                    }
                    if i + 1 == messages.len() && result.status == Some(ToolStatus::Failed) {
                        failed_targets.insert(path, j);
                    }
                }
                if compact_reads
                    && result.status == Some(ToolStatus::Success)
                    && matches!(
                        call.name.as_str(),
                        "read" | "grep" | "search" | "find" | "ls" | "imports"
                    )
                    && result.content.len() >= 512
                {
                    let shorter = if !seen.insert((&call.name, &call.arguments, &result.content)) {
                        Some(DUPLICATE.to_owned())
                    } else {
                        pages.share(call, &result.content)
                    };
                    if let Some(text) = shorter {
                        let saving = estimate_text_tokens(&result.content)
                            .saturating_sub(estimate_text_tokens(&text));
                        if saving > 0 {
                            view.saved = view.saved.saturating_add(saving);
                            view.replacements.insert((i, j), text);
                        }
                    }
                }
            }
        }
        view
    }

    /// Codex exec replays the whole envelope on every request. Keep a
    /// soft window of successful lookups across runs, never touching edits,
    /// failures, expansions, or user messages. The three newest tool batches
    /// win even if they alone exceed the target. Spill failure is lossless.
    pub fn window_reads(&mut self, messages: &[Message], spill: &super::SpillFn) {
        const WINDOW: usize = 8192;
        let mut used = 0usize;
        let mut batches = 0;
        for i in (1..messages.len()).rev() {
            let (Some(results), Some(calls)) =
                (&messages[i].tool_results, &messages[i - 1].tool_calls)
            else {
                continue;
            };
            if messages[i].role != Role::Tool
                || messages[i - 1].role != Role::Assistant
                || calls.len() != results.len()
            {
                continue;
            }
            batches += 1;
            for (j, (call, result)) in calls.iter().zip(results).enumerate().rev() {
                let source = result.content.as_str();
                if call.id != result.tool_call_id
                    || result.status != Some(ToolStatus::Success)
                    || !matches!(
                        call.name.as_str(),
                        "read" | "search" | "grep" | "find" | "ls" | "imports"
                    )
                    || self.replacements.contains_key(&(i, j))
                {
                    continue;
                }
                let cost = estimate_text_tokens(source);
                used = used.saturating_add(cost);
                if batches <= 3
                    || used <= WINDOW
                    || source.len() < 2048
                    || baiji_context::contains_handle(source)
                {
                    continue;
                }
                let Some(handle) = spill(source) else {
                    continue;
                };
                let notice = format!(
                    "[Earlier {} result, {} bytes. Use expand ctx:{handle} for this snapshot or read again for current content.]",
                    call.name,
                    source.len()
                );
                let saving = cost.saturating_sub(estimate_text_tokens(&notice));
                if saving > 0 {
                    self.saved = self.saved.saturating_add(saving);
                    self.replacements.insert((i, j), notice);
                }
            }
        }
    }

    pub fn warn_repeated_reads(&mut self, messages: &[Message]) {
        let [.., assistant, tool] = messages else {
            return;
        };
        let (Some(calls), Some(results)) = (&assistant.tool_calls, &tool.tool_results) else {
            return;
        };
        if !calls.is_empty()
            && calls.len() == results.len()
            && calls.iter().zip(results).all(|(call, result)| {
                call.name == "read"
                    && call.id == result.tool_call_id
                    && result.status == Some(ToolStatus::Success)
            })
        {
            self.feedback = Some((
                results.len() - 1,
                "\n[Read review] This identical read batch is one repetition from the loop limit. Use the existing results, inspect a different relevant range only if needed, or explain the blocker.",
            ));
        }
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

    /// Build the request directly. Cloning the history and calling String::clone_from
    /// on older results would retain the capacity of every omitted payload.
    pub fn project(&self, history: &[Message], spare: usize) -> Vec<Message> {
        let mut messages = Vec::with_capacity(history.len() + spare);
        for (i, msg) in history.iter().enumerate() {
            if let Some(results) = &msg.tool_results
                && !self.replacements.is_empty()
            {
                let shortened = results
                    .iter()
                    .enumerate()
                    .map(|(j, r)| match self.replacements.get(&(i, j)) {
                        None => r.clone(),
                        Some(text) => baiji_ai::ToolResult {
                            status: r.status,
                            tool_call_id: r.tool_call_id.clone(),
                            content: text.clone(),
                        },
                    })
                    .collect();
                messages.push(Message {
                    role: msg.role,
                    content: msg.content.clone(),
                    tool_calls: msg.tool_calls.clone(),
                    tool_results: Some(shortened),
                    reasoning: msg.reasoning.clone(),
                    images: msg.images.clone(),
                });
            } else {
                messages.push(msg.clone());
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
        messages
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
    fn cold_reads_are_reversible_and_never_shorten_other_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().to_owned();
        let spill: super::super::SpillFn =
            std::sync::Arc::new(move |s| baiji_context::spill_to_store(&path, s));
        let mut history = vec![];
        for (i, (name, status)) in [
            ("read", ToolStatus::Success),
            ("grep", ToolStatus::Failed),
            ("write", ToolStatus::Success),
            ("expand", ToolStatus::Success),
            ("read", ToolStatus::DeniedByUser),
            ("imports", ToolStatus::Success),
            ("ls", ToolStatus::Success),
            ("search", ToolStatus::Success),
        ]
        .into_iter()
        .enumerate()
        {
            history.extend(batch(
                name,
                &i.to_string(),
                "file",
                &format!("fn work(ctx: &Context) // {i}{}", "内容".repeat(5000)),
                status,
            ));
        }
        history.push(Message::user("continue"));
        let mut view = RequestView::inspect(&history, history.len(), true);
        let unavailable: super::super::SpillFn = std::sync::Arc::new(|_| None);
        view.window_reads(&history, &unavailable);
        assert_eq!(view.saved, 0);
        view.window_reads(&history, &spill);
        assert_eq!(view.replacements.len(), 1);
        let request = view.project(&history, 0);
        let notice = &request[1].tool_results.as_ref().unwrap()[0].content;
        assert!(notice.capacity() < 256);
        let handle = notice
            .split_once("ctx:")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        assert_eq!(
            baiji_context::retrieve(tmp.path(), handle).unwrap(),
            history[1].tool_results.as_ref().unwrap()[0].content
        );
        assert_eq!(
            view.estimate(baiji_context::estimate_tokens(&history)),
            baiji_context::estimate_tokens(&request)
        );
        assert_eq!(
            serde_json::to_value(&request[2..]).unwrap(),
            serde_json::to_value(&history[2..]).unwrap()
        );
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
                .replacements
                .is_empty()
        );
        let view = RequestView::inspect(&original, 0, true);
        let request = view.project(&original, 0);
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
        assert_eq!(view.replacements.len(), 1);
        assert!(
            RequestView::inspect(&original, 2, true)
                .replacements
                .is_empty()
        );
        original.insert(8, Message::user("new direction"));
        assert!(
            RequestView::inspect(&original, 0, true)
                .replacements
                .is_empty()
        );
    }

    #[test]
    fn overlapping_pages_keep_latest_and_preserve_distinct_lines_and_revisions() {
        let page = |a, b| {
            (a..=b)
                .map(|n| format!("{n}\t{}", "长行".repeat(28)))
                .collect::<Vec<_>>()
                .join("\n")
        };
        for (revision, changed, compact) in [
            ("", false, true),
            ("", true, false),
            ("[revision r1_two]\n", false, false),
        ] {
            let mut left = page(1, 13);
            if !revision.is_empty() {
                left.insert_str(0, "[revision r1_one]\n");
            }
            let mut right = format!("{revision}{}", page(5, 10));
            if changed {
                right = right.replace("9\t长", "9\t短");
            }
            let mut history = Vec::new();
            for (id, start, text) in [("a", 1, &left), ("b", 5, &right)] {
                let [mut a, t] = batch("read", id, "a.rs", text, ToolStatus::Success);
                let mode = if revision.is_empty() {
                    "full"
                } else {
                    "versioned"
                };
                a.tool_calls.as_mut().unwrap()[0].arguments =
                    json!({"path":"a.rs","offset":start,"mode":mode});
                history.extend([a, t]);
            }
            let view = RequestView::inspect(&history, 0, true);
            let request = view.project(&history, 0);
            let result = |i: usize| &request[i].tool_results.as_ref().unwrap()[0].content;
            assert_eq!(result(3), &right);
            assert_eq!(result(1).contains("Repeated lines"), compact);
            assert!(
                result(1).starts_with(left.lines().next().unwrap()) && result(1).ends_with("长行")
            );
            assert_eq!(history[1].tool_results.as_ref().unwrap()[0].content, left);
            assert_eq!(
                view.estimate(baiji_context::estimate_tokens(&history)),
                baiji_context::estimate_tokens(&request)
            );
        }
    }

    #[test]
    fn recurring_failure_changes_advice_until_success_or_user_input() {
        let mut history = batch("edit", "e1", "a.rs", "failed", ToolStatus::Failed).to_vec();
        history.extend(batch("read", "r1", "a.rs", "read", ToolStatus::Success));
        history.extend(batch(
            "edit",
            "e2",
            "a.rs",
            "failed again",
            ToolStatus::Failed,
        ));
        let advice = |h: &[Message]| RequestView::inspect(h, 0, true).feedback.unwrap().1;
        assert_eq!(advice(&history), RECONSIDER);
        history.insert(2, Message::user("new instruction"));
        assert_eq!(advice(&history), REVIEW);
        history.extend(batch("edit", "e3", "a.rs", "ok", ToolStatus::Success));
        history.extend(batch(
            "edit",
            "e4",
            "a.rs",
            "new failure",
            ToolStatus::Failed,
        ));
        assert_eq!(advice(&history), REVIEW);
        history.extend(batch(
            "write",
            "w",
            "a.rs",
            "halt",
            ToolStatus::DeniedByUser,
        ));
        assert_eq!(advice(&history), DENIED);
    }

    #[test]
    fn failed_edits_and_denials_get_different_transient_guidance() {
        for (status, note) in [
            (ToolStatus::Failed, REVIEW),
            (ToolStatus::DeniedByUser, DENIED),
        ] {
            let history = batch("edit", "a", "main.rs", "problem", status);
            let request = RequestView::inspect(&history, 0, true).project(&history, 0);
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
