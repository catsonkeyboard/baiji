//! AgentEvent 到 `run/event` 的转换
//!
//! 只做纯函数转换：把运行时事件变成桌宠能直接显示的 `event` 对象。
//! 摘要（summary）的写法见 `tool_summary` 与 `output_summary`。

use baiji_agent::AgentEvent;
use serde_json::{Value, json};

/// 摘要最多保留的字符数；超出的部分截断并补「…」
pub const SUMMARY_MAX_CHARS: usize = 120;

/// 取参数摘要时依次尝试的字段
const SUMMARY_FIELDS: [&str; 8] = [
    "command",
    "pattern",
    "query",
    "url",
    "path",
    "file_path",
    "description",
    "prompt",
];

/// 取文本里第一行非空内容（已去首尾空白），并说明它后面是否还有被丢掉的非空内容。
/// 只剩空行 / 空白的尾巴（比如末尾换行）不算丢内容。全是空白时返回 `None`。
fn first_line(text: &str) -> Option<(&str, bool)> {
    let mut lines = text.lines().map(str::trim);
    let first = lines.find(|line| !line.is_empty())?;
    let dropped = lines.any(|line| !line.is_empty());
    Some((first, dropped))
}

/// 按字符数（不是字节数）截断；截断或丢了后续行时，整条摘要以一个「…」结尾
/// （仍是一行，最多 `SUMMARY_MAX_CHARS + 1` 个字符，绝不出现两个「…」）。
fn clip(text: &str, dropped: bool) -> String {
    match text.char_indices().nth(SUMMARY_MAX_CHARS) {
        // 这一行本身超长：截断补的「…」已经表示省略，不再叠加
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None if dropped => format!("{text}…"),
        None => text.to_string(),
    }
}

/// 工具开始和审批请求的摘要。
///
/// 取参数里第一个有内容的字符串字段（顺序见 `SUMMARY_FIELDS`），
/// 只留第一行并去掉首尾空白，再截断；后面还有非空行、或第一行被截断时以「…」结尾，
/// 让桌宠知道内容被缩短了。一个字段都没有时用工具名。
pub fn tool_summary(name: &str, args: &Value) -> String {
    SUMMARY_FIELDS
        .iter()
        .filter_map(|field| args.get(field).and_then(Value::as_str))
        // 空串或全空白的字段不算有内容，继续看下一个字段
        .find_map(first_line)
        .map_or_else(|| name.to_string(), |(line, dropped)| clip(line, dropped))
}

/// 工具结束的摘要：输出里第一行非空内容，截断规则同 `tool_summary`
pub fn output_summary(output: &str) -> String {
    first_line(output)
        .map(|(line, dropped)| clip(line, dropped))
        .unwrap_or_default()
}

/// AgentEvent → `run/event` 的 `event` 对象；不转发的事件返回 `None`。
///
/// 每个变体都显式列出：以后 AgentEvent 新增变体，这里会编译失败，而不是被悄悄丢掉。
pub fn run_event(event: &AgentEvent) -> Option<Value> {
    match event {
        AgentEvent::TurnStarted { .. } => Some(json!({ "type": "turn_started" })),
        AgentEvent::TextDelta { text } => Some(json!({ "type": "text_delta", "text": text })),
        AgentEvent::StreamRestarted => Some(json!({ "type": "text_reset" })),
        AgentEvent::ToolStarted { id, name, args } => Some(json!({
            "type": "tool_started",
            "callId": id,
            "name": name,
            "summary": tool_summary(name, args),
        })),
        AgentEvent::ToolFinished {
            id,
            name,
            output,
            is_error,
            ..
        } => Some(json!({
            "type": "tool_finished",
            "callId": id,
            "name": name,
            "ok": !is_error,
            "summary": output_summary(output),
        })),
        AgentEvent::RunCompleted { answer } => {
            Some(json!({ "type": "completed", "answer": answer }))
        }
        AgentEvent::RunFailed { error } => Some(json!({ "type": "failed", "error": error })),
        AgentEvent::Interrupted => Some(json!({ "type": "cancelled" })),
        // 以下事件桌宠不需要：思考内容、历史落盘、用量、轮次结束
        AgentEvent::ReasoningDelta { .. }
        | AgentEvent::MessageCommitted { .. }
        | AgentEvent::RetryScheduled { .. }
        | AgentEvent::UsageReported { .. }
        | AgentEvent::TurnFinished { .. } => None,
    }
}

/// 这个 event 是否标志一次运行的结束（完成、失败或已取消）
#[cfg(test)]
pub fn is_terminal(event: &Value) -> bool {
    matches!(
        event.get("type").and_then(Value::as_str),
        Some("completed" | "failed" | "cancelled" | "paused")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_tool_summary_picks_the_first_meaningful_field() {
        assert_eq!(
            tool_summary("bash", &json!({"command": "ls -la\nrm x"})),
            "ls -la…"
        );
        assert_eq!(
            tool_summary("grep", &json!({"pattern": "foo", "path": "src"})),
            "foo"
        );
        assert_eq!(
            tool_summary("read", &json!({"path": "src/main.rs"})),
            "src/main.rs"
        );
        assert_eq!(
            tool_summary("websearch", &json!({"query": "rust tokio"})),
            "rust tokio"
        );
        assert_eq!(tool_summary("todo", &json!({"action": "add"})), "todo");
        let long: String = "长".repeat(200);
        let s = tool_summary("bash", &json!({ "command": long }));
        assert_eq!(s.chars().count(), 121);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn test_output_summary_takes_the_first_non_empty_line() {
        assert_eq!(output_summary("\n  total 8\nfile"), "total 8…");
        assert_eq!(output_summary("\n  total 8\n"), "total 8");
        assert_eq!(output_summary(""), "");
    }

    #[test]
    fn test_summary_marks_dropped_lines_with_a_single_ellipsis() {
        // 只有末尾换行 / 空白尾巴：没丢有意义的内容，不加「…」
        assert_eq!(output_summary("ls\n"), "ls");
        assert_eq!(output_summary("ls\n\n  \n"), "ls");
        assert_eq!(tool_summary("bash", &json!({"command": "ls\n"})), "ls");
        assert_eq!(tool_summary("bash", &json!({"command": "ls\r\n"})), "ls");
        // 中间隔着空行也算丢了后面的内容
        assert_eq!(output_summary("ls\n\nrm x"), "ls…");
        assert_eq!(
            tool_summary("bash", &json!({"command": "\n  ls -la\n\n  rm x"})),
            "ls -la…"
        );

        // 第一行恰好 120 个字符且后面还有内容：补一个「…」，共 121 个字符
        let exact = "a".repeat(SUMMARY_MAX_CHARS);
        let s = output_summary(&format!("{exact}\nmore"));
        assert_eq!(s, format!("{exact}…"));
        assert_eq!(s.chars().count(), SUMMARY_MAX_CHARS + 1);

        // 第一行本身超长且后面还有内容：仍然只有一个「…」
        let long = "长".repeat(200);
        for s in [
            output_summary(&format!("{long}\nmore")),
            tool_summary("bash", &json!({ "command": format!("{long}\nmore") })),
        ] {
            assert_eq!(s.chars().count(), SUMMARY_MAX_CHARS + 1, "{s}");
            assert_eq!(s.matches('…').count(), 1, "{s}");
            assert!(s.ends_with('…'));
            assert!(!s.contains('\n'));
        }
    }

    #[test]
    fn test_run_event_maps_each_variant() {
        use baiji_agent::AgentEvent as E;
        assert_eq!(
            run_event(&E::TurnStarted { turn: 1 }),
            Some(json!({"type": "turn_started"}))
        );
        assert_eq!(
            run_event(&E::TextDelta { text: "你".into() }),
            Some(json!({"type": "text_delta", "text": "你"}))
        );
        assert_eq!(
            run_event(&E::StreamRestarted),
            Some(json!({"type": "text_reset"}))
        );
        assert_eq!(
            run_event(&E::ToolStarted {
                id: "c1".into(),
                name: "bash".into(),
                args: json!({"command": "ls"})
            }),
            Some(json!({"type": "tool_started", "callId": "c1", "name": "bash", "summary": "ls"}))
        );
        assert_eq!(
            run_event(&E::ToolFinished {
                id: "c1".into(),
                name: "bash".into(),
                output: "\n total 8".into(),
                status: baiji_agent::ToolStatus::Success,
                is_error: false,
                duration_ms: 3,
                original_bytes: None,
                original_tokens: None
            }),
            Some(
                json!({"type": "tool_finished", "callId": "c1", "name": "bash", "ok": true, "summary": "total 8"})
            )
        );
        assert_eq!(
            run_event(&E::RunCompleted {
                answer: "好".into()
            }),
            Some(json!({"type": "completed", "answer": "好"}))
        );
        assert_eq!(
            run_event(&E::RunFailed {
                error: "坏了".into()
            }),
            Some(json!({"type": "failed", "error": "坏了"}))
        );
        assert_eq!(
            run_event(&E::Interrupted),
            Some(json!({"type": "cancelled"}))
        );
        assert_eq!(run_event(&E::ReasoningDelta { text: "x".into() }), None);
        assert_eq!(run_event(&E::TurnFinished { turn: 1 }), None);
        assert_eq!(
            run_event(&E::UsageReported {
                input_tokens: 1,
                output_tokens: 1
            }),
            None
        );
    }

    #[test]
    fn test_is_terminal() {
        for t in ["completed", "failed", "cancelled"] {
            assert!(is_terminal(&json!({"type": t})));
        }
        assert!(!is_terminal(&json!({"type": "text_delta"})));
    }

    #[test]
    fn test_tool_summary_skips_blank_fields_and_clips_at_the_limit() {
        // 空白字段不算，落到下一个字段
        assert_eq!(
            tool_summary("grep", &json!({"command": "  \n ", "pattern": "foo"})),
            "foo"
        );
        // 前导空行不影响：取第一行有内容的
        assert_eq!(tool_summary("bash", &json!({"command": "\n  ls"})), "ls");
        // 非字符串字段不算
        assert_eq!(tool_summary("x", &json!({"command": 1, "path": "p"})), "p");
        // 没有任何可用字段时用工具名
        assert_eq!(tool_summary("jobs", &json!({})), "jobs");
        assert_eq!(tool_summary("jobs", &json!(null)), "jobs");
        // 恰好 120 个字符不截断，121 个才截断
        let exact = "a".repeat(SUMMARY_MAX_CHARS);
        assert_eq!(output_summary(&exact), exact);
        assert_eq!(output_summary(&format!("{exact}a")), format!("{exact}…"));
    }

    #[test]
    fn test_run_event_marks_failed_tools() {
        use baiji_agent::AgentEvent as E;
        let event = run_event(&E::ToolFinished {
            id: "c2".into(),
            name: "read".into(),
            output: "[Error] no such file".into(),
            status: baiji_agent::ToolStatus::Failed,
            is_error: true,
            duration_ms: 1,
            original_bytes: None,
            original_tokens: None,
        })
        .unwrap();
        assert_eq!(event["ok"], json!(false));
        assert_eq!(event["summary"], json!("[Error] no such file"));
    }
}
