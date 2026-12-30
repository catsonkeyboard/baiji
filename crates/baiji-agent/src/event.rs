//! Agent 运行时事件
//!
//! Runtime 等待接收端就绪后交付事件。调用方可以使用有界队列或直接处理，
//! UI / 持久化 / 扩展层消费它们以获得实时可观测性。

use baiji_ai::Message;
use serde_json::Value;

/// 顺序交付事件，允许慢消费者向上传递背压。保留无界发送端供已有调用方使用。
#[async_trait::async_trait]
pub trait EventSink: Send + Sync {
    async fn emit(&self, event: AgentEvent);

    /// Internal bookkeeping only. Never expose hook-rewritten paths in public events.
    fn file_target(&self, _call_id: &str, _path: Option<&str>) {}

    /// Invoked only after a complete draft write and its tool result are committed.
    /// Return a content-free checkpoint or brief correction advice.
    fn draft_checkpoint(&self, _path: &std::path::Path) -> Option<Result<String, &'static str>> {
        None
    }
}

#[async_trait::async_trait]
impl EventSink for tokio::sync::mpsc::UnboundedSender<AgentEvent> {
    async fn emit(&self, event: AgentEvent) {
        let _ = self.send(event);
    }
}

#[async_trait::async_trait]
impl EventSink for tokio::sync::mpsc::Sender<AgentEvent> {
    async fn emit(&self, event: AgentEvent) {
        let _ = self.send(event).await;
    }
}

/// 子代理只向父级返回最终摘要，不需要创建事件队列。
pub(crate) struct DiscardEvents;
#[async_trait::async_trait]
impl EventSink for DiscardEvents {
    async fn emit(&self, _: AgentEvent) {}
}

/// 运行时事件
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// 一次 LLM 轮次开始
    TurnStarted { turn: u32 },
    /// 流式文本增量
    TextDelta { text: String },
    /// 模型思考内容增量（思考模型在给出答案/调用工具前的推理；不计入最终答案）
    ReasoningDelta { text: String },
    /// 工具调用开始
    ToolStarted {
        id: String,
        name: String,
        args: Value,
    },
    /// 工具调用结束
    ToolFinished {
        id: String,
        name: String,
        output: String,
        status: crate::ToolStatus,
        is_error: bool,
        duration_ms: u64,
        /// 压缩前的原始字节数（上下文节省台账）
        original_bytes: Option<u64>,
        /// 压缩前的原始 token 估算（台账 token 口径）
        original_tokens: Option<u64>,
    },
    /// 一条新消息已进入对话历史（steering/assistant/tool）。
    /// 持久化层据此增量落盘，崩溃时不丢已完成的轮次
    MessageCommitted { message: Message },
    /// 清空当前回答的文本和思考增量。已确认的续写前缀随后通过 TextDelta 重放
    StreamRestarted,
    /// A transient provider failure is about to be retried within this turn.
    RetryScheduled {
        attempt: u32,
        delay_ms: u64,
        kind: &'static str,
    },
    /// 厂商上报的真实 token 用量（一次 LLM 调用）
    UsageReported {
        input_tokens: u32,
        output_tokens: u32,
    },
    /// 一次 LLM 轮次结束
    TurnFinished { turn: u32 },
    /// 整个运行完成
    RunCompleted { answer: String },
    /// 运行失败
    RunFailed { error: String },
    /// 用户取消（Escape）
    Interrupted,
}

impl AgentEvent {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::RunCompleted { .. } | Self::RunFailed { .. } | Self::Interrupted
        )
    }

    /// 事件的简短名称（用于日志/遥测）
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TurnStarted { .. } => "turn_started",
            Self::TextDelta { .. } => "text_delta",
            Self::ReasoningDelta { .. } => "reasoning_delta",
            Self::ToolStarted { .. } => "tool_started",
            Self::ToolFinished { .. } => "tool_finished",
            Self::MessageCommitted { .. } => "message_committed",
            Self::StreamRestarted => "stream_restarted",
            Self::RetryScheduled { .. } => "retry_scheduled",
            Self::UsageReported { .. } => "usage_reported",
            Self::TurnFinished { .. } => "turn_finished",
            Self::RunCompleted { .. } => "run_completed",
            Self::RunFailed { .. } => "run_failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_event_kind() {
        assert_eq!(AgentEvent::Interrupted.kind(), "interrupted");
        assert_eq!(
            AgentEvent::TextDelta { text: "x".into() }.kind(),
            "text_delta"
        );
        assert_eq!(
            AgentEvent::RunCompleted {
                answer: String::new()
            }
            .kind(),
            "run_completed"
        );
    }
}
