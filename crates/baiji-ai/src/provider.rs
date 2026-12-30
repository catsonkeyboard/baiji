//! Provider 抽象：trait、协议枚举与构建工厂

use crate::anthropic::AnthropicProvider;
use crate::openai::{ApiType, OpenAIProvider};
use crate::types::{ChatRequest, ChatResponse, StreamChunk};
use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use std::sync::Arc;

/// 接口协议
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// Local Codex CLI using an authenticated ChatGPT subscription.
    ChatGPT,
    /// Anthropic Messages API（/v1/messages）
    Anthropic,
    /// OpenAI 兼容 Chat Completions（/v1/chat/completions）
    OpenAIChat,
    /// OpenAI Responses API（/v1/responses）
    OpenAIResponses,
}

impl Protocol {
    /// 解析配置值（大小写不敏感），接受常用别名
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "anthropic" | "messages" => Some(Self::Anthropic),
            "chat" | "chat_completions" | "openai" | "openai-chat" => Some(Self::OpenAIChat),
            "responses" | "openai-responses" => Some(Self::OpenAIResponses),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ChatGPT => "chatgpt",
            Self::Anthropic => "anthropic",
            Self::OpenAIChat => "chat",
            Self::OpenAIResponses => "responses",
        }
    }
}

/// LLM Provider 统一接口
#[async_trait]
pub trait Provider: Send + Sync {
    /// 非流式请求
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse>;

    /// 流式请求
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamChunk>>>;

    /// A failover chain owns its own bounded retry sequence. A partial
    /// response must never be replayed by the outer streaming loop.
    fn manages_retries(&self) -> bool {
        false
    }

    /// 使用的协议
    fn protocol(&self) -> Protocol;

    /// 模型名
    fn model(&self) -> &str;

    /// The accepted target of this request chain, or the configured primary
    /// before any response. No endpoint or credential information.
    fn serving_model(&self) -> (&str, &str) {
        (self.provider_name(), self.model())
    }

    /// 展示名（如 "anthropic"、"openai"）
    fn provider_name(&self) -> &str;
}

/// Provider 构建配置
#[derive(Clone)]
pub struct ProviderConfig {
    pub protocol: Protocol,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

// 网关地址可能携带私有路径或查询参数。调试输出与上层 ResolvedProvider 一样只列安全字段。
impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl ProviderConfig {
    pub fn new(
        protocol: Protocol,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            protocol,
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
        }
    }
}

/// 错误中不携带地址，避免在诊断输出中暴露网关参数。
#[derive(Debug)]
pub struct InvalidBaseUrl;

impl std::fmt::Display for InvalidBaseUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("模型服务地址应为有效的 HTTP 或 HTTPS 地址，请检查 base_url")
    }
}

impl std::error::Error for InvalidBaseUrl {}

/// 仅校验模型服务地址的结构，不执行 DNS 查询或网络请求。
pub fn valid_base_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

/// Display only the authority. Never expose query strings, paths or userinfo.
pub fn gateway_origin(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    (matches!(parsed.scheme(), "https" | "http") && parsed.host().is_some())
        .then(|| parsed.origin().ascii_serialization())
}

/// Newly entered gateways must not embed credentials in the address.
pub fn valid_profile_gateway(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && !url.contains(['$', '\\', '@'])
            && !url.chars().any(char::is_whitespace)
            && (u.scheme() == "https"
                || u.scheme() == "http"
                    && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    })
}

/// 将裸根、版本根或已配置的完整推理路径解析为模型列表或推理端点。
/// 路径变换不影响网关的查询参数。
pub fn endpoint(base_url: &str, resource: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(base_url) else {
        // 保留原始输入，交给 HTTP 层返回地址解析错误。
        return base_url.to_owned();
    };
    let path = url.path().trim_end_matches('/');
    let sibling = ["/chat/completions", "/responses", "/messages"]
        .iter()
        .find_map(|suffix| path.strip_suffix(suffix));
    let versioned = path
        .rsplit('/')
        .next()
        .and_then(|segment| segment.strip_prefix('v'))
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()));
    let target = if path.ends_with(resource) {
        path.to_owned()
    } else if resource == "/models"
        && let Some(parent) = sibling
    {
        format!("{parent}{resource}")
    } else if versioned {
        format!("{path}{resource}")
    } else {
        format!("{path}/v1{resource}")
    };
    url.set_path(&target);
    url.into()
}

/// Prevent a model value copied from credentials or a gateway URL from
/// crossing into local accounting and subagent metadata.
pub fn display_model<'a>(model: &'a str, key: &str) -> &'a str {
    if (!key.is_empty() && (model == key || (key.len() >= 8 && model.contains(key))))
        || model.contains("://")
        || model.contains(['?', '#'])
        || model.starts_with('/')
    {
        "[redacted]"
    } else {
        model
    }
}

/// 根据配置构建 Provider
pub fn build_provider(config: ProviderConfig) -> Result<Arc<dyn Provider>> {
    build_named_provider(config, "")
}

/// Preserve the actual vendor ID even when several vendors use the same wire format.
pub fn build_named_provider(config: ProviderConfig, vendor: &str) -> Result<Arc<dyn Provider>> {
    let vendor = (!vendor.is_empty()).then(|| vendor.to_owned());
    match config.protocol {
        Protocol::ChatGPT => {
            anyhow::ensure!(
                vendor.as_deref().is_none_or(|s| s == "chatgpt")
                    && config.api_key.is_empty()
                    && config.base_url == crate::chatgpt::ORIGIN,
                "ChatGPT requires the local Codex login"
            );
            Ok(Arc::new(crate::chatgpt::Subscription::new(config.model)?))
        }
        Protocol::Anthropic => {
            let mut provider =
                AnthropicProvider::new(config.base_url, config.api_key, config.model);
            provider.vendor = vendor;
            Ok(Arc::new(provider))
        }
        protocol => {
            let api = match protocol {
                Protocol::OpenAIChat => ApiType::ChatCompletions,
                Protocol::OpenAIResponses => ApiType::Responses,
                _ => unreachable!(),
            };
            let mut provider =
                OpenAIProvider::new(api, config.base_url, config.api_key, config.model);
            provider.vendor = vendor;
            Ok(Arc::new(provider))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_debug_omits_credentials_and_gateway() {
        let config = ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid/private-route?token=private-query",
            "synthetic-credential",
            "example-model",
        );
        for text in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(text.contains("OpenAIChat"));
            assert!(!text.contains("synthetic-credential"));
            assert!(!text.contains("private-"));
            assert!(!text.contains("example.invalid"));
        }
    }

    #[test]
    fn test_protocol_parse() {
        assert_eq!(Protocol::parse("anthropic"), Some(Protocol::Anthropic));
        assert_eq!(Protocol::parse("Messages"), Some(Protocol::Anthropic));
        assert_eq!(Protocol::parse("chat"), Some(Protocol::OpenAIChat));
        assert_eq!(Protocol::parse("openai-chat"), Some(Protocol::OpenAIChat));
        assert_eq!(
            Protocol::parse("responses"),
            Some(Protocol::OpenAIResponses)
        );
        assert_eq!(Protocol::parse("other"), None);
    }

    #[test]
    fn test_build_provider_all_protocols() {
        for protocol in [
            Protocol::Anthropic,
            Protocol::OpenAIChat,
            Protocol::OpenAIResponses,
        ] {
            let provider = build_provider(ProviderConfig::new(
                protocol,
                "https://example.com",
                "key",
                "model-x",
            ))
            .unwrap();
            assert_eq!(provider.protocol(), protocol);
            assert_eq!(provider.model(), "model-x");
        }
    }
}
