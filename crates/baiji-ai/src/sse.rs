//! 三种模型协议共享的 SSE 数据帧读取。只消费 data 字段，区分正常 EOF 和传输失败。
//! 每个 HTTP 块只扫描一次。分块可能落在 UTF-8 字符、CRLF 或 JSON 的任意位置。
use crate::anthropic::AnthropicStreamState;
use crate::openai::{chat_completions::ChatStreamState, responses::ResponsesStreamState};
use crate::{ProviderErrorKind, StreamChunk};
use anyhow::Result;
use futures::{Stream, StreamExt, stream::BoxStream};
use std::collections::VecDeque;

pub(crate) enum StreamState {
    Anthropic(AnthropicStreamState),
    Chat(ChatStreamState),
    Responses(ResponsesStreamState),
}

impl StreamState {
    fn process(&mut self, data: Option<&str>) -> Vec<StreamChunk> {
        match self {
            Self::Anthropic(state) => match data {
                Some(d) => state.process_data(d),
                None => state.process_end(),
            },
            Self::Chat(state) => match data {
                Some(d) => state.process_data(d),
                None => state.process_end(),
            },
            Self::Responses(state) => match data {
                Some(d) => state.process_data(d),
                None => state.process_end(),
            },
        }
    }
}

/// 这是单个 SSE 事件的缓冲上限，整个回答可以包含任意多个事件。
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct StreamFailure {
    pub kind: ProviderErrorKind,
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl std::fmt::Display for StreamFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Stream error: {}", self.message)
    }
}

impl std::error::Error for StreamFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as _)
    }
}

impl StreamFailure {
    fn frame(message: String, transient: bool) -> Self {
        Self {
            message,
            kind: if transient {
                ProviderErrorKind::Transport
            } else {
                ProviderErrorKind::Protocol
            },
            source: None,
        }
    }

    /// 只在失败时读取错误码。兼容端点常把码与可本地化的说明放在不同字段。
    fn provider(message: String, data: &str) -> Self {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else {
            return Self::frame(message, false);
        };
        let error = event
            .pointer("/response/error")
            .or_else(|| event.get("error"))
            .or_else(|| (event["type"] == "error").then_some(&event));
        let Some(error) = error else {
            return Self::frame(message, false);
        };
        let code = error["code"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| error["type"].as_str().filter(|s| *s != "error"));
        Self {
            kind: ProviderErrorKind::from_stream(code, &message),
            message,
            source: None,
        }
    }
}

struct Decoder {
    state: StreamState,
    line: Vec<u8>,
    data: Vec<u8>,
    first_line: bool,
    after_cr: bool,
    done: bool,
    ready: VecDeque<Result<StreamChunk>>,
}

impl Decoder {
    fn new(state: StreamState) -> Self {
        Self {
            state,
            line: Vec::new(),
            data: Vec::new(),
            first_line: true,
            after_cr: false,
            done: false,
            ready: VecDeque::new(),
        }
    }

    fn fail(&mut self, failure: StreamFailure) {
        self.done = true;
        self.ready.push_back(Err(failure.into()));
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.done {
                break;
            }
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if matches!(byte, b'\n' | b'\r') {
                self.after_cr = byte == b'\r';
                self.finish_line();
            } else if self.data.len() + self.line.len() >= MAX_FRAME_BYTES {
                self.fail(StreamFailure::frame(
                    "SSE event exceeds 16 MiB".into(),
                    false,
                ));
            } else {
                self.line.push(byte);
            }
        }
    }

    fn finish_line(&mut self) {
        let mut line = self.line.as_slice();
        if std::mem::take(&mut self.first_line) {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        if line.is_empty() {
            self.dispatch(false);
        } else if let Some(value) = line
            .strip_prefix(b"data:")
            .or_else(|| (line == b"data").then_some(&[][..]))
        {
            self.data
                .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
            self.data.push(b'\n');
        }
        self.line.clear();
    }

    fn dispatch(&mut self, eof: bool) {
        if self.data.pop().is_none() {
            return;
        }
        let data = match std::str::from_utf8(&self.data) {
            Ok(text) => text,
            Err(e) => {
                return self.fail(StreamFailure::frame(
                    "invalid UTF-8 in SSE event".into(),
                    eof && e.error_len().is_none(),
                ));
            }
        };
        if !data.trim().is_empty() {
            // EOF 前缺空行的完整帧仍可接收。半截 JSON 是断流，不能据此 flush 工具。
            if eof
                && data.trim() != "[DONE]"
                && serde_json::from_str::<serde::de::IgnoredAny>(data).is_err_and(|e| e.is_eof())
            {
                return self.fail(StreamFailure::frame(
                    "incomplete SSE event at EOF".into(),
                    true,
                ));
            }
            for chunk in self.state.process(Some(data)) {
                if let StreamChunk::Error(message) = chunk {
                    return self.fail(StreamFailure::provider(message, data));
                }
                self.done = matches!(chunk, StreamChunk::Done);
                self.ready.push_back(Ok(chunk));
                if self.done {
                    break;
                }
            }
        }
        self.data.clear();
    }

    fn eof(&mut self) {
        if !self.line.is_empty() {
            self.finish_line();
        }
        if !self.done {
            self.dispatch(true);
        }
        if !self.done {
            self.ready
                .extend(self.state.process(None).into_iter().map(Ok));
            self.done = true;
        }
    }
}

pub(crate) fn decode<S, B, E>(
    source: S,
    state: StreamState,
) -> BoxStream<'static, Result<StreamChunk>>
where
    S: Stream<Item = std::result::Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: std::error::Error + Send + Sync + 'static,
{
    futures::stream::unfold(
        (Box::pin(source), Decoder::new(state)),
        |(mut source, mut decoder)| async move {
            loop {
                if let Some(item) = decoder.ready.pop_front() {
                    return Some((item, (source, decoder)));
                }
                if decoder.done {
                    return None;
                }
                match source.next().await {
                    Some(Ok(bytes)) => decoder.feed(bytes.as_ref()),
                    Some(Err(error)) => decoder.fail(StreamFailure {
                        message: "SSE connection interrupted".into(),
                        kind: ProviderErrorKind::Transport,
                        source: Some(Box::new(error)),
                    }),
                    None => decoder.eof(),
                }
            }
        },
    )
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{TryStreamExt, stream};
    use std::io;

    fn chat() -> StreamState {
        StreamState::Chat(ChatStreamState::default())
    }
    fn responses() -> StreamState {
        StreamState::Responses(ResponsesStreamState::default())
    }
    fn anthropic() -> StreamState {
        StreamState::Anthropic(AnthropicStreamState::default())
    }
    fn bytes(data: &str) -> impl Stream<Item = io::Result<Vec<u8>>> + use<> {
        stream::iter(
            data.as_bytes()
                .chunks(1)
                .map(|b| Ok(b.to_vec()))
                .collect::<Vec<_>>(),
        )
    }

    #[tokio::test]
    async fn split_bom_multiline_data_and_utf8_reach_all_decoders_once() {
        for (state, frame, end) in [
            (
                chat(),
                "data: {\"choices\":\r\ndata: [{\"delta\":{\"content\":\"答案\"}}]}",
                "[DONE]",
            ),
            (
                anthropic(),
                r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"答案"}}"#,
                r#"{"type":"message_stop"}"#,
            ),
            (
                responses(),
                r#"data: {"type":"response.output_text.delta","delta":"答案"}"#,
                "[DONE]",
            ),
        ] {
            let data = format!(
                "\u{feff}: heartbeat\r\nevent: message\r\n{frame}\r\n\r\ndata: {end}\r\rdata: bad\n\n"
            );
            let source = bytes(&data).chain(stream::pending());
            let chunks = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                decode(source, state).try_collect::<Vec<_>>(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                chunks,
                [StreamChunk::Content("答案".into()), StreamChunk::Done]
            );
        }
    }

    #[tokio::test]
    async fn transport_failure_retains_source_and_never_flushes_pending_calls() {
        let data = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\n";
        let truncated = bytes(data)
            .chain(stream::iter([Err(io::Error::from(
                io::ErrorKind::ConnectionReset,
            ))]))
            .chain(bytes("data: [DONE]\n\n"));
        let mut output = decode(truncated, chat());
        assert_eq!(
            output.next().await.unwrap().unwrap(),
            StreamChunk::ToolInputProgress
        );
        let err = output.next().await.unwrap().unwrap_err();
        assert!(
            err.chain()
                .any(|cause| cause.downcast_ref::<io::Error>().is_some())
        );
        assert!(crate::is_transient_error(&err));
        assert!(output.next().await.is_none());
        let clean = decode(bytes(data.trim_end()), chat())
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(matches!(
            clean.as_slice(),
            [
                StreamChunk::ToolInputProgress,
                StreamChunk::ToolCallStart { .. },
                StreamChunk::ToolCallArguments { .. },
                StreamChunk::Done
            ]
        ));
    }

    #[tokio::test]
    async fn eof_distinguishes_complete_frames_from_truncated_json() {
        let data = r#"data: {"choices":[{"delta":{"content":"tail"}}]}"#;
        let actual = decode(bytes(data), chat())
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            actual,
            [StreamChunk::Content("tail".into()), StreamChunk::Done]
        );
        let err = decode(bytes(&data[..data.len() - 1]), chat())
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert!(crate::is_transient_error(&err));
        let err = decode(bytes("data: bad\n\n"), chat())
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert!(!crate::is_transient_error(&err));
    }

    #[tokio::test]
    async fn retry_policy_uses_provider_codes_before_localized_text() {
        for (state, data, transient) in [
            (
                anthropic(),
                r#"{"type":"error","error":{"type":"overloaded_error","message":"繁忙"}}"#,
                true,
            ),
            (
                chat(),
                r#"{"error":{"type":"invalid_request_error","message":"timeout parameter is invalid"}}"#,
                false,
            ),
            (
                chat(),
                r#"{"error":{"code":"insufficient_quota","message":"rate limit"}}"#,
                false,
            ),
            (
                responses(),
                r#"{"type":"error","code":"rate_limit","message":"慢一点"}"#,
                true,
            ),
            (
                responses(),
                r#"{"type":"response.failed","response":{"error":{"code":"server_error","message":"重试"}}}"#,
                true,
            ),
        ] {
            let err = decode(bytes(&format!("data: {data}\n\n")), state)
                .try_collect::<Vec<_>>()
                .await
                .unwrap_err();
            assert_eq!(
                crate::is_transient_error(&err.context("reading stream")),
                transient
            );
        }
        assert!(!crate::is_transient_error(&anyhow::anyhow!(
            "invalid timeout setting"
        )));
    }

    #[test]
    fn oversized_event_stops_without_polling_more_frames() {
        let mut decoder = Decoder::new(chat());
        decoder.line.resize(MAX_FRAME_BYTES, b'x');
        decoder.feed(b"x\ndata: [DONE]\n\n");
        assert!(decoder.done);
        assert_eq!(decoder.ready.len(), 1);
        assert!(!crate::is_transient_error(
            &decoder.ready.pop_front().unwrap().unwrap_err()
        ));
    }
}
