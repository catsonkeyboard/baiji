//! OpenAI Chat Completions 协议实现
//!
//! 对应 `POST {base_url}/v1/chat/completions`，
//! 兼容绝大多数 OpenAI 协议兼容服务（DeepSeek / GLM / Moonshot / vLLM 等）。

use crate::types::{ChatRequest, ChatResponse, Message, Role, StreamChunk, TokenUsage, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ========== 请求构造 ==========

#[derive(Debug, Serialize)]
pub struct ChatCompletionsRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ChatToolDef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// OpenAI 推理模型（o 系列 / gpt-5）拒绝 `max_tokens`，只认这个字段
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// 推理强度（o 系列 / gpt-5 等）；None 时不发送
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<&'static str>,
    pub stream: bool,
    /// 流式时请求在末尾附带 usage chunk
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
}

#[derive(Debug, Serialize)]
pub struct StreamOptions {
    pub include_usage: bool,
}

/// OpenAI 自家的推理模型：`o1` / `o3` / `o4-mini` / `gpt-5*`。
/// 只匹配裸 id——带厂商前缀的（OpenRouter 的 `openai/gpt-5`）由网关自行归一化。
pub(crate) fn uses_max_completion_tokens(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    let o_series = m
        .strip_prefix('o')
        .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()));
    o_series || m.starts_with("gpt-5")
}

#[derive(Debug, Serialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ChatContent>,
    /// 思考模型（DeepSeek / Kimi / GLM 等）在工具循环内要求回传
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ChatToolCallOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// 消息内容：没有图片时是纯字符串（与不支持图片之前的序列化逐字节相同），
/// 带图片时是内容块数组
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ChatContent {
    Text(String),
    Parts(Vec<ChatPart>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatPart {
    Text { text: String },
    ImageUrl { image_url: ChatImageUrl },
}

#[derive(Serialize)]
pub struct ChatImageUrl {
    /// `data:<mime>;base64,<data>`
    pub url: String,
}

/// 手写 Debug：url 里带着整张图片的 base64，只打印长度，
/// 防止包含它的请求被 `{:?}` 时把几 MB 的内容写进日志
impl std::fmt::Debug for ChatImageUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatImageUrl")
            .field("url_len", &self.url.len())
            .finish()
    }
}

impl ChatContent {
    /// user 消息的内容：有图片时文字在前、图片在后，文字为空就不加文字部分
    fn for_user(msg: &Message) -> Self {
        if msg.images.is_empty() {
            return Self::Text(msg.content.clone());
        }
        let mut parts = Vec::with_capacity(msg.images.len() + 1);
        if !msg.content.trim().is_empty() {
            parts.push(ChatPart::Text {
                text: msg.content.clone(),
            });
        }
        parts.extend(msg.images.iter().map(|image| ChatPart::ImageUrl {
            image_url: ChatImageUrl {
                url: image.data_url(),
            },
        }));
        Self::Parts(parts)
    }
}

#[derive(Debug, Serialize)]
pub struct ChatToolCallOut {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: &'static str,
    pub function: FunctionRef,
}

#[derive(Debug, Serialize)]
pub struct FunctionRef {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Serialize)]
pub struct ChatToolDef {
    #[serde(rename = "type")]
    pub tool_type: &'static str,
    pub function: FunctionDef,
}

#[derive(Debug, Serialize)]
pub struct FunctionDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub fn build_request(model: &str, request: &ChatRequest, stream: bool) -> ChatCompletionsRequest {
    let reasoning_model = uses_max_completion_tokens(model);
    ChatCompletionsRequest {
        model: model.to_string(),
        messages: convert_messages(&request.messages),
        tools: request.tools.as_ref().map(|tools| {
            tools
                .iter()
                .map(|t| ChatToolDef {
                    tool_type: "function",
                    function: FunctionDef {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        parameters: crate::schema::normalize(
                            &t.parameters,
                            &crate::schema::OPENAI_COMPATIBLE,
                        ),
                    },
                })
                .collect()
        }),
        max_tokens: request.max_tokens.filter(|_| !reasoning_model),
        max_completion_tokens: request.max_tokens.filter(|_| reasoning_model),
        // 这些模型只接受默认 temperature
        temperature: request.temperature.filter(|_| !reasoning_model),
        reasoning_effort: request.thinking.map(|level| level.effort()),
        stream,
        stream_options: stream.then_some(StreamOptions {
            include_usage: true,
        }),
    }
}

fn convert_messages(messages: &[Message]) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    let turn_start = crate::types::current_turn_start(messages);

    for (position, msg) in messages.iter().enumerate() {
        match msg.role {
            Role::System => out.push(ChatMessage {
                role: "system".to_string(),
                content: Some(ChatContent::Text(msg.content.clone())),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            }),
            Role::User => out.push(ChatMessage {
                role: "user".to_string(),
                content: Some(ChatContent::for_user(msg)),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            }),
            Role::Assistant => {
                // 纯工具调用轮次 content 为空，OpenAI 规范形式是省略（等价于 null）
                // 思考内容只在当前轮的工具循环内回传（见 current_turn_start）
                let reasoning_content = (position > turn_start && msg.tool_calls.is_some())
                    .then(|| {
                        msg.reasoning
                            .iter()
                            .flatten()
                            .map(|b| b.text.as_str())
                            .collect::<String>()
                    })
                    .filter(|text| !text.is_empty());
                out.push(ChatMessage {
                    role: "assistant".to_string(),
                    reasoning_content,
                    content: if msg.content.is_empty() {
                        None
                    } else {
                        Some(ChatContent::Text(msg.content.clone()))
                    },
                    tool_calls: msg.tool_calls.as_ref().map(|calls| {
                        calls
                            .iter()
                            .map(|c| ChatToolCallOut {
                                id: c.id.clone(),
                                call_type: "function",
                                function: FunctionRef {
                                    name: c.name.clone(),
                                    arguments: c.arguments.to_string(),
                                },
                            })
                            .collect()
                    }),
                    tool_call_id: None,
                });
            }
            Role::Tool => {
                if let Some(results) = &msg.tool_results {
                    for result in results {
                        out.push(ChatMessage {
                            role: "tool".to_string(),
                            reasoning_content: None,
                            content: Some(ChatContent::Text(result.content.clone())),
                            tool_calls: None,
                            tool_call_id: Some(result.tool_call_id.clone()),
                        });
                    }
                }
            }
        }
    }

    out
}

// ========== 非流式响应解析 ==========

#[derive(Debug, Deserialize)]
pub struct ChatCompletionsResponse {
    #[serde(default)]
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

#[derive(Debug, Deserialize)]
pub struct Choice {
    #[serde(default)]
    pub message: Option<ChoiceMessage>,
}

#[derive(Debug, Deserialize)]
pub struct ChoiceMessage {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCallIn>>,
}

#[derive(Debug, Deserialize)]
pub struct ToolCallIn {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<FunctionIn>,
}

#[derive(Debug, Deserialize)]
pub struct FunctionIn {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    /// OpenAI：prompt_tokens_details.cached_tokens
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// DeepSeek：prompt_cache_hit_tokens
    #[serde(default)]
    pub prompt_cache_hit_tokens: Option<u32>,
    /// Kimi 等：顶层 cached_tokens
    #[serde(default)]
    pub cached_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: Option<u32>,
}

impl Usage {
    /// 各厂商缓存命中字段的并集（prompt_tokens 已包含缓存部分）
    fn cached(&self) -> u32 {
        self.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens)
            .or(self.prompt_cache_hit_tokens)
            .or(self.cached_tokens)
            .unwrap_or(0)
    }

    fn to_token_usage(&self) -> TokenUsage {
        TokenUsage::from_openai(self.prompt_tokens, self.completion_tokens, self.cached())
    }
}

pub fn parse_response(resp: ChatCompletionsResponse) -> ChatResponse {
    let mut content = String::new();
    let mut tool_calls = Vec::new();

    if let Some(message) = resp.choices.into_iter().next().and_then(|c| c.message) {
        if let Some(text) = message.content {
            content.push_str(&text);
        }

        if let Some(calls) = message.tool_calls {
            for call in calls {
                if let Some(function) = call.function {
                    // arguments 在 Chat Completions 中是 JSON 字符串
                    let arguments = function
                        .arguments
                        .and_then(|args| serde_json::from_str(&args).ok())
                        .unwrap_or_else(|| serde_json::json!({}));
                    tool_calls.push(ToolCall {
                        id: call.id.unwrap_or_default(),
                        name: function.name.unwrap_or_default(),
                        arguments,
                    });
                }
            }
        }
    }

    ChatResponse {
        content,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        usage: resp.usage.as_ref().map(Usage::to_token_usage),
    }
}

// ========== 流式解析 ==========
//
// OpenAI 流式的 tool_calls 以 index 定位、分片到达（首片携带 id/name，
// 后续片只有 arguments 增量），且多个并行调用的分片可能交错。
// 按 index 缓冲，正文立即下发，流结束后按序交付工具。稀疏索引不需要为中间空位分配空间。

#[derive(Debug, Default)]
pub struct ChatStreamState {
    tools: std::collections::BTreeMap<u32, BufferedTool>,
    /// 最后一个 choice chunk 携带的 finish_reason（随 Done 一并发出）
    finish_reason: Option<String>,
    usage: Option<TokenUsage>,
    finished: bool,
}

#[derive(Debug, Default)]
struct BufferedTool {
    id: String,
    name: String,
    arguments: String,
}

impl ChatStreamState {
    /// 处理一条 SSE data。返回空 Vec 表示事件被忽略。
    pub fn process_data(&mut self, data: &str) -> Vec<StreamChunk> {
        if self.finished {
            return Vec::new();
        }

        if data.trim() == "[DONE]" {
            return self.finish();
        }

        let chunk: ChatStreamChunk = match serde_json::from_str(data) {
            Ok(c) => c,
            Err(e) => {
                // 帧解析失败 = 流不可信，立即终止（不再产出 Done 兜底）；
                // 与 runtime 对 Error 的致命处理保持一致，见 anthropic.rs 同处注释
                self.finished = true;
                return vec![StreamChunk::Error(format!("Parse error: {}", e))];
            }
        };

        if let Some(err) = chunk.error {
            self.finished = true;
            return vec![StreamChunk::Error(
                err.message
                    .unwrap_or_else(|| "Unknown API error".to_string()),
            )];
        }

        if let Some(usage) = chunk.usage {
            self.usage = Some(usage.to_token_usage());
        }

        let mut out = Vec::new();
        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason.filter(|r| !r.is_empty()) {
                self.finish_reason = Some(reason);
            }
            let Some(delta) = choice.delta else { continue };

            if let Some(text) = delta.reasoning_content
                && !text.is_empty()
            {
                out.push(StreamChunk::Reasoning(text));
            }
            if let Some(text) = delta.content
                && !text.is_empty()
            {
                out.push(StreamChunk::Content(text));
            }

            if let Some(fragments) = delta.tool_calls {
                let mut progressed = false;
                for fragment in fragments {
                    match self.absorb(fragment) {
                        Ok(changed) => progressed |= changed,
                        Err(reason) => {
                            self.finished = true;
                            self.tools.clear();
                            return vec![StreamChunk::Error(reason.into())];
                        }
                    }
                }
                if progressed {
                    out.push(StreamChunk::ToolInputProgress);
                }
            }
        }
        out
    }

    /// SSE 流终止（即使服务端未发 `[DONE]`）时的兜底 flush，避免缓冲的工具调用丢失
    pub fn process_end(&mut self) -> Vec<StreamChunk> {
        if self.finished {
            return Vec::new();
        }
        self.finish()
    }

    fn finish(&mut self) -> Vec<StreamChunk> {
        self.finished = true;
        let mut out = Vec::new();

        let tools = std::mem::take(&mut self.tools);
        for (i, mut tool) in tools {
            if tool.name.is_empty() {
                return vec![StreamChunk::Error("missing function name".into())];
            }
            if tool.id.is_empty() {
                tool.id = format!("call_{}", i);
            }
            out.push(StreamChunk::ToolCallStart {
                id: tool.id.clone(),
                name: tool.name,
            });
            out.push(StreamChunk::ToolCallArguments {
                id: tool.id,
                arguments: tool.arguments,
            });
        }
        if let Some(usage) = self.usage.take() {
            out.push(StreamChunk::Usage(usage));
        }
        if let Some(reason) = self.finish_reason.take() {
            out.push(StreamChunk::Stop(crate::types::StopReason::parse(&reason)));
        }
        out.push(StreamChunk::Done);
        out
    }

    fn absorb(&mut self, fragment: StreamToolCallFragment) -> Result<bool, &'static str> {
        let id = fragment.id.filter(|id| !id.is_empty());
        let by_id = id.as_ref().and_then(|id| {
            self.tools
                .iter()
                .find(|(_, tool)| &tool.id == id)
                .map(|(&i, _)| i)
        });
        let has_name = fragment
            .function
            .as_ref()
            .and_then(|f| f.name.as_deref())
            .is_some_and(|name| !name.is_empty());
        let index = match (fragment.index, by_id) {
            (Some(index), Some(found)) if index != found => {
                return Err("conflicting tool call index");
            }
            (Some(index), _) | (_, Some(index)) => index,
            (None, None) if id.is_none() && !has_name => {
                if self.tools.len() != 1 {
                    return Err("ambiguous tool argument fragment");
                }
                *self.tools.first_key_value().unwrap().0
            }
            (None, None) => match self.tools.last_key_value() {
                Some((&last, _)) => last.checked_add(1).ok_or("missing tool index")?,
                None => 0,
            },
        };
        let tool = self.tools.entry(index).or_default();
        let before = (tool.id.len(), tool.name.len(), tool.arguments.len());
        if let Some(id) = id {
            if !tool.id.is_empty() && tool.id != id {
                return Err("conflicting tool call id");
            }
            tool.id = id;
        }
        if let Some(function) = fragment.function {
            if let Some(name) = function.name.filter(|name| !name.is_empty()) {
                if !tool.name.is_empty() && tool.name != name {
                    return Err("conflicting function names");
                }
                tool.name = name;
            }
            if let Some(args) = function.arguments {
                tool.arguments.push_str(&args);
            }
        }
        Ok(before != (tool.id.len(), tool.name.len(), tool.arguments.len()))
    }
}

#[derive(Debug, Deserialize)]
struct ChatStreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    /// include_usage 时末尾 chunk 携带（此时 choices 为空）
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: Option<StreamDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    /// DeepSeek / Kimi / GLM / Qwen 用 reasoning_content，OpenRouter 用 reasoning
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<StreamToolCallFragment>>,
}

#[derive(Debug, Deserialize)]
struct StreamToolCallFragment {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<StreamFunctionFragment>,
}

#[derive(Debug, Deserialize)]
struct StreamFunctionFragment {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    #[serde(default)]
    message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ImagePart, Message, ThinkingLevel, ToolCall, ToolDefinition, ToolResult};
    use serde_json::json;

    fn image_msg() -> Message {
        Message::user_with_images("这是什么", vec![ImagePart::from_bytes("image/png", b"foo")])
    }

    #[test]
    fn test_user_images_become_image_url_parts() {
        let v = serde_json::to_value(&convert_messages(&[image_msg()])[0]).unwrap();
        assert_eq!(
            v["content"],
            json!([{"type": "text", "text": "这是什么"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,Zm9v"}}])
        );
        // 没有图片的消息：content 仍是字符串，序列化结果与改动前逐字节相同
        let plain = serde_json::to_value(&convert_messages(&[Message::user("hi")])[0]).unwrap();
        assert_eq!(plain["content"], json!("hi"));
        assert_eq!(
            serde_json::to_string(&convert_messages(&[Message::user("hi")])[0]).unwrap(),
            r#"{"role":"user","content":"hi"}"#
        );
    }

    #[test]
    fn test_debug_output_of_an_image_part_does_not_contain_the_base64() {
        let request = ChatRequest {
            messages: vec![image_msg()],
            ..sample_request()
        };
        let shown = format!("{:?}", build_request("gpt-4o", &request, false));
        assert!(!shown.contains("Zm9v"), "{shown}");
        // 仍然说得清有多长（"data:image/png;base64,Zm9v" 共 26 字节）
        assert!(shown.contains("ChatImageUrl { url_len: 26 }"), "{shown}");
    }

    #[test]
    fn test_an_image_with_empty_text_has_no_text_part() {
        let msg = Message::user_with_images("", vec![ImagePart::from_bytes("image/png", b"foo")]);
        let v = serde_json::to_value(&convert_messages(&[msg])[0]).unwrap();
        assert_eq!(
            v["content"],
            json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,Zm9v"}}])
        );
    }

    #[test]
    fn test_reasoning_effort_field() {
        // 启用：reasoning_effort 下发（对推理模型）
        let request = sample_request().with_thinking(Some(ThinkingLevel::Medium));
        let body = serde_json::to_value(build_request("o3", &request, true)).unwrap();
        assert_eq!(body["reasoning_effort"], "medium");

        // 未启用：字段不出现（非推理模型不接受该字段）
        let body = serde_json::to_value(build_request("gpt-4o", &sample_request(), true)).unwrap();
        assert!(body.get("reasoning_effort").is_none());
    }

    fn sample_request() -> ChatRequest {
        let mut messages = vec![Message::system("You are helpful")];
        messages.push(Message::user("grep for foo"));
        messages.push(Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "call_1".to_string(),
                name: "builtin__grep".to_string(),
                arguments: serde_json::json!({"pattern": "foo"}),
            }]),
            tool_results: None,
            reasoning: None,
            images: Vec::new(),
        });
        messages.push(Message {
            role: Role::Tool,
            content: String::new(),
            tool_calls: None,
            tool_results: Some(vec![ToolResult {
                status: None,
                tool_call_id: "call_1".to_string(),
                content: "src/main.rs:1:foo".to_string(),
            }]),
            reasoning: None,
            images: Vec::new(),
        });

        ChatRequest::new(messages)
            .with_tools(vec![ToolDefinition {
                name: "builtin__grep".to_string(),
                description: "Search files".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            }])
            .with_max_tokens(1024)
    }

    #[test]
    fn test_build_request_message_shapes() {
        let body = serde_json::to_value(build_request("gpt-4o", &sample_request(), true)).unwrap();

        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 1024);
        assert!(body.get("temperature").is_none());

        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages[0],
            serde_json::json!({"role": "system", "content": "You are helpful"})
        );
        assert_eq!(
            messages[1],
            serde_json::json!({"role": "user", "content": "grep for foo"})
        );

        // 纯工具调用轮次：content 省略，tool_calls 展开且 arguments 是 JSON 字符串
        let assistant = &messages[2];
        assert_eq!(assistant["role"], "assistant");
        assert!(assistant.get("content").is_none());
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        assert_eq!(assistant["tool_calls"][0]["type"], "function");
        assert_eq!(
            assistant["tool_calls"][0]["function"]["name"],
            "builtin__grep"
        );
        assert_eq!(
            assistant["tool_calls"][0]["function"]["arguments"],
            serde_json::json!(r#"{"pattern":"foo"}"#)
        );

        assert_eq!(
            messages[3],
            serde_json::json!({"role": "tool", "tool_call_id": "call_1", "content": "src/main.rs:1:foo"})
        );

        // 工具定义嵌套在 function 下
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "builtin__grep");
    }

    #[test]
    fn test_parse_response_with_tool_calls() {
        let raw = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Let me search",
                    "tool_calls": [{
                        "id": "call_9",
                        "type": "function",
                        "function": {"name": "builtin__grep", "arguments": "{\"pattern\":\"foo\"}"}
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        }"#;

        let resp: ChatCompletionsResponse = serde_json::from_str(raw).unwrap();
        let parsed = parse_response(resp);

        assert_eq!(parsed.content, "Let me search");
        let calls = parsed.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_9");
        assert_eq!(calls[0].name, "builtin__grep");
        assert_eq!(calls[0].arguments, serde_json::json!({"pattern": "foo"}));
        let usage = parsed.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 5));
    }

    #[test]
    fn sparse_tool_index_and_indexless_fragments_keep_their_ids() {
        let mut state = ChatStreamState::default();
        for data in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":4294967295,"id":"last","function":{"name":"read","arguments":"{"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"first","function":{"name":"ls"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"first","function":{"arguments":"{}"}}]}}]}"#,
        ] {
            assert_eq!(state.process_data(data), [StreamChunk::ToolInputProgress]);
        }
        assert_eq!(state.tools.len(), 2);
        let out = state.process_end();
        assert!(
            matches!(&out[1], StreamChunk::ToolCallArguments {id,arguments} if id=="first" && arguments=="{}")
        );
        assert!(
            matches!(&out[3], StreamChunk::ToolCallArguments {id,arguments} if id=="last" && arguments=="{}")
        );
    }

    #[test]
    fn ambiguous_fragment_does_not_flush_a_partial_batch() {
        let mut state = ChatStreamState::default();
        state.process_data(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read"}},{"index":1,"id":"b","function":{"name":"read"}}]}}]}"#);
        let out = state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{}"}}]}}]}"#,
        );
        assert!(matches!(out.as_slice(), [StreamChunk::Error(_)]));
        assert!(state.process_end().is_empty());
    }

    #[test]
    fn test_stream_buffers_tool_calls_until_done() {
        let mut state = ChatStreamState::default();

        // 文本增量应立即下发
        let chunks = state.process_data(r#"{"choices":[{"delta":{"content":"Hi"}}]}"#);
        assert_eq!(chunks, vec![StreamChunk::Content("Hi".to_string())]);

        // 工具调用分片：首片 id+name，随后两片 arguments 增量
        state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"builtin__grep","arguments":""}}]}}]}"#,
        );
        state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"pattern\""}}]}}]}"#,
        );
        let chunks = state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":\"foo\"}"}}]}}]}"#,
        );
        assert_eq!(chunks, [StreamChunk::ToolInputProgress]);
        assert!(state.process_data(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":""}}]}}]}"#).is_empty());

        // [DONE] 触发一次性下发，arguments 是完整 JSON 字符串
        let chunks = state.process_data("[DONE]");
        assert_eq!(
            chunks,
            vec![
                StreamChunk::ToolCallStart {
                    id: "call_a".to_string(),
                    name: "builtin__grep".to_string(),
                },
                StreamChunk::ToolCallArguments {
                    id: "call_a".to_string(),
                    arguments: r#"{"pattern":"foo"}"#.to_string(),
                },
                StreamChunk::Done,
            ]
        );
    }

    #[test]
    fn test_stream_end_without_done_marker_flushes() {
        let mut state = ChatStreamState::default();
        state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"builtin__read","arguments":"{}"}}]}}]}"#,
        );

        // 服务端未发 [DONE] 直接断流：process_end 兜底 flush
        let chunks = state.process_end();
        assert!(matches!(chunks[0], StreamChunk::ToolCallStart { .. }));
        assert!(matches!(chunks.last(), Some(StreamChunk::Done)));
    }

    #[test]
    fn test_stream_error_event() {
        let mut state = ChatStreamState::default();
        let chunks = state.process_data(
            r#"{"error":{"message":"Invalid API key","type":"invalid_request_error"}}"#,
        );

        assert_eq!(
            chunks,
            vec![StreamChunk::Error("Invalid API key".to_string())]
        );
    }

    #[test]
    fn test_stream_reports_length_finish_reason() {
        let mut state = ChatStreamState::default();
        state.process_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"write","arguments":"{\"path\":\"a"}}]}}]}"#,
        );
        state.process_data(r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#);
        let chunks = state.process_data("[DONE]");
        assert_eq!(
            &chunks[chunks.len() - 2..],
            &[
                StreamChunk::Stop(crate::types::StopReason::MaxTokens),
                StreamChunk::Done
            ]
        );
    }

    #[test]
    fn test_reasoning_models_use_max_completion_tokens() {
        let request = ChatRequest::new(vec![Message::user("hi")])
            .with_max_tokens(2048)
            .with_temperature(0.2);
        for model in ["gpt-5", "gpt-5-mini", "o3", "o4-mini", "o1-preview"] {
            let body = serde_json::to_value(build_request(model, &request, true)).unwrap();
            assert_eq!(body["max_completion_tokens"], 2048, "{model}");
            assert!(body.get("max_tokens").is_none(), "{model}");
            assert!(body.get("temperature").is_none(), "{model}");
        }
        for model in [
            "gpt-4o",
            "deepseek-chat",
            "glm-4.6",
            "openai/gpt-5",
            "olmo-2",
        ] {
            let body = serde_json::to_value(build_request(model, &request, true)).unwrap();
            assert_eq!(body["max_tokens"], 2048, "{model}");
            assert!(body.get("max_completion_tokens").is_none(), "{model}");
        }
        // 只有流式请求才带 stream_options
        let body = serde_json::to_value(build_request("gpt-4o", &request, true)).unwrap();
        assert_eq!(body["stream_options"]["include_usage"], true);
        let body = serde_json::to_value(build_request("gpt-4o", &request, false)).unwrap();
        assert!(body.get("stream_options").is_none());
    }

    #[test]
    fn test_stream_reasoning_and_usage() {
        let mut state = ChatStreamState::default();
        assert_eq!(
            state.process_data(r#"{"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#),
            vec![StreamChunk::Reasoning("hmm".to_string())]
        );
        // OpenRouter 的字段名
        assert_eq!(
            state.process_data(r#"{"choices":[{"delta":{"reasoning":"ok"}}]}"#),
            vec![StreamChunk::Reasoning("ok".to_string())]
        );
        state
            .process_data(r#"{"choices":[],"usage":{"prompt_tokens":900,"completion_tokens":30}}"#);
        let chunks = state.process_data("[DONE]");
        assert_eq!(
            chunks,
            vec![
                StreamChunk::Usage(TokenUsage {
                    input_tokens: 900,
                    output_tokens: 30,
                    ..Default::default()
                }),
                StreamChunk::Done
            ]
        );
    }

    #[test]
    fn test_stream_usage_reads_cached_tokens_per_vendor() {
        // prompt_tokens 已含缓存：input 不变，cache_read 取各厂商字段
        for usage in [
            r#"{"prompt_tokens":1000,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":800}}"#,
            r#"{"prompt_tokens":1000,"completion_tokens":5,"prompt_cache_hit_tokens":800,"prompt_cache_miss_tokens":200}"#,
            r#"{"prompt_tokens":1000,"completion_tokens":5,"cached_tokens":800}"#,
        ] {
            let mut state = ChatStreamState::default();
            state.process_data(&format!(r#"{{"choices":[],"usage":{usage}}}"#));
            let chunks = state.process_data("[DONE]");
            assert_eq!(
                chunks[0],
                StreamChunk::Usage(TokenUsage {
                    input_tokens: 1000,
                    output_tokens: 5,
                    cache_read_tokens: 800,
                    cache_write_tokens: 0,
                }),
                "{usage}"
            );
        }
    }

    #[test]
    fn test_reasoning_content_replayed_only_in_current_tool_loop() {
        let reasoning = Some(vec![crate::types::ReasoningBlock {
            text: "plan".to_string(),
            signature: None,
            redacted: None,
            id: None,
        }]);
        let call = Some(vec![ToolCall {
            id: "c1".to_string(),
            name: "grep".to_string(),
            arguments: serde_json::json!({}),
        }]);
        let messages = vec![
            Message::user("old"),
            Message {
                tool_calls: call.clone(),
                reasoning: reasoning.clone(),
                ..Message::assistant("")
            },
            Message {
                reasoning: reasoning.clone(),
                ..Message::assistant("old answer")
            },
            Message::user("new"),
            Message {
                tool_calls: call,
                reasoning,
                ..Message::assistant("")
            },
        ];
        let body = serde_json::to_value(build_request(
            "deepseek-chat",
            &ChatRequest::new(messages),
            true,
        ))
        .unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert!(msgs[1].get("reasoning_content").is_none(), "old turn");
        assert!(
            msgs[2].get("reasoning_content").is_none(),
            "final answers never replay"
        );
        assert_eq!(msgs[4]["reasoning_content"], "plan");
    }

    #[test]
    fn test_parse_failure_terminates_stream() {
        let mut state = ChatStreamState::default();
        let chunks = state.process_data("not valid json{{{");
        assert!(matches!(chunks.as_slice(), [StreamChunk::Error(_)]));
        assert!(state.process_data("[DONE]").is_empty());
        assert!(state.process_end().is_empty());
    }
}
