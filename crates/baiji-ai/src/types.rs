use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 消息角色
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// 一段模型思考内容（Anthropic thinking block / OpenAI 兼容的 reasoning_content）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    pub text: String,
    /// Anthropic 对 thinking block 的签名：回传时必须原样带上
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// 密文形式的思考：Anthropic `redacted_thinking.data`，
    /// 或 OpenAI Responses `reasoning.encrypted_content`（此时 `id` 为该 reasoning 项的 id）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<String>,
    /// OpenAI Responses reasoning 项的 id（`rs_*`）；回传时与密文配对
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// 一张随消息发送的图片：base64 内容只在内存里，序列化时整体跳过
#[derive(Clone)]
pub struct ImagePart {
    pub mime_type: String,
    /// 标准 base64（带补齐），Arc 让消息复制时不拷贝几 MB 的内容
    pub data: std::sync::Arc<str>,
}

/// 手写 Debug：只打印 MIME 类型和长度，绝不打印图片内容，
/// 防止 `{:?}` 把几 MB 的 base64 写进日志
impl std::fmt::Debug for ImagePart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePart")
            .field("mime_type", &self.mime_type)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// 消息内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_results: Option<Vec<ToolResult>>,
    /// assistant 的思考内容。思考模型在工具循环中要求把它回传
    /// （DeepSeek / Kimi 的 reasoning_content，Anthropic 兼容端点的 thinking block）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Vec<ReasoningBlock>>,
    /// 这一轮附带的图片（只有 User 消息会有）；永不序列化，落盘的历史里没有图片
    #[serde(skip)]
    pub images: Vec<ImagePart>,
}

/// 「当前轮」的起点：最后一条 User 消息的下标。思考内容只在其后的工具循环内回传——
/// 更早轮次的思考对模型无用，且部分厂商会因此报错（旧版 deepseek-reasoner 返回 400），
/// 换模型后旧签名也会失效。
///
/// 紧跟在 Tool 结果之后的 User 消息（运行中的 steering、收尾/空响应/续写提示等请求副本
/// 注入）不算新一轮：它们在 Anthropic 协议里会并入 tool_result 回合，请求仍处于工具循环
/// 中——若把它们当作轮次起点，循环里 assistant 的思考块会被丢掉，开启 thinking 时被 API 拒绝。
pub fn current_turn_start(messages: &[Message]) -> usize {
    let mut i = messages.len();
    while i > 0 {
        i -= 1;
        if messages[i].role != Role::User {
            continue;
        }
        // 这一串连续 User 消息的起点
        let mut run_start = i;
        while run_start > 0 && messages[run_start - 1].role == Role::User {
            run_start -= 1;
        }
        if run_start > 0 && messages[run_start - 1].role == Role::Tool {
            i = run_start;
            continue;
        }
        return i;
    }
    0
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: None,
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: None,
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls: None,
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        }
    }

    pub fn tool(content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: None,
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        }
    }

    /// 带图片的用户消息；图片只在内存里，不会被序列化
    pub fn user_with_images(content: impl Into<String>, images: Vec<ImagePart>) -> Self {
        Self {
            images,
            ..Self::user(content)
        }
    }

    pub fn with_tool_calls(mut self, tool_calls: Vec<ToolCall>) -> Self {
        self.tool_calls = Some(tool_calls);
        self
    }

    pub fn with_tool_results(mut self, tool_results: Vec<ToolResult>) -> Self {
        self.tool_results = Some(tool_results);
        self
    }
}

/// 工具调用
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// 工具执行的结构化结论。协议适配器仍按各厂商规范发送工具 ID 和正文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Success,
    Failed,
    DeniedByUser,
    DeniedByPolicy,
    DeniedByHook,
    Cancelled,
    TimedOut,
    Skipped,
}

impl ToolStatus {
    pub fn is_error(self) -> bool {
        self != Self::Success
    }
    pub fn is_denied(self) -> bool {
        matches!(
            self,
            Self::DeniedByPolicy | Self::DeniedByHook | Self::DeniedByUser
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failed => "failed",
            Self::DeniedByUser => "denied_by_user",
            Self::DeniedByPolicy => "denied_by_policy",
            Self::DeniedByHook => "denied_by_hook",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Skipped => "skipped",
        }
    }
}

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    /// 旧会话无此字段，仅在回放这些历史记录时回退到文本判断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolStatus>,
    pub tool_call_id: String,
    pub content: String,
}

/// 工具定义（用于告诉 LLM 有哪些工具可用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value, // JSON Schema
}

/// 思考级别（provider 推理强度）。
/// 请求级开关：`None` = 不发送任何思考相关字段（协议各自的默认行为）；
/// 各协议映射 — Anthropic `thinking.budget_tokens`、
/// OpenAI Chat `reasoning_effort`、OpenAI Responses `reasoning.effort`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
}

impl ThinkingLevel {
    /// 配置/命令字符串解析（大小写不敏感；off/none 由调用方在 Option 层处理）
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// Anthropic `thinking.budget_tokens`（API 要求 ≥1024 且 < max_tokens，
    /// 请求侧会在 max_tokens 不足时补足）
    pub fn budget_tokens(self) -> u32 {
        match self {
            Self::Minimal => 1024,
            Self::Low => 4096,
            Self::Medium => 8192,
            Self::High => 16384,
        }
    }

    /// OpenAI 系 effort 字符串（Chat `reasoning_effort` / Responses `reasoning.effort`）
    pub fn effort(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// 聊天请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub tools: Option<Vec<ToolDefinition>>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    /// 思考级别（None = 不启用，序列化时省略——serde 默认兼容旧配置/记录）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
}

impl ChatRequest {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            tools: None,
            max_tokens: None,
            temperature: None,
            thinking: None,
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolDefinition>) -> Self {
        self.tools = Some(tools);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// 设置思考级别（请求级；None 表示不启用）
    pub fn with_thinking(mut self, thinking: Option<ThinkingLevel>) -> Self {
        self.thinking = thinking;
        self
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }
}

/// 聊天响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub usage: Option<TokenUsage>,
}

/// Token 使用情况
///
/// `input_tokens` 已在各 provider 归一化为**本次请求的全部输入 token（含缓存命中）**：
/// Anthropic 协议的 `input_tokens` 不含缓存部分，需加上 cache_read + cache_creation；
/// OpenAI 协议的 `prompt_tokens` 本身已包含 cached_tokens，不能重复相加。
/// 上下文占用估算（压缩锚点、ctx 显示）因此对两类协议口径一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// 其中命中 provider 前缀缓存的输入 token（未上报 = 0）
    #[serde(default)]
    pub cache_read_tokens: u32,
    /// 其中写入缓存的输入 token（Anthropic cache_creation；未上报 = 0）
    #[serde(default)]
    pub cache_write_tokens: u32,
}

impl TokenUsage {
    /// Anthropic 口径：input 不含缓存 → 归一化为总输入
    pub fn from_anthropic(input: u32, output: u32, cache_read: u32, cache_write: u32) -> Self {
        Self {
            input_tokens: input.saturating_add(cache_read).saturating_add(cache_write),
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
        }
    }

    /// OpenAI 口径：prompt_tokens 已含 cached_tokens
    pub fn from_openai(prompt: u32, completion: u32, cached: u32) -> Self {
        Self {
            input_tokens: prompt,
            output_tokens: completion,
            cache_read_tokens: cached.min(prompt),
            cache_write_tokens: 0,
        }
    }
}

/// 模型停止生成的原因（各协议归一化）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// 正常结束
    EndTurn,
    /// 为调用工具而停止
    ToolUse,
    /// 触及 max_tokens：输出（含工具参数 JSON）可能被截断
    MaxTokens,
    /// 其它（内容过滤、stop sequence 等），保留原始值
    Other(String),
}

impl StopReason {
    /// 归一化 Anthropic `stop_reason` / OpenAI `finish_reason` / Responses `incomplete_details.reason`
    pub fn parse(raw: &str) -> Self {
        match raw {
            "end_turn" | "stop" | "stop_sequence" => Self::EndTurn,
            "tool_use" | "tool_calls" | "function_call" => Self::ToolUse,
            "max_tokens" | "length" | "max_output_tokens" | "model_context_window_exceeded" => {
                Self::MaxTokens
            }
            other => Self::Other(other.to_string()),
        }
    }
}

/// 流式响应块
#[derive(Debug, Clone, PartialEq)]
pub enum StreamChunk {
    /// 内容增量
    Content(String),
    /// A buffered call gained data. Never execute, render or persist this signal.
    ToolInputProgress,
    /// Activity from a provider that buffers its response until validation.
    ModelProgress,
    /// 工具调用开始
    ToolCallStart { id: String, name: String },
    /// 工具调用参数增量
    ToolCallArguments { id: String, arguments: String },
    /// 思考内容增量
    Reasoning(String),
    /// 当前思考块结束并附带签名（Anthropic）
    ReasoningSignature(String),
    /// 整块加密的思考（Anthropic redacted_thinking）
    ReasoningRedacted(String),
    /// OpenAI Responses 的 reasoning 输出项（密文 + 可选摘要）：工具循环内须原样回传
    ReasoningItem {
        id: String,
        encrypted_content: String,
        summary: String,
    },
    /// token 用量（可能多次出现，后到的覆盖先到的）
    Usage(TokenUsage),
    /// 停止原因（已知时在 `Done` 之前发出一次）
    Stop(StopReason),
    /// 流结束
    Done,
    /// 错误
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_result_msg() -> Message {
        Message {
            role: Role::Tool,
            content: String::new(),
            tool_calls: None,
            tool_results: Some(vec![ToolResult {
                status: None,
                tool_call_id: "t".into(),
                content: "r".into(),
            }]),
            reasoning: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn tool_result_status_is_optional_for_legacy_history() {
        let legacy = serde_json::json!({"tool_call_id":"c1","content":"old message"});
        let mut result: ToolResult = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(result.status, None);
        assert_eq!(serde_json::to_value(&result).unwrap(), legacy);
        result.status = Some(ToolStatus::DeniedByPolicy);
        let encoded = serde_json::to_value(&result).unwrap();
        assert_eq!(encoded["status"], "denied_by_policy");
        assert_eq!(
            serde_json::from_value::<ToolResult>(encoded)
                .unwrap()
                .status,
            result.status
        );
    }

    #[test]
    fn test_turn_start_skips_users_injected_inside_a_tool_loop() {
        let msgs = vec![
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
            Message::assistant(""),
            tool_result_msg(),
            Message::user("[system notice] empty response, continue"),
            Message::user("steering"),
        ];
        // 注入的两条 User 跟在 Tool 之后：轮次起点仍是 q2
        assert_eq!(current_turn_start(&msgs), 2);
        // 普通新问题（跟在 assistant 最终回答之后）照常开启新一轮
        let mut msgs = msgs;
        msgs.push(Message::assistant("done"));
        msgs.push(Message::user("q3"));
        assert_eq!(current_turn_start(&msgs), 8);
        assert_eq!(current_turn_start(&[]), 0);
    }

    #[test]
    fn test_thinking_level_parse_and_mapping() {
        assert_eq!(ThinkingLevel::parse("high"), Some(ThinkingLevel::High));
        assert_eq!(ThinkingLevel::parse("LOW"), Some(ThinkingLevel::Low));
        assert_eq!(
            ThinkingLevel::parse(" minimal "),
            Some(ThinkingLevel::Minimal)
        );
        // off/none 与未知值：由配置层在 Option 层处理（parse 返回 None）
        assert_eq!(ThinkingLevel::parse("off"), None);
        assert_eq!(ThinkingLevel::parse("bogus"), None);

        assert_eq!(ThinkingLevel::Minimal.budget_tokens(), 1024);
        assert_eq!(ThinkingLevel::High.budget_tokens(), 16384);
        assert_eq!(ThinkingLevel::Medium.effort(), "medium");

        // serde 小写；ChatRequest 缺省无 thinking（旧记录/旧配置兼容）
        assert_eq!(
            serde_json::to_string(&ThinkingLevel::Low).unwrap(),
            "\"low\""
        );
        let req: ChatRequest = serde_json::from_str(r#"{"messages":[]}"#).unwrap();
        assert_eq!(req.thinking, None);
        let req: ChatRequest =
            serde_json::from_str(r#"{"messages":[],"thinking":"high"}"#).unwrap();
        assert_eq!(req.thinking, Some(ThinkingLevel::High));
    }

    #[test]
    fn test_images_never_serialize_and_debug_hides_the_data() {
        let big = vec![b'x'; 4096];
        let msg =
            Message::user_with_images("看看这张图", vec![ImagePart::from_bytes("image/png", &big)]);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("images") && !json.contains("eHh4"), "{json}");
        let back: Message = serde_json::from_str(&json).unwrap();
        assert!(back.images.is_empty());
        let debug = format!("{msg:?}");
        assert!(
            debug.contains("image/png") && !debug.contains("eHh4"),
            "{debug}"
        );
        assert!(Message::user("hi").images.is_empty());
    }

    #[test]
    fn test_message_creation() {
        let msg = Message::user("Hello");
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.content, "Hello");
    }

    #[test]
    fn test_chat_request_builder() {
        let req = ChatRequest::new(vec![Message::user("Hello")])
            .with_max_tokens(100)
            .with_temperature(0.5);

        assert_eq!(req.max_tokens, Some(100));
        assert_eq!(req.temperature, Some(0.5));
    }
}
