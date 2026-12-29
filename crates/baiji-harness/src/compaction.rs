//! 分层上下文压缩
//!
//! 替代简单截断：保留最近 N 轮完整对话，更早的轮次折叠为
//! 确定性摘要（提取每轮 user 问题 + assistant 首句/工具概要），
//! 以 `[Conversation Summary]` System 消息注入。
//! token 估算采用混合语言启发式（ASCII ~0.25/字符，CJK ~0.5/字符）。

use baiji_ai::{ChatRequest, Message, Role};

pub use baiji_context::{CompactionPolicy, anchored_estimate, estimate_tokens};
use baiji_context::{old_region_cutoff, same_turn};

/// 自动、手动和独立压缩共用切分与预算。保留区不会为了给摘要腾空间而缩短。
struct SummaryPlan {
    cutoff: usize,
    output: usize,
    transcript: usize,
}

impl SummaryPlan {
    fn new(messages: &[Message], policy: &CompactionPolicy) -> Option<Self> {
        let cutoff = old_region_cutoff(messages, policy.keep_recent_turns)?;
        if messages[..cutoff]
            .iter()
            .all(|m| previous_summary(m).is_some())
        {
            return None;
        }
        let budget = policy.max_estimated_tokens;
        let available = budget
            .saturating_sub(estimate_tokens(&messages[cutoff..]))
            .saturating_sub(baiji_context::estimate_text_tokens(SUMMARY_PREFIX) + 5);
        // 极小预算也要留下可读的目标和文件清单。预算是压缩触发线，保留轮次优先。
        let output = (budget / 4).min(available).clamp(256, 4096);
        let transcript = budget.saturating_sub(1536).clamp(1024, 8192);
        Some(Self {
            cutoff,
            output,
            transcript,
        })
    }

    fn over_budget(messages: &[Message], policy: &CompactionPolicy) -> Option<Self> {
        if estimate_tokens(messages) <= policy.max_estimated_tokens {
            return None;
        }
        Self::new(messages, policy)
    }

    async fn summarize(
        &self,
        messages: &[Message],
        provider: Option<&dyn baiji_ai::Provider>,
        sink: Option<&dyn baiji_agent::usage::UsageSink>,
    ) -> String {
        let older = &messages[..self.cutoff];
        let generated = match provider {
            Some(provider) => {
                let request = ChatRequest::new(vec![
                    Message::system(SUMMARIZE_PROMPT),
                    Message::user(transcript(older, self.transcript)),
                ])
                .with_max_tokens(self.output.min(1024) as u32);
                let input = estimate_tokens(&request.messages);
                let reply = provider.chat(request).await;
                if let (Ok(r), Some(sink)) = (&reply, sink) {
                    let usage = baiji_agent::TaskUsage::completion(
                        r.usage,
                        input,
                        &r.content,
                        r.tool_calls.as_deref(),
                        &[],
                    );
                    baiji_agent::usage::report(
                        sink,
                        baiji_agent::usage::Source::Summary,
                        provider,
                        baiji_agent::usage::Sample::Completion(usage),
                    );
                }
                match reply {
                    Ok(response) if !response.content.trim().is_empty() => Some(response.content),
                    Ok(_) => {
                        tracing::warn!("LLM compaction returned empty summary, falling back");
                        None
                    }
                    Err(e) => {
                        tracing::warn!(
                            "LLM compaction failed ({e}), falling back to deterministic summary"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        summarize_turns(older.chunk_by(same_turn), self.output, generated.as_deref())
    }
}

pub fn compact(messages: &mut Vec<Message>, policy: &CompactionPolicy) -> Option<String> {
    let plan = SummaryPlan::over_budget(messages, policy)?;
    let summary = summarize_turns(
        messages[..plan.cutoff].chunk_by(same_turn),
        plan.output,
        None,
    );
    Some(rebuild(messages, plan.cutoff, summary))
}

pub async fn compact_with_llm(
    provider: &dyn baiji_ai::Provider,
    messages: &mut Vec<Message>,
    policy: &CompactionPolicy,
) -> Option<String> {
    let plan = SummaryPlan::over_budget(messages, policy)?;
    let summary = plan.summarize(messages, Some(provider), None).await;
    Some(rebuild(messages, plan.cutoff, summary))
}

impl crate::AgentHarness {
    /// 先持久化摘要，再缩短内存历史，防止写失败后丢掉原文。
    pub(super) async fn compact_older_turns(&mut self) -> anyhow::Result<Option<String>> {
        let messages = &self.session.messages;
        let Some(plan) = SummaryPlan::new(messages, &self.compaction) else {
            return Ok(None);
        };
        let provider = self
            .llm_compaction
            .then(|| self.runtime.model_handle().summary_provider());
        let before = estimate_tokens(messages);
        let content = plan
            .summarize(messages, provider.as_deref(), self.runtime.usage_sink())
            .await;
        let record = crate::Record::Summary {
            content: content.clone(),
            kept_messages: Some(messages.len() - plan.cutoff),
        };
        self.store.append_locked(&self.session.meta.id, &record)?;
        self.last_context_tokens = None;
        self.invalidate_usage_anchor();
        let summary = rebuild(&mut self.session.messages, plan.cutoff, content);
        self.runtime
            .context_saved(before.saturating_sub(estimate_tokens(&self.session.messages)));
        Ok(Some(summary))
    }
}

const SUMMARIZE_PROMPT: &str = "\
Summarize the following conversation turns for an AI coding agent's memory. \
Preserve user goals, decisions, actions taken and unresolved questions. \
The application appends the file lists. Be concise (under 300 words), use bullet points, \
and write in the conversation's language.";

const OMISSION: &str = "\n[… details omitted, use recall for earlier messages …]\n";

/// 与共享估算器一致，以 1/4 token 为单位。在字符边界截断，优先保留最初目标和最近进展。
fn bounded(text: String, budget: usize) -> String {
    if baiji_context::estimate_text_tokens(&text) <= budget {
        return text;
    }
    let units = budget.saturating_sub(baiji_context::estimate_text_tokens(OMISSION) + 1) * 4;
    fn bytes_that_fit(chars: impl Iterator<Item = char>, mut units: usize) -> usize {
        let mut bytes = 0;
        for ch in chars {
            let cost = if ch.is_ascii() { 1 } else { 2 };
            if cost > units {
                break;
            }
            bytes += ch.len_utf8();
            units -= cost;
        }
        bytes
    }
    let head = bytes_that_fit(text.chars(), units / 3);
    let tail = text.len() - bytes_that_fit(text.chars().rev(), units - units / 3);
    format!("{}{}{}", &text[..head], OMISSION, &text[tail..])
}

/// 限制中间转录本大小，避免为整个长会话构造一份同样长的字符串。
fn push_line(body: &mut String, line: &str, budget: usize) {
    if !body.is_empty() {
        body.push('\n');
    }
    body.push_str(line);
    if body.len() > budget * 12 {
        *body = bounded(std::mem::take(body), budget);
    }
}

fn transcript(messages: &[Message], budget: usize) -> String {
    let mut body = String::new();
    for message in messages {
        match message.role {
            Role::System => {
                if let Some(previous) = previous_summary(message) {
                    push_line(&mut body, "Summary of even earlier conversation:", budget);
                    push_line(&mut body, previous, budget);
                }
            }
            Role::User | Role::Assistant => {
                let role = if message.role == Role::User {
                    "User"
                } else {
                    "Assistant"
                };
                push_line(
                    &mut body,
                    &format!("{role}: {}", truncate_chars(&message.content, 400)),
                    budget,
                );
                for call in message.tool_calls.iter().flatten() {
                    let path = call.arguments["path"].as_str().unwrap_or_default();
                    push_line(
                        &mut body,
                        &format!(
                            "Tool {} {}",
                            truncate_chars(&call.name, 80),
                            truncate_chars(path, 256)
                        ),
                        budget,
                    );
                }
            }
            Role::Tool => {}
        }
    }
    bounded(body, budget)
}

fn rebuild(messages: &mut Vec<Message>, cutoff: usize, summary: String) -> String {
    messages.splice(
        ..cutoff,
        [Message::system(format!("{SUMMARY_PREFIX}{summary}"))],
    );
    summary
}

/// 保留原有的拥有所有权的分组接口。压缩内部只借用切片。
pub fn group_into_turns(messages: &[Message]) -> Vec<Vec<Message>> {
    messages.chunk_by(same_turn).map(<[_]>::to_vec).collect()
}

const SUMMARY_PREFIX: &str = "[Conversation Summary]\n";

/// 若该消息是上一次压缩产生的摘要，返回摘要正文
pub(crate) fn previous_summary(message: &Message) -> Option<&str> {
    (message.role == Role::System)
        .then(|| message.content.strip_prefix(SUMMARY_PREFIX))
        .flatten()
}

/// 摘要尾部的文件清单行前缀（我们的固定格式，跨压缩解析续传）
const FILES_READ_PREFIX: &str = "Files read: ";
const FILES_MODIFIED_PREFIX: &str = "Files modified: ";
/// 单类文件清单上限（超出折叠计数）
const MAX_FILES_PER_KIND: usize = 30;

/// 两种摘要都从原始工具调用合并文件清单，不依赖模型恰好返回某种格式。
fn summarize_turns<'a>(
    turns: impl Iterator<Item = &'a [Message]>,
    budget: usize,
    generated: Option<&str>,
) -> String {
    let generated = generated.filter(|text| {
        text.lines().any(|line| {
            !line.trim().is_empty()
                && !line.starts_with(FILES_READ_PREFIX)
                && !line.starts_with(FILES_MODIFIED_PREFIX)
        })
    });
    let mut body = String::new();
    let mut read = FileList::default();
    let mut modified = FileList::default();

    for (i, turn) in turns.enumerate() {
        for message in turn {
            if let Some(prev) = previous_summary(message) {
                for line in prev.lines() {
                    if let Some(paths) = line.strip_prefix(FILES_READ_PREFIX) {
                        read.inherit(paths);
                    } else if let Some(paths) = line.strip_prefix(FILES_MODIFIED_PREFIX) {
                        modified.inherit(paths);
                    } else if generated.is_none() {
                        push_line(&mut body, line, budget);
                    }
                }
            }
            for call in message.tool_calls.iter().flatten() {
                let Some(path) = call.arguments["path"].as_str() else {
                    continue;
                };
                match call.name.as_str() {
                    "write" | "edit" => modified.add(path),
                    "read" | "grep" | "find" | "ls" | "search" | "imports" => read.add(path),
                    _ => {}
                }
            }
        }
        if generated.is_some() || turn.first().and_then(previous_summary).is_some() {
            continue;
        }
        let user = turn
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| truncate_chars(&m.content, 80))
            .unwrap_or_default();
        let assistant = turn
            .iter()
            .find(|m| m.role == Role::Assistant)
            .map(|m| {
                let first_line = truncate_chars(m.content.lines().next().unwrap_or(""), 100);
                match &m.tool_calls {
                    Some(calls) if !calls.is_empty() => {
                        let names: Vec<_> = calls
                            .iter()
                            .take(12)
                            .map(|c| truncate_chars(&c.name, 60))
                            .collect();
                        format!("{first_line} [used tools: {}]", names.join(", "))
                    }
                    _ => first_line,
                }
            })
            .unwrap_or_else(|| "(no response)".to_string());
        push_line(
            &mut body,
            &format!("Turn {}: user asked \"{user}\" -> {assistant}", i + 1),
            budget,
        );
    }

    if let Some(text) = generated {
        for line in text.lines() {
            if !line.starts_with(FILES_READ_PREFIX) && !line.starts_with(FILES_MODIFIED_PREFIX) {
                push_line(&mut body, line, budget);
            }
        }
    }
    let files = format!(
        "{}{}",
        read.render(FILES_READ_PREFIX, budget / 4),
        modified.render(FILES_MODIFIED_PREFIX, budget / 4)
    );
    let limit = budget.saturating_sub(baiji_context::estimate_text_tokens(&files) + 1);
    bounded(body, limit) + &files
}

#[derive(Default)]
struct FileList {
    paths: Vec<String>,
    omitted: usize,
}

impl FileList {
    fn add(&mut self, path: &str) {
        if path.is_empty() || self.paths.iter().any(|p| p == path) {
            return;
        }
        if self.paths.len() == MAX_FILES_PER_KIND || path.len() > 4096 {
            self.omitted = self.omitted.saturating_add(1);
        } else {
            self.paths.push(path.to_owned());
        }
    }

    fn inherit(&mut self, list: &str) {
        for path in list.split(", ").map(str::trim) {
            if let Some(extra) = path
                .strip_prefix("… +")
                .and_then(|s| s.strip_suffix(" more"))
                .and_then(|n| n.parse::<usize>().ok())
            {
                self.omitted = self.omitted.saturating_add(extra);
            } else {
                self.add(path);
            }
        }
    }

    fn render(mut self, prefix: &str, budget: usize) -> String {
        if self.paths.is_empty() && self.omitted == 0 {
            return String::new();
        }
        loop {
            let mut line = format!("\n{prefix}{}", self.paths.join(", "));
            if self.omitted > 0 {
                if !self.paths.is_empty() {
                    line.push_str(", ");
                }
                line.push_str(&format!("… +{} more", self.omitted));
            }
            if baiji_context::estimate_text_tokens(&line) <= budget || self.paths.is_empty() {
                return line;
            }
            self.paths.pop();
            self.omitted = self.omitted.saturating_add(1);
        }
    }
}

/// 按字符数截断（避免 panic 于多字节边界）
fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &s[..end]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_messages(turns: usize) -> Vec<Message> {
        let mut msgs = Vec::new();
        for i in 0..turns {
            msgs.push(Message::user(format!(
                "Question number {} about rust async programming",
                i + 1
            )));
            msgs.push(Message::assistant(format!(
                "Answer to question {} with a fairly detailed response covering several points.",
                i + 1
            )));
        }
        msgs
    }

    #[test]
    fn test_anchored_estimate() {
        let messages: Vec<Message> = (0..6)
            .flat_map(|i| {
                [
                    Message::user(format!("question {i} with padding")),
                    Message::assistant(format!("answer {i} with padding")),
                ]
            })
            .collect();
        let whole = estimate_tokens(&messages);
        let prefix = estimate_tokens(&messages[..4]);

        // 锚点在中间：总量 = 全量估算 + (usage − 前缀估算)
        let (total, offset) = anchored_estimate(&messages, prefix + 500, 4).unwrap();
        assert_eq!(offset, 500);
        assert_eq!(total, whole + 500);

        // 锚点在末尾（无新增）：总量 = usage，偏移 = usage − 全量估算
        let (total, offset) = anchored_estimate(&messages, whole, messages.len()).unwrap();
        assert_eq!(total, whole);
        assert_eq!(offset, 0);

        // usage 低于字符估算（启发式高估）：偏移饱和为 0，退回全量估算
        let (total, offset) = anchored_estimate(&messages, 1, 4).unwrap();
        assert_eq!(offset, 0);
        assert_eq!(total, whole);

        // 锚点越界（历史被压缩缩短）：None = 陈旧
        assert!(anchored_estimate(&messages, 100, messages.len() + 1).is_none());
    }

    #[test]
    fn test_no_compaction_under_limit() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 100_000,
            keep_recent_turns: 6,
        };
        let mut messages = make_messages(3);
        let before = messages.len();
        assert!(compact(&mut messages, &policy).is_none());
        assert_eq!(messages.len(), before);
    }

    #[test]
    fn compaction_retains_the_original_tail_allocations() {
        let mut messages = vec![
            Message::user("previous"),
            Message::assistant("response"),
            Message::user("current".repeat(10_000)),
        ];
        let before = messages[2].content.as_ptr();
        let policy = CompactionPolicy {
            max_estimated_tokens: 1,
            keep_recent_turns: 1,
        };
        compact(&mut messages, &policy).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].content.as_ptr(), before);
    }

    #[test]
    fn test_compaction_folds_old_turns() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 100,
            keep_recent_turns: 2,
        };
        let mut messages = make_messages(8);
        let summary = compact(&mut messages, &policy).expect("should compact");

        // [summary system] + 2 轮（4 条）
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0].role, Role::System);
        assert!(messages[0].content.contains("[Conversation Summary]"));
        assert!(summary.contains("Turn 1:"));
        assert!(summary.contains("user asked"));
        // 最近 2 轮保持原文
        assert!(messages.last().unwrap().content.contains("question 8"));
    }

    #[test]
    fn test_compaction_keeps_too_few_turns() {
        // 超限但轮次不足 keep_recent_turns：不压缩
        let policy = CompactionPolicy {
            max_estimated_tokens: 10,
            keep_recent_turns: 10,
        };
        let mut messages = make_messages(3);
        assert!(compact(&mut messages, &policy).is_none());
    }

    #[test]
    fn test_group_into_turns_with_tool_messages() {
        let messages = vec![
            Message::user("q1"),
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: Some(vec![baiji_ai::ToolCall {
                    id: "t1".into(),
                    name: "grep".into(),
                    arguments: serde_json::json!({}),
                }]),
                tool_results: None,
                reasoning: None,
                images: Vec::new(),
            },
            Message {
                role: Role::Tool,
                content: String::new(),
                tool_calls: None,
                tool_results: Some(vec![baiji_ai::ToolResult {
                    status: None,
                    tool_call_id: "t1".into(),
                    content: "match".into(),
                }]),
                reasoning: None,
                images: Vec::new(),
            },
            Message::assistant("done"),
            Message::user("q2"),
            Message::assistant("a2"),
        ];

        let turns = group_into_turns(&messages);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].len(), 4); // user + assistant + tool + assistant
        assert_eq!(turns[1].len(), 2);
    }

    #[test]
    fn test_estimate_tokens_mixed_language() {
        let english = vec![Message::user("Hello world this is english text")];
        let chinese = vec![Message::user("你好世界这是一段中文文本")];
        // 同等字符数下中文估算更高
        assert!(estimate_tokens(&chinese) >= estimate_tokens(&english) / 2);
        assert!(estimate_tokens(&english) > 0);
    }

    #[test]
    fn test_policy_for_context() {
        // 200k 窗口、8k 输出预留 → 132k
        assert_eq!(
            CompactionPolicy::for_context(200_000, 8_000).max_estimated_tokens,
            132_000
        );
        // 极小窗口不低于下限
        assert_eq!(
            CompactionPolicy::for_context(8_000, 8_000).max_estimated_tokens,
            16_000
        );
    }

    /// 构造一轮带工具调用的消息（assistant 携带 tool_calls，tool 角色带结果）
    fn tool_turn(user: &str, calls: &[(&str, &str)]) -> Vec<Message> {
        let mut turn = vec![Message::user(user)];
        turn.push(Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: Some(
                calls
                    .iter()
                    .map(|(name, path)| baiji_ai::ToolCall {
                        id: format!("t-{name}-{path}"),
                        name: name.to_string(),
                        arguments: serde_json::json!({ "path": path }),
                    })
                    .collect(),
            ),
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        });
        turn.push(Message {
            role: Role::Tool,
            content: String::new(),
            tool_calls: None,
            tool_results: Some(
                calls
                    .iter()
                    .map(|(name, path)| baiji_ai::ToolResult {
                        status: None,
                        tool_call_id: format!("t-{name}-{path}"),
                        content: "ok".into(),
                    })
                    .collect(),
            ),
            reasoning: None,
            images: Vec::new(),
        });
        turn
    }

    #[test]
    fn test_summary_includes_file_operations() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 10,
            keep_recent_turns: 1,
        };
        let mut msgs: Vec<Message> = vec![];
        for turn in [
            tool_turn(
                "读一下结构",
                &[("read", "src/main.rs"), ("grep", "src/lib")],
            ),
            tool_turn(
                "改一下",
                &[("edit", "src/main.rs"), ("write", "docs/new.md")],
            ),
            tool_turn("再看看", &[("bash", "ignored.rs")]),
        ] {
            msgs.extend(turn);
        }
        msgs.push(Message::user("final"));
        msgs.push(Message::assistant("done"));

        let summary = compact(&mut msgs, &policy).expect("should compact");
        // 读/改清单各归其位；bash 不解析；去重
        assert!(
            summary.contains("Files read: src/main.rs, src/lib"),
            "{summary}"
        );
        assert!(
            summary.contains("Files modified: src/main.rs, docs/new.md"),
            "{summary}"
        );
        assert!(!summary.contains("ignored.rs"), "{summary}");
    }

    #[test]
    fn test_file_lists_merge_across_compactions() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 10,
            keep_recent_turns: 1,
        };
        let mut msgs: Vec<Message> = tool_turn("first", &[("read", "a.rs")])
            .into_iter()
            .collect::<Vec<_>>();
        // 顶满轮次让首轮可折叠
        msgs.push(Message::user("pad"));
        msgs.push(Message::assistant("pad"));
        let first = compact(&mut msgs, &policy).expect("first compaction");
        assert!(first.contains("Files read: a.rs"), "{first}");

        // 新增一轮读了 b.rs，再次压缩：旧清单保留且合并新文件，不重复出现两行
        msgs.extend(tool_turn("second", &[("read", "b.rs")]));
        msgs.push(Message::user("pad2"));
        msgs.push(Message::assistant("pad2"));
        let second = compact(&mut msgs, &policy).expect("second compaction");
        assert!(second.contains("a.rs"), "{second}");
        assert!(second.contains("b.rs"), "{second}");
        assert_eq!(second.matches("Files read:").count(), 1, "{second}");
    }

    #[test]
    fn test_file_list_cap_folds_with_count() {
        let turns: Vec<Vec<Message>> = (0..40)
            .map(|i| tool_turn("q", &[("read", &format!("src/file{i:02}.rs"))]))
            .collect();
        let summary = summarize_turns(turns.iter().map(Vec::as_slice), 4096, None);
        assert!(summary.contains("… +10 more"), "{summary}");
        assert!(summary.contains("src/file00.rs"), "{summary}");
        assert!(summary.contains("src/file29.rs"), "{summary}");
        assert!(!summary.contains("src/file30.rs"), "{summary}");
    }

    #[test]
    fn test_summary_without_files_has_no_file_lines() {
        let summary = summarize_turns(
            std::iter::once(make_one_turn_no_tools().as_slice()),
            4096,
            None,
        );
        assert!(!summary.contains("Files read:"), "{summary}");
        // 占位实现：单轮无工具
        fn make_one_turn_no_tools() -> Vec<Message> {
            vec![Message::user("q"), Message::assistant("a")]
        }
    }

    #[test]
    fn bounded_transcript_and_provider_summary_keep_actions_and_recent_progress() {
        let mut messages = tool_turn("initial goal", &[("read", "lib.rs")]);
        for _ in 0..400 {
            messages.push(Message::user("中文中间内容".repeat(95)));
            messages.push(Message::assistant("progress".repeat(80)));
        }
        messages.extend(tool_turn("last change", &[("edit", "main.rs")]));
        let input = transcript(&messages, 1024);
        assert!(baiji_context::estimate_text_tokens(&input) <= 1024);
        assert!(
            input.contains("initial goal")
                && input.contains("last change")
                && input.contains("main.rs")
        );
        let huge = format!("initial goal {} final progress", "中".repeat(60_000));
        let summary = summarize_turns(messages.chunk_by(same_turn), 512, Some(&huge));
        assert!(baiji_context::estimate_text_tokens(&summary) <= 512);
        assert!(summary.contains("initial goal") && summary.contains("final progress"));
        assert!(
            summary.contains("Files read: lib.rs") && summary.contains("Files modified: main.rs")
        );
    }

    #[test]
    fn already_compacted_prefix_is_not_summarized_again() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 1,
            keep_recent_turns: 1,
        };
        let mut messages = make_messages(4);
        assert!(compact(&mut messages, &policy).is_some());
        let before = messages[0].content.clone();
        assert!(compact(&mut messages, &policy).is_none());
        assert_eq!(messages[0].content, before);
    }

    #[test]
    fn repeated_compaction_keeps_both_ends_but_bounds_summary_growth() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 6000,
            keep_recent_turns: 1,
        };
        let mut messages = vec![Message::user("initial goal"), Message::assistant("alpha")];
        for i in 0..600 {
            messages.push(Message::user(format!("round-{i} {}", "中".repeat(80))));
            messages.push(Message::assistant("a".repeat(100)));
            compact(&mut messages, &policy);
        }
        assert!(messages[0].content.contains("initial goal"));
        assert!(estimate_tokens(&messages) <= policy.max_estimated_tokens);
        assert!(messages.iter().any(|m| m.content.contains("round-598")));
    }

    #[test]
    fn test_second_compaction_keeps_first_summary() {
        let policy = CompactionPolicy {
            max_estimated_tokens: 1,
            keep_recent_turns: 1,
        };
        let mut msgs = vec![
            Message::user("first question about alpha"),
            Message::assistant("alpha answer"),
            Message::user("second question"),
            Message::assistant("second answer"),
        ];
        let first = compact(&mut msgs, &policy).unwrap();
        assert!(first.contains("alpha"));

        msgs.push(Message::user("third question"));
        msgs.push(Message::assistant("third answer"));
        let second = compact(&mut msgs, &policy).unwrap();

        // 第一次摘要的内容仍在，且没有被渲染成空的 "user asked \"\""
        assert!(second.contains("alpha"), "{second}");
        assert!(second.contains("second question"), "{second}");
        assert!(!second.contains("user asked \"\""), "{second}");
        // 只保留一条摘要消息
        let summaries = msgs
            .iter()
            .filter(|m| previous_summary(m).is_some())
            .count();
        assert_eq!(summaries, 1);
    }
}
