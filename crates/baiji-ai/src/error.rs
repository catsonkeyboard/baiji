//! Provider 错误分类与共享 HTTP 客户端
//!
//! 重试决策必须基于 HTTP 状态码 / 传输层错误类型，而不是对错误文本做子串匹配：
//! 429 的响应体里未必有 "429" 字样，而一条含 "rate" 的普通报错也不该被重试。

use std::time::Duration;

/// 厂商 API 返回的非 2xx 响应
#[derive(Debug, Clone)]
pub struct ApiError {
    pub provider: &'static str,
    pub status: u16,
    pub body: String,
    /// `Retry-After` 头（秒）
    pub retry_after: Option<Duration>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} API error (HTTP {}): {}",
            self.provider, self.status, self.body
        )
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// 从失败的响应构造（读取 Retry-After 与响应体）
    pub async fn from_response(provider: &'static str, response: reqwest::Response) -> Self {
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "Unknown error".to_string());
        Self {
            provider,
            status,
            body,
            retry_after,
        }
    }

    /// 408 超时 / 409 冲突 / 425 / 429 限流 / 5xx（含 Anthropic 529 overloaded）
    pub fn is_transient(&self) -> bool {
        ProviderFailure {
            kind: ProviderErrorKind::from_http(self.status),
            http_status: Some(self.status),
            retry_after: self.retry_after,
        }
        .retryable()
    }
}

/// 重试、追踪和客户端共用的错误分类。此处没有 URL、请求正文和服务端原始报错。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorKind {
    RequestBudget,
    Authentication,
    Permission,
    RateLimit,
    Timeout,
    Transport,
    Server,
    Request,
    Protocol,
    Other,
}

impl ProviderErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequestBudget => "request_budget",
            Self::Authentication => "authentication",
            Self::Permission => "permission",
            Self::RateLimit => "rate_limit",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Server => "server",
            Self::Request => "request",
            Self::Protocol => "protocol",
            Self::Other => "provider",
        }
    }

    fn from_http(status: u16) -> Self {
        match status {
            401 => Self::Authentication,
            403 => Self::Permission,
            429 => Self::RateLimit,
            408 | 504 => Self::Timeout,
            500.. => Self::Server,
            _ => Self::Request,
        }
    }

    pub(crate) fn from_stream(code: Option<&str>, message: &str) -> Self {
        match code {
            Some(
                "overloaded_error"
                | "overloaded"
                | "server_error"
                | "internal_server_error"
                | "api_error",
            ) => Self::Server,
            Some("rate_limit" | "rate_limit_error" | "rate_limit_exceeded") => Self::RateLimit,
            Some("timeout" | "request_timeout" | "timeout_error") => Self::Timeout,
            Some("authentication_error" | "invalid_api_key") => Self::Authentication,
            Some("permission_error" | "insufficient_quota") => Self::Permission,
            Some("invalid_request_error") => Self::Request,
            Some(_) => Self::Other,
            None => {
                let lower = message.to_lowercase();
                if lower.contains("overloaded") || lower.contains("server_error") {
                    Self::Server
                } else if lower.contains("rate_limit") || lower.contains("rate limit") {
                    Self::RateLimit
                } else if lower.contains("timeout") || lower.contains("timed out") {
                    Self::Timeout
                } else {
                    Self::Other
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderFailure {
    pub kind: ProviderErrorKind,
    pub http_status: Option<u16>,
    pub retry_after: Option<Duration>,
}

impl std::fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Provider error ({})", self.kind.as_str())?;
        if let Some(status) = self.http_status {
            write!(f, " HTTP {status}")?;
        }
        Ok(())
    }
}
impl std::error::Error for ProviderFailure {}

impl ProviderFailure {
    pub fn retryable(self) -> bool {
        matches!(self.http_status, Some(409 | 425))
            || matches!(
                self.kind,
                ProviderErrorKind::RateLimit
                    | ProviderErrorKind::Timeout
                    | ProviderErrorKind::Transport
                    | ProviderErrorKind::Server
            )
    }
}

pub fn classify_error(error: &anyhow::Error) -> ProviderFailure {
    let plain = |kind| ProviderFailure {
        kind,
        http_status: None,
        retry_after: None,
    };
    for cause in error.chain() {
        if let Some(failure) = cause.downcast_ref::<ProviderFailure>() {
            return *failure;
        }
        if let Some(failure) = cause.downcast_ref::<crate::sse::StreamFailure>() {
            return plain(failure.kind);
        }
        if let Some(api) = cause.downcast_ref::<ApiError>() {
            return ProviderFailure {
                kind: ProviderErrorKind::from_http(api.status),
                http_status: Some(api.status),
                retry_after: api.retry_after,
            };
        }
        if let Some(http) = cause.downcast_ref::<reqwest::Error>() {
            if let Some(status) = http.status() {
                let status = status.as_u16();
                return ProviderFailure {
                    kind: ProviderErrorKind::from_http(status),
                    http_status: Some(status),
                    retry_after: None,
                };
            }
            return plain(if http.is_timeout() {
                ProviderErrorKind::Timeout
            } else if http.is_builder() || http.is_redirect() {
                ProviderErrorKind::Request
            } else if http.is_connect() || http.is_body() || http.is_request() {
                ProviderErrorKind::Transport
            } else {
                ProviderErrorKind::Protocol
            });
        }
    }
    // 外部 Provider 可能只返回 StreamChunk::Error 字符串。
    plain(
        error
            .to_string()
            .strip_prefix("Stream error: ")
            .map_or(ProviderErrorKind::Other, |msg| {
                ProviderErrorKind::from_stream(None, msg)
            }),
    )
}

pub fn is_transient_error(error: &anyhow::Error) -> bool {
    classify_error(error).retryable()
}

pub fn retry_after(error: &anyhow::Error) -> Option<Duration> {
    classify_error(error).retry_after
}

fn allow_redirect(previous: &[reqwest::Url], next: &reqwest::Url) -> bool {
    previous.len() < 10
        && previous
            .first()
            .is_some_and(|first| first.origin() == next.origin())
}

/// 带凭证的模型请求仅跟随同源跳转。其他跳转交给调用方按 HTTP 错误处理。
pub(crate) fn provider_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if allow_redirect(attempt.previous(), attempt.url()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// 共享的 HTTP 客户端配置。
/// - `connect_timeout`：连不上尽快失败
/// - `read_timeout`：**两次读取之间**的空闲超时，而非总时长——SSE 长回答不会被误杀，
///   但卡死的连接会在超时后报错（此前会一直挂到用户手动取消）
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(provider_redirects())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(180))
        .build()
        .or_else(|_| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
        })
        .expect("failed to initialize provider HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_stay_on_the_configured_origin_and_stop_at_the_limit() {
        let url = |value| reqwest::Url::parse(value).unwrap();
        let initial = url("https://gateway.invalid/v1/models");
        let next = url("https://gateway.invalid:443/models");
        assert!(allow_redirect(std::slice::from_ref(&initial), &next));
        for target in [
            "http://gateway.invalid/models",
            "https://gateway.invalid:9443/models",
            "https://different.invalid/models",
        ] {
            assert!(!allow_redirect(
                std::slice::from_ref(&initial),
                &url(target)
            ));
        }
        assert!(!allow_redirect(&vec![initial; 10], &next));
    }

    fn api(status: u16) -> anyhow::Error {
        anyhow::Error::new(ApiError {
            provider: "test",
            status,
            body: "{}".to_string(),
            retry_after: Some(Duration::from_secs(7)),
        })
    }

    #[test]
    fn test_transient_by_status_not_by_text() {
        for status in [408, 429, 500, 502, 503, 529] {
            assert!(is_transient_error(&api(status)), "{status}");
        }
        for status in [400, 401, 403, 404, 422] {
            assert!(!is_transient_error(&api(status)), "{status}");
        }
        // 带上下文包装后仍能识别
        let wrapped = api(429).context("streaming request failed");
        assert!(is_transient_error(&wrapped));
        assert_eq!(retry_after(&wrapped), Some(Duration::from_secs(7)));

        // 文本里碰巧有 "500"/"connection" 的普通错误不再被重试
        assert!(!is_transient_error(&anyhow::anyhow!("file has 500 lines")));
        assert!(!is_transient_error(&anyhow::anyhow!(
            "invalid connection string in args"
        )));
        // 流内过载事件可重试
        assert!(is_transient_error(&anyhow::anyhow!(
            "Stream error: overloaded_error"
        )));
    }
}
