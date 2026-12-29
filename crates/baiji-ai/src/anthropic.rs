//! Anthropic Messages 协议实现
//!
//! 对应 `POST {base_url}/v1/messages`，SSE 流式。
//! 工具调用块按 index 顺序流式传输：
//! `content_block_start`(tool_use) 携带 id/name，随后
//! `content_block_delta`(input_json_delta) 按同一 index 增量下发参数。

use crate::provider::{Protocol, Provider};
use crate::sse::StreamState;
use crate::types::{
    ChatRequest, ChatResponse, ImagePart, Message, Role, StreamChunk, TokenUsage, ToolCall,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::stream::BoxStream;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// Anthropic API 版本
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Anthropic Provider
pub struct AnthropicProvider {
    client: Arc<Client>,
    base_url: String,
    api_key: String,
    model: String,
    pub(crate) vendor: Option<String>,
    /// 显式 prompt caching 断点（cache_control）。默认只对官方 api.anthropic.com 开启：
    /// 官方 API 不加断点就完全不缓存；第三方 Anthropic 兼容端点多为自动前缀缓存，
    /// 且未必接受该字段
    prompt_caching: bool,
}

impl AnthropicProvider {
    pub fn new(base_url: String, api_key: String, model: String) -> Self {
        let prompt_caching = reqwest::Url::parse(&base_url)
            .is_ok_and(|url| url.host_str() == Some("api.anthropic.com"));
        Self {
            client: Arc::new(crate::error::http_client()),
            base_url,
            api_key,
            model,
            vendor: None,
            prompt_caching,
        }
    }

    /// 覆盖 prompt caching 开关（测试 / 已知支持 cache_control 的兼容端点）
    pub fn with_prompt_caching(mut self, on: bool) -> Self {
        self.prompt_caching = on;
        self
    }

    /// 打上缓存断点（最多 4 个，这里用 3 个）：
    /// - system 末块：缓存 tools + system（tools 在缓存前缀中位于 system 之前）
    /// - 最后一条消息的末块：滚动断点，下一次请求从这里命中
    /// - 倒数第二条 user 消息的末块：工具循环里新增块较多时，保证仍落在 20 块回溯窗口内
    ///
    /// thinking / redacted_thinking 块不能带 cache_control，取其前最后一个可缓存块。
    fn apply_prompt_caching(body: &mut AnthropicRequest) {
        if let Some(SystemPrompt::Text(text)) = body.system.take() {
            body.system = Some(SystemPrompt::Blocks(vec![SystemBlock {
                block_type: "text",
                text,
                cache_control: Some(CacheControl::EPHEMERAL),
            }]));
        }
        // 滚动断点：最后一条消息 + 上一条 user 消息
        let last = body.messages.len().checked_sub(1);
        let prev_user = body
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "user")
            .map(|(i, _)| i)
            .rev()
            .find(|i| Some(*i) != last);
        for index in [last, prev_user].into_iter().flatten() {
            if let Some(block) = body.messages[index]
                .content
                .iter_mut()
                .rev()
                .find(|b| !matches!(b.block_type, "thinking" | "redacted_thinking"))
            {
                block.cache_control = Some(CacheControl::EPHEMERAL);
            }
        }
    }

    fn messages_url(&self) -> String {
        crate::provider::endpoint(&self.base_url, "/messages")
    }

    /// 转换消息格式为 Anthropic 格式。
    /// 多条 System 消息（如压缩摘要）以空行拼接为单个 system 字段。
    fn convert_messages(messages: &[Message]) -> (Option<SystemPrompt>, Vec<AnthropicMessage>) {
        let mut system_parts: Vec<String> = Vec::new();
        let mut anthropic_messages: Vec<AnthropicMessage> = Vec::new();
        let turn_start = crate::types::current_turn_start(messages);

        for (position, msg) in messages.iter().enumerate() {
            match msg.role {
                Role::System => system_parts.push(msg.content.clone()),
                // Anthropic 拒绝空/纯空白的 text block（400），必须跳过——
                // 文字为空且没有图片的消息整条跳过，有图片时只是不加文字块。
                // 内容顺序：每张图一个 image 块在前，文字块在后。
                // 相邻 user 消息（如 tool_result 轮后跟收尾提醒文本或带图片的提问）合并为
                // 同一 user 轮次——[tool_result…, image…, text] 是合法且语义等价的形态
                Role::User => {
                    let has_text = !msg.content.trim().is_empty();
                    if has_text || !msg.images.is_empty() {
                        let mut blocks: Vec<ContentBlock> =
                            msg.images.iter().map(ContentBlock::image).collect();
                        if has_text {
                            blocks.push(ContentBlock::text(&msg.content));
                        }
                        match anthropic_messages.last_mut() {
                            Some(last)
                                if last.role == "user"
                                    && last.content.first().is_some_and(|b| b.is_tool_result()) =>
                            {
                                last.content.extend(blocks);
                            }
                            _ => anthropic_messages.push(AnthropicMessage {
                                role: "user".to_string(),
                                content: blocks,
                            }),
                        }
                    }
                }
                Role::Assistant => {
                    let mut content = Vec::new();
                    // 当前轮工具循环内的 thinking block 原样回传，且必须排在最前
                    if position > turn_start && msg.tool_calls.is_some() {
                        // 带 id 的块来自 OpenAI Responses 协议，不属于本协议
                        for block in msg.reasoning.iter().flatten().filter(|b| b.id.is_none()) {
                            if let Some(data) = &block.redacted {
                                content.push(ContentBlock::redacted_thinking(data));
                            } else if !block.text.is_empty() {
                                content.push(ContentBlock::thinking(
                                    &block.text,
                                    block.signature.as_deref(),
                                ));
                            }
                        }
                    }
                    if !msg.content.trim().is_empty() {
                        content.push(ContentBlock::text(&msg.content));
                    }
                    if let Some(tool_calls) = &msg.tool_calls {
                        for tool_call in tool_calls {
                            content.push(ContentBlock::tool_use(
                                &tool_call.id,
                                &tool_call.name,
                                tool_call.arguments.clone(),
                            ));
                        }
                    }
                    if !content.is_empty() {
                        anthropic_messages.push(AnthropicMessage {
                            role: "assistant".to_string(),
                            content,
                        });
                    }
                }
                Role::Tool => {
                    if let Some(tool_results) = &msg.tool_results {
                        let blocks: Vec<ContentBlock> = tool_results
                            .iter()
                            .map(|tr| ContentBlock::tool_result(&tr.tool_call_id, &tr.content))
                            .collect();
                        anthropic_messages.push(AnthropicMessage {
                            role: "user".to_string(),
                            content: blocks,
                        });
                    }
                }
            }
        }

        (
            (!system_parts.is_empty()).then(|| SystemPrompt::Text(system_parts.join("\n\n"))),
            anthropic_messages,
        )
    }

    fn build_request_body(request: &ChatRequest, model: &str, stream: bool) -> AnthropicRequest {
        let (system, messages) = Self::convert_messages(&request.messages);

        // 思考级别：budget_tokens 必须严格小于 max_tokens——不足时补足 max_tokens
        let thinking = request.thinking.map(|level| AnthropicThinking {
            r#type: "enabled",
            budget_tokens: level.budget_tokens(),
        });
        let max_tokens = match &thinking {
            Some(t) => request
                .max_tokens
                .unwrap_or(4096)
                .max(t.budget_tokens + 1024),
            None => request.max_tokens.unwrap_or(4096),
        };
        // 启用 thinking 时 API 只接受默认 temperature（显式下发会被 400 拒绝），
        // 与 OpenAI 系推理模型的处理对齐（见 chat_completions.rs 同名逻辑）
        let temperature = match &thinking {
            Some(_) => None,
            None => request.temperature,
        };

        AnthropicRequest {
            model: model.to_string(),
            max_tokens,
            temperature,
            system,
            messages,
            tools: request.tools.as_ref().map(|tools| {
                tools
                    .iter()
                    .map(|t| AnthropicTool {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        input_schema: crate::schema::normalize(
                            &t.parameters,
                            &crate::schema::ANTHROPIC,
                        ),
                    })
                    .collect()
            }),
            thinking,
            stream,
        }
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        let mut body = Self::build_request_body(&request, &self.model, false);
        if self.prompt_caching {
            Self::apply_prompt_caching(&mut body);
        }

        let response = self
            .client
            .post(self.messages_url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .context("Failed to send request to Anthropic API")?;

        if !response.status().is_success() {
            return Err(crate::error::ApiError::from_response("Anthropic", response)
                .await
                .into());
        }

        let anthropic_response: AnthropicResponse = response
            .json()
            .await
            .context("Failed to parse Anthropic response")?;

        let mut content = String::new();
        let mut tool_calls = Vec::new();

        for block in anthropic_response.content {
            match block.block_type.as_str() {
                "text" => content.push_str(&block.text.unwrap_or_default()),
                "tool_use" => {
                    if let (Some(id), Some(name), Some(input)) = (block.id, block.name, block.input)
                    {
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments: input,
                        });
                    }
                }
                _ => {}
            }
        }

        Ok(ChatResponse {
            content,
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            usage: Some(TokenUsage::from_anthropic(
                anthropic_response.usage.input_tokens,
                anthropic_response.usage.output_tokens,
                anthropic_response.usage.cache_read_input_tokens,
                anthropic_response.usage.cache_creation_input_tokens,
            )),
        })
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamChunk>>> {
        let mut body = Self::build_request_body(&request, &self.model, true);
        if self.prompt_caching {
            Self::apply_prompt_caching(&mut body);
        }
        let url = self.messages_url();

        let response = self
            .client
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .with_context(|| format!("Failed to send streaming request to {}", url))?;

        if !response.status().is_success() {
            return Err(crate::error::ApiError::from_response("Anthropic", response)
                .await
                .into());
        }

        Ok(crate::sse::decode(
            response.bytes_stream(),
            StreamState::Anthropic(AnthropicStreamState::default()),
        ))
    }

    fn protocol(&self) -> Protocol {
        Protocol::Anthropic
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn serving_model(&self) -> (&str, &str) {
        (
            self.vendor
                .as_deref()
                .unwrap_or_else(|| self.provider_name()),
            crate::provider::display_model(&self.model, &self.api_key),
        )
    }
    fn provider_name(&self) -> &str {
        "anthropic"
    }
}

// ========== 流式状态机 ==========

/// Anthropic SSE 事件状态机：
/// - content_block_start(tool_use) → 记录 index→id 并下发 ToolCallStart
/// - content_block_delta(input_json_delta) → 按同一 index 下发 ToolCallArguments
/// - message_stop → Done
#[derive(Debug, Default)]
pub struct AnthropicStreamState {
    /// content block index → tool_use id
    block_ids: std::collections::BTreeMap<u32, String>,
    /// message_delta 携带的 stop_reason（message_stop 时随 Done 一并发出）
    stop_reason: Option<String>,
    usage: StreamUsage,
    finished: bool,
}

impl AnthropicStreamState {
    pub fn process_data(&mut self, data: &str) -> Vec<StreamChunk> {
        if self.finished {
            return Vec::new();
        }

        if data.trim() == "[DONE]" {
            return self.process_end();
        }
        let event: StreamEvent = match serde_json::from_str(data) {
            Ok(e) => e,
            Err(e) => {
                // 帧解析失败 = 流不可信（厂商协议变体或传输损坏），立即终止：
                // 置 finished 后不再产出任何 chunk（含 process_end 的 Done 兜底）。
                // 下游（runtime）本就把 Error 视为致命，这里让状态机与其一致；
                // 宁可显式失败也不静默丢帧——丢一帧 tool_use 会让后续参数错位。
                self.finished = true;
                return vec![StreamChunk::Error(format!("Parse error: {}", e))];
            }
        };

        match event.event_type.as_str() {
            "message_start" => {
                // 输入 token 数在 message_start，输出 token 数在 message_delta
                if let Some(usage) = event.message.and_then(|m| m.usage) {
                    self.usage.merge(usage);
                }
                Vec::new()
            }
            "content_block_start" => {
                if let Some(block) = event.content_block {
                    if block.block_type == "redacted_thinking" {
                        return block
                            .data
                            .map(|d| vec![StreamChunk::ReasoningRedacted(d)])
                            .unwrap_or_default();
                    }
                    if block.block_type == "tool_use" {
                        let (Some(id), Some(name)) = (block.id, block.name) else {
                            self.finished = true;
                            return vec![StreamChunk::Error("missing tool_use identity".into())];
                        };
                        let index = event.index.unwrap_or(self.block_ids.len() as u32);
                        if self.block_ids.insert(index, id.clone()).is_some() {
                            self.finished = true;
                            return vec![StreamChunk::Error("duplicate tool_use block".into())];
                        }
                        let mut out = vec![StreamChunk::ToolCallStart {
                            id: id.clone(),
                            name,
                        }];
                        if let Some(input) = block.input.filter(|v| {
                            !v.is_null() && !v.as_object().is_some_and(|o| o.is_empty())
                        }) {
                            out.push(StreamChunk::ToolCallArguments {
                                id,
                                arguments: input.to_string(),
                            });
                        }
                        return out;
                    }
                }
                Vec::new()
            }
            "content_block_delta" => {
                if let Some(delta) = event.delta {
                    match delta.delta_type.as_str() {
                        "text_delta" => match delta.text {
                            Some(text) if !text.is_empty() => vec![StreamChunk::Content(text)],
                            _ => Vec::new(),
                        },
                        "thinking_delta" => match delta.thinking {
                            Some(text) if !text.is_empty() => vec![StreamChunk::Reasoning(text)],
                            _ => Vec::new(),
                        },
                        "signature_delta" => match delta.signature {
                            Some(sig) if !sig.is_empty() => {
                                vec![StreamChunk::ReasoningSignature(sig)]
                            }
                            _ => Vec::new(),
                        },
                        "input_json_delta" => match delta.partial_json {
                            Some(json) if !json.is_empty() => {
                                let id = match event.index {
                                    Some(index) => self.block_ids.get(&index),
                                    None if self.block_ids.len() == 1 => {
                                        self.block_ids.values().next()
                                    }
                                    None => None,
                                };
                                let Some(id) = id.cloned() else {
                                    self.finished = true;
                                    return vec![StreamChunk::Error(
                                        "unmatched tool_use block".into(),
                                    )];
                                };
                                vec![StreamChunk::ToolCallArguments {
                                    id,
                                    arguments: json,
                                }]
                            }
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                }
            }
            "message_delta" => {
                if let Some(reason) = event.delta.and_then(|d| d.stop_reason) {
                    self.stop_reason = Some(reason);
                }
                if let Some(usage) = event.usage {
                    self.usage.merge(usage);
                }
                Vec::new()
            }
            "message_stop" => {
                self.finished = true;
                self.done_chunks()
            }
            "error" => {
                self.finished = true;
                let message = event
                    .error
                    .and_then(|e| e.message)
                    .unwrap_or_else(|| "Anthropic stream error".to_string());
                vec![StreamChunk::Error(message)]
            }
            _ => Vec::new(),
        }
    }

    /// SSE 流自然结束（即使未收到 message_stop）时的兜底
    pub fn process_end(&mut self) -> Vec<StreamChunk> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        self.done_chunks()
    }

    fn done_chunks(&mut self) -> Vec<StreamChunk> {
        let mut out = Vec::new();
        let usage = self.usage.normalized();
        if usage != TokenUsage::default() {
            out.push(StreamChunk::Usage(usage));
        }
        if let Some(reason) = self.stop_reason.take() {
            out.push(StreamChunk::Stop(crate::types::StopReason::parse(&reason)));
        }
        out.push(StreamChunk::Done);
        out
    }
}

// ========== Anthropic API 数据结构 ==========

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    model: String,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<SystemPrompt>,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicTool>>,
    /// 扩展思考（`thinking: {type: enabled, budget_tokens}`）；None 时不发送
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinking>,
    stream: bool,
}

/// system 字段：纯字符串，或带 cache_control 的文本块数组
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum SystemPrompt {
    Text(String),
    Blocks(Vec<SystemBlock>),
}

#[derive(Debug, Serialize)]
struct SystemBlock {
    #[serde(rename = "type")]
    block_type: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

/// prompt caching 断点（`{"type": "ephemeral"}`，默认 5 分钟 TTL）
#[derive(Debug, Clone, Copy, Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

impl CacheControl {
    const EPHEMERAL: Self = Self { kind: "ephemeral" };
}

/// Anthropic 扩展思考配置（type 恒为 enabled）
#[derive(Debug, Serialize)]
struct AnthropicThinking {
    r#type: &'static str,
    budget_tokens: u32,
}

#[derive(Debug, Serialize)]
struct AnthropicMessage {
    role: String,
    content: Vec<ContentBlock>,
}

#[derive(Debug, Serialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    block_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<Vec<ToolResultContent>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
    /// redacted_thinking 的密文
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,
    /// image 块的图片来源（base64）
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<ImageSource>,
    /// prompt caching 断点（仅官方端点，见 `apply_prompt_caching`）
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

/// image 块的 base64 来源（`{"type":"base64","media_type":…,"data":…}`）
#[derive(Serialize)]
struct ImageSource {
    #[serde(rename = "type")]
    source_type: &'static str,
    media_type: String,
    /// 不开 serde 的 `rc` 特性（那要改 Cargo.toml），手写序列化直接按字符串输出
    #[serde(serialize_with = "serialize_arc_str")]
    data: Arc<str>,
}

/// 手写 Debug：只打印 MIME 类型和 base64 的长度，绝不打印图片内容，
/// 防止包含它的请求被 `{:?}` 时把几 MB 的 base64 写进日志
impl std::fmt::Debug for ImageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageSource")
            .field("media_type", &self.media_type)
            .field("data_len", &self.data.len())
            .finish()
    }
}

fn serialize_arc_str<S: serde::Serializer>(
    value: &Arc<str>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value)
}

impl ContentBlock {
    /// 是否为 tool_result 块（相邻 user 消息合并判定用）
    fn is_tool_result(&self) -> bool {
        self.block_type == "tool_result"
    }

    fn thinking(text: &str, signature: Option<&str>) -> Self {
        Self {
            thinking: Some(text.to_string()),
            signature: signature.map(String::from),
            ..Self::empty("thinking")
        }
    }

    fn redacted_thinking(data: &str) -> Self {
        Self {
            data: Some(data.to_string()),
            ..Self::empty("redacted_thinking")
        }
    }

    fn empty(block_type: &'static str) -> Self {
        Self {
            block_type,
            text: None,
            id: None,
            name: None,
            input: None,
            tool_use_id: None,
            content: None,
            thinking: None,
            signature: None,
            data: None,
            source: None,
            cache_control: None,
        }
    }

    /// 图片块：内容在 `Arc` 里，这里只增加引用计数，不拷贝 base64
    fn image(part: &ImagePart) -> Self {
        Self {
            source: Some(ImageSource {
                source_type: "base64",
                media_type: part.mime_type.clone(),
                data: Arc::clone(&part.data),
            }),
            ..Self::empty("image")
        }
    }

    fn text(content: &str) -> Self {
        Self {
            block_type: "text",
            text: Some(content.to_string()),
            id: None,
            name: None,
            input: None,
            tool_use_id: None,
            content: None,
            thinking: None,
            signature: None,
            data: None,
            source: None,
            cache_control: None,
        }
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Self {
        Self {
            block_type: "tool_use",
            text: None,
            id: Some(id.to_string()),
            name: Some(name.to_string()),
            input: Some(input),
            tool_use_id: None,
            content: None,
            thinking: None,
            signature: None,
            data: None,
            source: None,
            cache_control: None,
        }
    }

    fn tool_result(tool_use_id: &str, content: &str) -> Self {
        Self {
            block_type: "tool_result",
            text: None,
            id: None,
            name: None,
            input: None,
            tool_use_id: Some(tool_use_id.to_string()),
            content: Some(vec![ToolResultContent {
                content_type: "text",
                text: content.to_string(),
            }]),
            thinking: None,
            signature: None,
            data: None,
            source: None,
            cache_control: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct ToolResultContent {
    #[serde(rename = "type")]
    content_type: &'static str,
    text: String,
}

#[derive(Debug, Serialize)]
struct AnthropicTool {
    name: String,
    description: String,
    input_schema: Value,
}

#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    content: Vec<ResponseContentBlock>,
    usage: AnthropicUsage,
}

#[derive(Debug, Deserialize)]
struct ResponseContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
    /// redacted_thinking 的密文
    #[serde(default)]
    data: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
    #[serde(default)]
    cache_read_input_tokens: u32,
    #[serde(default)]
    cache_creation_input_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct StreamEvent {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    delta: Option<StreamDelta>,
    #[serde(default)]
    content_block: Option<ResponseContentBlock>,
    #[serde(default)]
    error: Option<ApiError>,
    /// message_start 事件
    #[serde(default)]
    message: Option<StreamMessageStart>,
    /// message_delta 事件
    #[serde(default)]
    usage: Option<StreamUsage>,
}

#[derive(Debug, Deserialize)]
struct StreamMessageStart {
    #[serde(default)]
    usage: Option<StreamUsage>,
}

/// 流式事件里的 usage：字段可能缺失，全部宽松解析
#[derive(Debug, Default, Deserialize)]
struct StreamUsage {
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
    cache_read_input_tokens: Option<u32>,
    cache_creation_input_tokens: Option<u32>,
}

impl StreamUsage {
    // 增量只覆盖确实上报的字段，避免丢失 message_start 给出的缓存量。
    fn merge(&mut self, next: Self) {
        self.input_tokens = next.input_tokens.or(self.input_tokens);
        self.output_tokens = next.output_tokens.or(self.output_tokens);
        self.cache_read_input_tokens = next
            .cache_read_input_tokens
            .or(self.cache_read_input_tokens);
        self.cache_creation_input_tokens = next
            .cache_creation_input_tokens
            .or(self.cache_creation_input_tokens);
    }

    fn normalized(&self) -> TokenUsage {
        TokenUsage::from_anthropic(
            self.input_tokens.unwrap_or_default(),
            self.output_tokens.unwrap_or_default(),
            self.cache_read_input_tokens.unwrap_or_default(),
            self.cache_creation_input_tokens.unwrap_or_default(),
        )
    }
}

#[derive(Debug, Deserialize)]
struct StreamDelta {
    #[serde(rename = "type", default)]
    delta_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    /// message_delta 事件
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    #[serde(default)]
    message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ToolCall, ToolResult};
    use serde_json::json;

    fn image_msg() -> Message {
        Message::user_with_images("这是什么", vec![ImagePart::from_bytes("image/png", b"foo")])
    }

    #[test]
    fn test_user_images_become_base64_blocks_before_the_text() {
        let (_, msgs) = AnthropicProvider::convert_messages(&[image_msg()]);
        let v = serde_json::to_value(&msgs[0]).unwrap();
        assert_eq!(
            v["content"][0],
            json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "Zm9v"}})
        );
        assert_eq!(v["content"][1], json!({"type": "text", "text": "这是什么"}));
        // 没有图片的消息：序列化结果与改动前逐字节相同
        let (_, plain) = AnthropicProvider::convert_messages(&[Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(&plain[0]).unwrap(),
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})
        );
        assert_eq!(
            serde_json::to_string(&plain[0]).unwrap(),
            r#"{"role":"user","content":[{"type":"text","text":"hi"}]}"#
        );
    }

    #[test]
    fn test_debug_output_of_an_image_block_does_not_contain_the_base64() {
        let (_, msgs) = AnthropicProvider::convert_messages(&[image_msg()]);
        let shown = format!("{msgs:?}");
        assert!(!shown.contains("Zm9v"), "{shown}");
        // 仍然说得清是什么图片、多大
        assert!(
            shown.contains(r#"ImageSource { media_type: "image/png", data_len: 4 }"#),
            "{shown}"
        );
    }

    #[test]
    fn test_an_image_with_empty_text_is_not_skipped() {
        let msg = Message::user_with_images("", vec![ImagePart::from_bytes("image/png", b"foo")]);
        let (_, msgs) = AnthropicProvider::convert_messages(&[msg]);
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            serde_json::to_value(&msgs[0]).unwrap()["content"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // 没有图片时，空文字的 user 消息照旧跳过
        let (_, none) = AnthropicProvider::convert_messages(&[Message::user("  ")]);
        assert!(none.is_empty());
    }

    #[test]
    fn test_several_images_keep_their_order() {
        let msg = Message::user_with_images(
            "两张",
            vec![
                ImagePart::from_bytes("image/png", b"foo"),
                ImagePart::from_bytes("image/jpeg", b"fo"),
            ],
        );
        let (_, msgs) = AnthropicProvider::convert_messages(&[msg]);
        let v = serde_json::to_value(&msgs[0]).unwrap();
        assert_eq!(v["content"][0]["source"]["data"], "Zm9v");
        assert_eq!(v["content"][1]["source"]["media_type"], "image/jpeg");
        assert_eq!(v["content"][1]["source"]["data"], "Zm8=");
        assert_eq!(v["content"][2]["type"], "text");
    }

    #[test]
    fn test_images_merge_into_a_tool_result_turn() {
        // tool_result 轮之后紧跟带图片的 user 消息：图片块和文字块一起并进同一个 user 轮次
        let messages = vec![
            Message::user("hi"),
            Message {
                tool_calls: Some(vec![ToolCall {
                    id: "t1".to_string(),
                    name: "grep".to_string(),
                    arguments: json!({}),
                }]),
                ..Message::assistant("")
            },
            Message {
                tool_results: Some(vec![ToolResult {
                    status: None,
                    tool_call_id: "t1".to_string(),
                    content: "match".to_string(),
                }]),
                ..Message::tool("")
            },
            image_msg(),
        ];
        let (_, converted) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(converted.len(), 3);
        let kinds: Vec<&str> = converted[2].content.iter().map(|b| b.block_type).collect();
        assert_eq!(kinds, ["tool_result", "image", "text"]);
    }

    #[test]
    fn test_prompt_caching_breakpoint_skips_nothing_on_image_messages() {
        // 断点落在最后一个非思考块上：图片 + 文字时是文字块，只有图片时是图片块
        let breakpoint_kinds = |msg: Message| {
            let mut body = AnthropicProvider::build_request_body(
                &ChatRequest::new(vec![msg]),
                "claude-x",
                true,
            );
            AnthropicProvider::apply_prompt_caching(&mut body);
            let v = serde_json::to_value(&body).unwrap();
            v["messages"][0]["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| {
                    (
                        b["type"].as_str().unwrap().to_string(),
                        b.get("cache_control").is_some(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            breakpoint_kinds(image_msg()),
            [("image".to_string(), false), ("text".to_string(), true)]
        );
        assert_eq!(
            breakpoint_kinds(Message::user_with_images(
                "",
                vec![ImagePart::from_bytes("image/png", b"foo")]
            )),
            [("image".to_string(), true)]
        );
    }

    #[test]
    fn test_consecutive_user_text_merges_into_tool_result_turn() {
        // tool_result 轮后紧跟 user 文本（运行时收尾提醒的形态）：
        // 合并为同一 user 轮次 [tool_result, text]——合法且避免相邻同角色消息
        let mut messages = vec![Message::user("hi")];
        messages.push(Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "t1".to_string(),
                name: "grep".to_string(),
                arguments: serde_json::json!({}),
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
                tool_call_id: "t1".to_string(),
                content: "match".to_string(),
            }]),
            reasoning: None,
            images: Vec::new(),
        });
        messages.push(Message::user("[system notice] FINAL TURN"));

        let (_, converted) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(
            converted.len(),
            3,
            "notice merges into the tool-result turn"
        );
        let last = converted.last().unwrap();
        assert_eq!(last.role, "user");
        assert_eq!(last.content.len(), 2);
        assert_eq!(last.content[0].block_type, "tool_result");
        assert_eq!(last.content[1].block_type, "text");
        // 普通相邻两条 user 文本不合并（无 tool_result 语义）
        let (_, plain) =
            AnthropicProvider::convert_messages(&[Message::user("a"), Message::user("b")]);
        assert_eq!(plain.len(), 2, "no merging without tool_result blocks");
    }

    #[test]
    fn test_prompt_caching_defaults_to_official_endpoint_only() {
        let official = AnthropicProvider::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-x".into(),
        );
        assert!(official.prompt_caching);
        let compat = AnthropicProvider::new(
            "https://api.deepseek.com/anthropic".into(),
            "k".into(),
            "deepseek-chat".into(),
        );
        assert!(!compat.prompt_caching);
        let gateway = AnthropicProvider::new(
            "https://gateway.invalid/api.anthropic.com/v1/messages".into(),
            "test".into(),
            "model".into(),
        );
        assert!(!gateway.prompt_caching);
        assert_eq!(
            gateway.messages_url(),
            "https://gateway.invalid/api.anthropic.com/v1/messages"
        );
        assert!(compat.with_prompt_caching(true).prompt_caching);
    }

    #[test]
    fn test_prompt_caching_marks_system_and_rolling_breakpoints() {
        let messages = vec![
            Message::system("sys"),
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: Some(vec![ToolCall {
                    id: "tu_1".to_string(),
                    name: "grep".to_string(),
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
                tool_results: Some(vec![ToolResult {
                    status: None,
                    tool_call_id: "tu_1".to_string(),
                    content: "r".to_string(),
                }]),
                reasoning: None,
                images: Vec::new(),
            },
        ];
        let mut body =
            AnthropicProvider::build_request_body(&ChatRequest::new(messages), "claude-x", true);
        AnthropicProvider::apply_prompt_caching(&mut body);
        let body = serde_json::to_value(body).unwrap();

        assert_eq!(body["system"][0]["text"], "sys");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        let msgs = body["messages"].as_array().unwrap();
        let marked: Vec<usize> = msgs
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                m["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|b| b.get("cache_control").is_some())
            })
            .map(|(i, _)| i)
            .collect();
        // 最后一条（tool_result user 回合）+ 上一条 user 消息（q2）
        assert_eq!(marked, vec![2, 4], "{body:#}");
        assert_eq!(msgs[4]["content"][0]["type"], "tool_result");
        // 未开启时不出现 cache_control
        let plain = serde_json::to_value(AnthropicProvider::build_request_body(
            &ChatRequest::new(vec![Message::system("sys"), Message::user("q")]),
            "claude-x",
            true,
        ))
        .unwrap();
        assert_eq!(plain["system"], "sys");
        assert!(!plain.to_string().contains("cache_control"));
    }

    #[test]
    fn test_build_request_body_shapes() {
        let mut messages = vec![Message::system("Be helpful")];
        messages.push(Message::user("hi"));
        messages.push(Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "tu_1".to_string(),
                name: "grep".to_string(),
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
                tool_call_id: "tu_1".to_string(),
                content: "a.rs:1:foo".to_string(),
            }]),
            reasoning: None,
            images: Vec::new(),
        });

        let request = ChatRequest::new(messages).with_max_tokens(1024);
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", true,
        ))
        .unwrap();

        assert_eq!(body["model"], "claude-x");
        assert_eq!(body["system"], "Be helpful");
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["stream"], true);
        // 纯工具调用的 assistant 回合不得带空 text block（Anthropic 返回 400）
        let assistant = &body["messages"][1];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["content"].as_array().unwrap().len(), 1);
        assert_eq!(assistant["content"][0]["type"], "tool_use");
        // 工具结果作为 user 消息的 tool_result 块
        let last = &body["messages"][2];
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"][0]["type"], "tool_result");
        assert_eq!(last["content"][0]["tool_use_id"], "tu_1");
    }

    #[test]
    fn test_thinking_in_request_body() {
        use crate::types::ThinkingLevel;
        let messages = vec![Message::user("hi")];

        // 启用：budget_tokens 下发，max_tokens 补足到 budget + 1024（API 要求 budget < max_tokens）
        let request = ChatRequest::new(messages.clone()).with_thinking(Some(ThinkingLevel::High));
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", false,
        ))
        .unwrap();
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 16384);
        assert_eq!(body["max_tokens"], 16384 + 1024);

        // 已有更大的 max_tokens 时保持不变
        let request = ChatRequest::new(messages.clone())
            .with_max_tokens(32768)
            .with_thinking(Some(ThinkingLevel::Medium));
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", false,
        ))
        .unwrap();
        assert_eq!(body["max_tokens"], 32768);
        assert_eq!(body["thinking"]["budget_tokens"], 8192);

        // 未启用：字段整个不出现
        let request = ChatRequest::new(messages);
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", false,
        ))
        .unwrap();
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn test_thinking_drops_temperature() {
        // 启用 thinking 时显式 temperature 必须丢弃（API 只接受默认值，否则 400）
        use crate::types::ThinkingLevel;
        let request = ChatRequest::new(vec![Message::user("hi")])
            .with_temperature(0.7)
            .with_thinking(Some(ThinkingLevel::Low));
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", false,
        ))
        .unwrap();
        assert!(body.get("temperature").is_none(), "thinking on: dropped");

        // 未启用 thinking 时 temperature 正常下发（f32 精度用近似比较）
        let request = ChatRequest::new(vec![Message::user("hi")]).with_temperature(0.7);
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &request, "claude-x", false,
        ))
        .unwrap();
        let kept = body["temperature"].as_f64().expect("temperature kept");
        assert!((kept - 0.7).abs() < 1e-6, "thinking off: kept, got {kept}");
    }

    #[test]
    fn test_parse_chat_response() {
        let raw = r#"{
            "content": [
                {"type": "text", "text": "Answer"},
                {"type": "tool_use", "id": "tu_1", "name": "grep", "input": {"pattern": "foo"}}
            ],
            "usage": {"input_tokens": 3, "output_tokens": 7}
        }"#;
        let resp: AnthropicResponse = serde_json::from_str(raw).unwrap();

        let mut content = String::new();
        let mut tool_calls = Vec::new();
        for block in resp.content {
            match block.block_type.as_str() {
                "text" => content.push_str(&block.text.unwrap_or_default()),
                "tool_use" => tool_calls.push(ToolCall {
                    id: block.id.unwrap(),
                    name: block.name.unwrap(),
                    arguments: block.input.unwrap(),
                }),
                _ => {}
            }
        }
        assert_eq!(content, "Answer");
        assert_eq!(tool_calls[0].id, "tu_1");
    }

    #[test]
    fn sparse_tool_blocks_and_inline_arguments_preserve_identity() {
        let mut state = AnthropicStreamState::default();
        let chunks = state.process_data(r#"{"type":"content_block_start","index":4294967295,"content_block":{"type":"tool_use","id":"a","name":"read","input":{"path":"a"}}}"#);
        assert_eq!(state.block_ids.len(), 1);
        assert_eq!(
            chunks[1],
            StreamChunk::ToolCallArguments {
                id: "a".into(),
                arguments: r#"{"path":"a"}"#.into()
            }
        );
        let unknown = state.process_data(r#"{"type":"content_block_delta","index":10,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#);
        assert!(matches!(unknown.as_slice(), [StreamChunk::Error(_)]));
        assert!(state.process_end().is_empty());
    }

    #[test]
    fn partial_usage_updates_preserve_cache_and_input_fields() {
        let mut state = AnthropicStreamState::default();
        state.process_data(r#"{"type":"message_start","message":{"usage":{"input_tokens":13,"cache_read_input_tokens":900}}}"#);
        state.process_data(r#"{"type":"message_delta","usage":{"output_tokens":21,"cache_creation_input_tokens":20}}"#);
        state.process_data(r#"{"type":"message_delta","usage":{"input_tokens":15}}"#);
        assert_eq!(
            state.process_end()[0],
            StreamChunk::Usage(TokenUsage::from_anthropic(15, 21, 900, 20))
        );
    }

    #[test]
    fn test_stream_state_tool_use_flow() {
        let mut state = AnthropicStreamState::default();

        let chunks = state.process_data(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"grep","input":{}}}"#,
        );
        assert_eq!(
            chunks,
            vec![StreamChunk::ToolCallStart {
                id: "tu_1".to_string(),
                name: "grep".to_string(),
            }]
        );

        // 参数增量按 index 关联回 id
        let chunks = state.process_data(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"pattern\""}}"#,
        );
        assert_eq!(
            chunks,
            vec![StreamChunk::ToolCallArguments {
                id: "tu_1".to_string(),
                arguments: "{\"pattern\"".to_string(),
            }]
        );

        let chunks = state.process_data(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#,
        );
        assert_eq!(chunks, vec![StreamChunk::Content("ok".to_string())]);

        let chunks = state.process_data(r#"{"type":"message_stop"}"#);
        assert_eq!(chunks, vec![StreamChunk::Done]);

        // Done 之后忽略后续事件
        assert!(state.process_data(r#"{"type":"message_stop"}"#).is_empty());
    }

    #[test]
    fn test_stream_state_end_sentinel() {
        let mut state = AnthropicStreamState::default();
        assert_eq!(
            state.process_end(), // 流自然结束哨兵
            vec![StreamChunk::Done]
        );
    }

    #[test]
    fn test_stream_state_reports_stop_reason() {
        let mut state = AnthropicStreamState::default();
        let chunks = state.process_data(
            r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":4096}}"#,
        );
        assert!(chunks.is_empty());
        assert_eq!(
            state.process_data(r#"{"type":"message_stop"}"#),
            vec![
                StreamChunk::Usage(TokenUsage {
                    input_tokens: 0,
                    output_tokens: 4096,
                    ..Default::default()
                }),
                StreamChunk::Stop(crate::types::StopReason::MaxTokens),
                StreamChunk::Done
            ]
        );
    }

    #[test]
    fn test_stream_usage_adds_cache_tokens_to_input() {
        // Anthropic 的 input_tokens 不含缓存：总输入 = input + cache_read + cache_creation
        let mut state = AnthropicStreamState::default();
        state.process_data(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"cache_read_input_tokens":9000,"cache_creation_input_tokens":300,"output_tokens":1}}}"#,
        );
        state.process_data(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
        );
        let chunks = state.process_data(r#"{"type":"message_stop"}"#);
        assert_eq!(
            chunks[0],
            StreamChunk::Usage(TokenUsage {
                input_tokens: 9312,
                output_tokens: 42,
                cache_read_tokens: 9000,
                cache_write_tokens: 300,
            })
        );
        // 只在 message_delta 给出缓存字段的兼容端点
        let mut state = AnthropicStreamState::default();
        state.process_data(r#"{"type":"message_start","message":{}}"#);
        state.process_data(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":5,"cache_read_input_tokens":95,"output_tokens":7}}"#,
        );
        let chunks = state.process_data(r#"{"type":"message_stop"}"#);
        assert_eq!(
            chunks[0],
            StreamChunk::Usage(TokenUsage {
                input_tokens: 100,
                output_tokens: 7,
                cache_read_tokens: 95,
                cache_write_tokens: 0,
            })
        );
    }

    #[test]
    fn test_stream_state_thinking_and_usage() {
        let mut state = AnthropicStreamState::default();
        state.process_data(r#"{"type":"message_start","message":{"usage":{"input_tokens":120,"output_tokens":1}}}"#);
        assert_eq!(
            state.process_data(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"let me see"}}"#
            ),
            vec![StreamChunk::Reasoning("let me see".to_string())]
        );
        assert_eq!(
            state.process_data(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig=="}}"#
            ),
            vec![StreamChunk::ReasoningSignature("sig==".to_string())]
        );
        state.process_data(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":45}}"#);
        assert_eq!(
            state.process_data(r#"{"type":"message_stop"}"#),
            vec![
                StreamChunk::Usage(TokenUsage {
                    input_tokens: 120,
                    output_tokens: 45,
                    ..Default::default()
                }),
                StreamChunk::Stop(crate::types::StopReason::ToolUse),
                StreamChunk::Done
            ]
        );
    }

    #[test]
    fn test_thinking_replayed_only_in_current_tool_loop() {
        let thinking = Some(vec![crate::types::ReasoningBlock {
            text: "plan".to_string(),
            signature: Some("sig".to_string()),
            redacted: None,
            id: None,
        }]);
        let call = |id: &str| {
            Some(vec![ToolCall {
                id: id.to_string(),
                name: "grep".to_string(),
                arguments: serde_json::json!({}),
            }])
        };
        let result = |id: &str| Message {
            tool_results: Some(vec![ToolResult {
                status: None,
                tool_call_id: id.to_string(),
                content: "ok".to_string(),
            }]),
            reasoning: None,
            ..Message::tool("")
        };
        let messages = vec![
            Message::user("old turn"),
            Message {
                tool_calls: call("t1"),
                reasoning: thinking.clone(),
                ..Message::assistant("")
            },
            result("t1"),
            Message::assistant("old answer"),
            Message::user("new turn"),
            Message {
                tool_calls: call("t2"),
                reasoning: thinking,
                ..Message::assistant("")
            },
            result("t2"),
        ];
        let body = serde_json::to_value(AnthropicProvider::build_request_body(
            &ChatRequest::new(messages),
            "m",
            true,
        ))
        .unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // 旧轮次：不带 thinking
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        // 当前轮：thinking 在最前，签名原样
        assert_eq!(msgs[5]["content"][0]["type"], "thinking");
        assert_eq!(msgs[5]["content"][0]["thinking"], "plan");
        assert_eq!(msgs[5]["content"][0]["signature"], "sig");
        assert_eq!(msgs[5]["content"][1]["type"], "tool_use");
    }

    #[test]
    fn test_parse_failure_terminates_stream() {
        // 帧解析失败后流必须终止：后续事件不处理，process_end 也不再有 Done 兜底
        let mut state = AnthropicStreamState::default();
        let chunks = state.process_data("not valid json{{{");
        assert!(matches!(chunks.as_slice(), [StreamChunk::Error(_)]));
        // 流终止后的任何输入（包括 process_end）都不再产出
        assert!(state.process_data(r#"{"type":"message_stop"}"#).is_empty());
        assert!(state.process_end().is_empty());
    }
}
