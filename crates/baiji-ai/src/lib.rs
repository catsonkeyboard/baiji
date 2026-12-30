//! baiji-ai — AI Provider 接入层
//!
//! - 统一消息/请求/响应/流式块类型
//! - `Provider` trait 与 Anthropic Messages、OpenAI 兼容
//!   （Chat Completions / Responses）双协议实现
//! - 主流厂商预设注册表（只需 API Key 即可接入）
//! - 模型列表自动发现

pub mod anthropic;
pub mod chatgpt;
pub mod error;
pub mod image;
pub mod models;
pub mod openai;
pub mod provider;
pub mod schema;
mod sse;
mod unique_json;
pub use unique_json::parse_unique_json;
pub mod types;
pub mod vendors;

pub use error::{
    ApiError, ProviderErrorKind, ProviderFailure, classify_error, http_client, is_transient_error,
    retry_after,
};
pub use models::{
    ModelInfo, ModelLimits, discover_models, list_models, model_limits, pick_default_model,
};
pub use provider::{Protocol, Provider, ProviderConfig, build_named_provider, build_provider};
pub use types::{
    ChatRequest, ChatResponse, ImagePart, Message, ReasoningBlock, Role, StopReason, StreamChunk,
    ThinkingLevel, TokenUsage, ToolCall, ToolDefinition, ToolResult, ToolStatus,
    current_turn_start,
};
pub use vendors::{
    EndpointVariant, VendorPreset, all_vendors, auto_endpoint, expand_env_vars, find_vendor,
    resolve_vendor,
};
