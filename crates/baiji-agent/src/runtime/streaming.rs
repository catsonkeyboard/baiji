//! streaming：LLM 流式调用与重试（AgentRuntime 的流式子层）。
//! stream_with_retry / stream_llm_response 与 TurnResponse 从 mod.rs 拆出。

use crate::EventSink;
use crate::event::AgentEvent;
use crate::runtime::helpers::retry_delay;
use crate::runtime::{AgentRuntime, RunError, error_kind};
use anyhow::Result;
use baiji_ai::{ChatRequest, ReasoningBlock, StopReason, StreamChunk, TokenUsage, ToolCall};
use baiji_telemetry::{TraceSpan, attrs};
use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use tokio_util::sync::CancellationToken;
use tracing::warn;

/// 同一轮工具调用可以交错输出，工具的执行与结果顺序始终采用开始事件的顺序。
#[derive(Default)]
struct PendingCalls {
    order: Vec<(String, String, String)>,
    positions: HashMap<String, usize>,
}

impl PendingCalls {
    fn start(&mut self, id: String, name: String) -> Result<()> {
        anyhow::ensure!(
            !id.trim().is_empty() && !name.trim().is_empty(),
            RunError::InvalidStream("missing streamed tool identity")
        );
        anyhow::ensure!(
            self.positions
                .insert(id.clone(), self.order.len())
                .is_none(),
            RunError::InvalidStream("duplicate streamed tool id")
        );
        self.order.push((id, name, String::new()));
        Ok(())
    }

    fn append(&mut self, id: &str, fragment: &str) -> Result<()> {
        let index =
            self.positions.get(id).copied().ok_or_else(|| {
                RunError::InvalidStream("arguments for an unknown streamed tool id")
            })?;
        self.order[index].2.push_str(fragment);
        Ok(())
    }

    fn finish(self, stop: Option<&StopReason>) -> (Vec<ToolCall>, HashSet<String>) {
        let mut invalid = HashSet::new();
        let calls = self
            .order
            .into_iter()
            .map(|(id, name, args)| {
                let arguments = if args.trim().is_empty() {
                    // 上限处只有调用头时，不能把尚未来得及传输的参数当成合法空对象。
                    if stop == Some(&StopReason::MaxTokens) {
                        invalid.insert(id.clone());
                    }
                    serde_json::json!({})
                } else {
                    match serde_json::from_str::<serde_json::Value>(&args) {
                        Ok(value) if value.is_object() => value,
                        _ => {
                            // 历史需保留合法对象。调度器为此 ID 返回错误结果，不执行工具。
                            invalid.insert(id.clone());
                            serde_json::json!({})
                        }
                    }
                };
                ToolCall {
                    id,
                    name,
                    arguments,
                }
            })
            .collect();
        (calls, invalid)
    }
}

/// 重试/修复仅作废本次请求已经流出的内容，之前完成的续写段仍属于当前答案。
pub(super) async fn reset_stream(events: &dyn EventSink, confirmed: &str) {
    events.emit(AgentEvent::StreamRestarted).await;
    if !confirmed.is_empty() {
        events
            .emit(AgentEvent::TextDelta {
                text: confirmed.to_owned(),
            })
            .await;
    }
}

impl AgentRuntime {
    /// 流式 LLM 调用，瞬时错误自动重试（指数退避）
    pub(super) async fn stream_with_retry(
        &self,
        request: impl Fn() -> ChatRequest,
        confirmed: &str,
        run: &super::RunContext<'_>,
    ) -> Result<Option<TurnResponse>> {
        let (events, cancel) = (run.events, run.cancel);
        let mut attempt: u32 = 0;
        loop {
            let mut streamed = false;
            let span = TraceSpan::start(self.telemetry.as_ref(), "model.request", || {
                attrs(&[("attempt", (u64::from(attempt) + 1).into())])
            });
            let outgoing = request();
            let has_images = outgoing.messages.iter().any(|m| !m.images.is_empty());
            let mut clock = super::timing::Clock::new(run.task, self.policy.timeouts);
            let result = self
                .stream_llm_response(outgoing, events, cancel, &mut streamed, &span, &mut clock)
                .await;
            if result.as_ref().is_err_and(|e| error_kind(e) == "timeout") {
                clock.provider_timeout();
            }
            drop(clock);
            match result {
                Ok(response) => {
                    span.finish(if response.is_some() {
                        "completed"
                    } else {
                        "cancelled"
                    });
                    return Ok(response);
                }
                Err(e) => {
                    let failure = baiji_ai::classify_error(&e);
                    let kind = error_kind(&e);
                    span.set_attribute("retryable", failure.retryable().into());
                    if let Some(status) = failure.http_status {
                        span.set_attribute("http_status", u64::from(status).into());
                    }
                    if matches!(
                        e.downcast_ref::<RunError>(),
                        Some(RunError::ModelTimeout(..))
                    ) || self.provider().manages_retries()
                        || !failure.retryable()
                        || attempt >= self.policy.max_retries
                    {
                        span.fail(kind);
                        // A gateway may reflect the entire image payload in its
                        // error body. Keep only the status and retry category.
                        if has_images && !e.is::<RunError>() {
                            return Err(failure.into());
                        }
                        return Err(e);
                    }
                    // 已经流出的半截回答作废：通知 UI 清掉，否则重试后文本会出现两遍
                    if streamed {
                        reset_stream(events, confirmed).await;
                    }
                    let delay = retry_delay(
                        self.policy.retry_base_delay,
                        attempt,
                        self.policy.retry_max_delay,
                        failure.retry_after,
                    );
                    events
                        .emit(AgentEvent::RetryScheduled {
                            attempt: attempt + 1,
                            delay_ms: delay.as_millis() as u64,
                            kind,
                        })
                        .await;
                    span.event(self.telemetry.as_ref(), "model.retry", || {
                        attrs(&[
                            ("attempt", (u64::from(attempt) + 1).into()),
                            ("error.kind", kind.into()),
                            ("delay_ms", (delay.as_millis() as u64).into()),
                            ("stream_reset", streamed.into()),
                        ])
                    });
                    span.fail(kind);
                    warn!(
                        kind,
                        attempt = attempt + 1,
                        ?delay,
                        "model request failed, retrying"
                    );
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Ok(None),
                        _ = tokio::time::sleep(delay) => {}
                    }
                    attempt += 1;
                }
            }
        }
    }

    /// 流式调用 LLM，边收流边推送 TextDelta 事件，同时收集完整响应。
    /// 取消时返回 None。
    pub(super) async fn stream_llm_response(
        &self,
        request: ChatRequest,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        streamed: &mut bool,
        span: &TraceSpan,
        clock: &mut super::timing::Clock<'_>,
    ) -> Result<Option<TurnResponse>> {
        let provider = self.provider();
        let started = std::time::Instant::now();
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(None),
            stream = clock.poll(provider.chat_stream(request)) => stream??,
        };
        let mut text = String::new();
        let mut pending = PendingCalls::default();
        let mut stop: Option<StopReason> = None;
        let mut usage: Option<TokenUsage> = None;
        // 思考内容：thinking 累积当前块，遇到签名（Anthropic）即封块
        let mut thinking = String::new();
        let mut reasoning: Vec<ReasoningBlock> = Vec::new();
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Ok(None);
                }
                chunk = clock.poll(stream.next()) => {
                    let chunk=chunk?;
                    if let Some(Ok(item))=&chunk {clock.observe(item);}
                    match chunk {
                        // 文本增量始终是文本（工具参数走 ToolCallArguments）
                        Some(Ok(StreamChunk::Content(t))) => {
                            if !t.is_empty() {
                                if text.is_empty() {
                                    span.set_attribute("first_text_ms",(started.elapsed().as_millis() as u64).into());
                                }
                                text.push_str(&t);
                                *streamed = true;
                                events.emit(AgentEvent::TextDelta { text: t }).await;
                            }
                        }
                        Some(Ok(StreamChunk::ToolInputProgress | StreamChunk::ModelProgress)) => {},
                        Some(Ok(StreamChunk::ToolCallStart { id, name })) => {
                            pending.start(id, name)?;
                        }
                        Some(Ok(StreamChunk::ToolCallArguments { id, arguments })) => {
                            pending.append(&id, &arguments)?;
                        }
                        Some(Ok(StreamChunk::Stop(reason))) => stop = Some(reason),
                        Some(Ok(StreamChunk::Reasoning(t))) => {
                            *streamed |= !t.is_empty();
                            thinking.push_str(&t);
                            events.emit(AgentEvent::ReasoningDelta { text: t }).await;
                        }
                        Some(Ok(StreamChunk::ReasoningSignature(signature))) => {
                            reasoning.push(ReasoningBlock {
                                text: std::mem::take(&mut thinking),
                                signature: Some(signature),
                                redacted: None,
                                id: None,
                            });
                        }
                        Some(Ok(StreamChunk::ReasoningRedacted(data))) => {
                            reasoning.push(ReasoningBlock {
                                text: String::new(),
                                signature: None,
                                redacted: Some(data),
                                id: None,
                            });
                        }
                        Some(Ok(StreamChunk::ReasoningItem { id, encrypted_content, summary })) => {
                            reasoning.push(ReasoningBlock {
                                text: summary,
                                signature: None,
                                redacted: Some(encrypted_content),
                                id: Some(id),
                            });
                        }
                        Some(Ok(StreamChunk::Usage(u))) => usage = Some(u),
                        Some(Ok(StreamChunk::Done)) | None => break,
                        Some(Ok(StreamChunk::Error(e))) => {
                            return Err(anyhow::anyhow!("Stream error: {}", e));
                        }
                        Some(Err(e)) => return Err(e),
                    }
                }
            }
        }

        let (tool_calls, invalid_args) = pending.finish(stop.as_ref());
        if !thinking.is_empty() {
            reasoning.push(ReasoningBlock {
                text: thinking,
                signature: None,
                redacted: None,
                id: None,
            });
        }
        if let Some(usage) = usage {
            for (key, value) in [
                ("input_tokens", usage.input_tokens),
                ("output_tokens", usage.output_tokens),
                ("cache_read_tokens", usage.cache_read_tokens),
                ("cache_write_tokens", usage.cache_write_tokens),
            ] {
                span.set_attribute(key, u64::from(value).into());
            }
            events
                .emit(AgentEvent::UsageReported {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                })
                .await;
        }

        Ok(Some(TurnResponse {
            usage,
            reasoning: (!reasoning.is_empty()).then_some(reasoning),
            content: text,
            tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
            invalid_args,
            stop,
        }))
    }
}

/// 一轮 LLM 流式调用的汇总结果
pub(super) struct TurnResponse {
    /// 厂商上报的本次调用上下文占用（input + output）
    pub(super) usage: Option<TokenUsage>,
    pub(super) content: String,
    pub(super) reasoning: Option<Vec<ReasoningBlock>>,
    pub(super) tool_calls: Option<Vec<ToolCall>>,
    /// 参数 JSON 无效的工具调用 id（不执行）
    pub(super) invalid_args: HashSet<String>,
    pub(super) stop: Option<StopReason>,
}
