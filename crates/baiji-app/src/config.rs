//! 应用配置：厂商预设 + API Key 解析 + 策略项（参考 pi 的双作用域设置模型）
//!
//! 两级配置深合并（对象递归合并，数组/标量整体覆盖，项目级优先）：
//! - 全局：`~/.baiji/config.json`（不存在时自动生成模板）
//! - 项目：`./.baiji/config.json`（与 skills/prompts 同目录；可选）
//!
//! 项目级只能覆盖白名单字段（model/vision_model/max_tokens/thinking/max_turns/llm_compaction/
//! compaction/retry/ui/policy 的非安全字段）。安全敏感项只认全局配置：
//! api_key/vendor/endpoint/base_url/protocol（防项目重定向把 Key 发到任意
//! 服务器）与 policy.allowed_paths/require_confirmation_tools（防恶意仓库
//! 放开路径沙箱与人工确认）；web（搜索引擎 / SearXNG 地址——防恶意仓库把
//! 搜索查询重定向到自己的服务器）同样全局专用。
//!
//! 最小配置只需 `vendor` + `api_key`，其余字段均可选：
//!
//! ```json
//! { "vendor": "glm", "api_key": "$ZHIPU_API_KEY" }
//! ```

use crate::{ModelRevision, config_file};
use anyhow::{Context, Result, anyhow};
use baiji_ai::{ProviderConfig, VendorPreset};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 应用配置根
#[derive(Clone, Deserialize, Serialize)]
pub struct AppConfig {
    /// Only the global layer sets recording, spend estimates and alerts.
    #[serde(skip)]
    pub usage: crate::usage::Settings,
    /// Global-only, never interpolate secrets into command arguments.
    #[serde(skip)]
    pub lsp: crate::lsp::Settings,
    /// Global routing is parsed from the raw layer before project merging.
    #[serde(skip)]
    pub routing: crate::routing::Settings,
    /// 厂商 ID 或别名（openai/anthropic/openrouter/bailian/tencent/glm/kimi/deepseek/minimax/mimo/opencode/xai）
    pub vendor: String,
    /// API Key，支持 $ENV_VAR / ${ENV_VAR} 展开；缺省读厂商推荐的环境变量
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 模型名（缺省时自动发现并取厂商首个模型）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 看图模型（可选，填同一厂商的支持图片输入的模型，如 glm 的 "glm-4.6v"）。
    /// 终端、CLI 和桌面端带图请求的默认模型，整轮工具循环使用同一模型。
    /// 终端预览或 CLI --model 可临时指定视觉模型。普通文本请求仍用对话模型。
    /// 和 `model` 一样项目级可覆盖。但 `baiji serve` 的 `status`（桌宠据此决定要不要发图片）
    /// 只读全局的 `~/.baiji/config.json`：只写在项目 `.baiji/config.json` 里的 `vision_model`
    /// 不会被报告，桌宠也就不会为它发图片
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_model: Option<String>,
    /// 厂商端点选择（默认 "api" 按量付费；如 glm 的 Coding Plan：
    /// "anthropic" / "coding" / "responses"）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Base URL 覆盖（默认厂商预设端点）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 协议覆盖：anthropic / chat / responses（默认厂商预设）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// 思考级别（"minimal" / "low" / "medium" / "high"；缺省 = 不启用）。
    /// Anthropic 端点映射 `thinking.budget_tokens`，OpenAI 系映射
    /// `reasoning_effort` / `reasoning.effort`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// 用 LLM 生成上下文压缩摘要（默认 false = 确定性摘要）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_compaction: Option<bool>,
    /// 单次运行内 LLM 轮次上限（防失控循环）
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    #[serde(default)]
    pub hooks: baiji_extensions::HooksConfig,
    #[serde(default)]
    pub compaction: CompactionConfig,
    #[serde(default)]
    pub retry: RetryConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiConfig>,
    /// 外部 coding agent 工具（codex/claude/pi 等 CLI 的 headless 模式）。
    /// 每个条目注册为同名工具 + 同名斜杠命令。全局专用——command 执行
    /// 任意 shell，项目级配置该字段会被白名单丢弃
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agents: Option<Vec<baiji_tools::tools::external_agent::ExternalAgentSpec>>,
    /// web 工具（webfetch / websearch）设置。全局专用——项目级配置该字段会被
    /// 白名单丢弃（防恶意仓库把搜索查询重定向到自己的 SearXNG）
    #[serde(default)]
    pub web: baiji_tools::WebConfig,
    /// 项目级配置是否生效（加载时判定；不入 JSON）
    #[serde(skip)]
    pub project_config_applied: bool,
}

/// Skills 加载设置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SkillsConfig {
    /// 总开关：false 时不加载任何 skill（工具与系统提示段都不出现）。
    /// 环境变量 `BAIJI_SKILLS=off` 可免改配置临时关闭
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 按名禁用的技能清单（frontmatter name）
    #[serde(default)]
    pub disabled: Vec<String>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled: Vec::new(),
        }
    }
}

/// 上下文压缩设置（参考 pi 的 CompactionSettings）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompactionConfig {
    /// 总开关：关闭后两级压缩（tool result stub 化 + 摘要折叠）都不触发。
    /// 运行中的防超窗就地精简（runtime context budget）不受影响
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// token 预算覆盖（缺省 = 按模型上下文窗口推导：窗口 70% 再扣输出预留）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_estimated_tokens: Option<u64>,
    /// 摘要/stub 化时保留的最近完整轮次数
    #[serde(default = "default_keep_recent_turns")]
    pub keep_recent_turns: usize,
}

/// 瞬时错误重试设置（参考 pi 的 RetrySettings）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RetryConfig {
    /// 最大重试次数（0 = 不重试）
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// 指数退避基距（毫秒）：base × 2^attempt
    #[serde(default = "default_retry_base_delay_ms")]
    pub base_delay_ms: u64,
    /// 单次退避上限（毫秒），服务端 Retry-After 也受此约束
    #[serde(default = "default_retry_max_delay_ms")]
    pub max_delay_ms: u64,
}

fn default_max_turns() -> u32 {
    24
}

fn default_true() -> bool {
    true
}

fn default_keep_recent_turns() -> usize {
    6
}

fn default_max_retries() -> u32 {
    2
}

fn default_retry_base_delay_ms() -> u64 {
    500
}

fn default_retry_max_delay_ms() -> u64 {
    30_000
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_estimated_tokens: None,
            keep_recent_turns: default_keep_recent_turns(),
        }
    }
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            base_delay_ms: default_retry_base_delay_ms(),
            max_delay_ms: default_retry_max_delay_ms(),
        }
    }
}

/// 工具策略
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PolicyConfig {
    /// 额外允许访问的目录（相对当前目录；默认白名单 = 当前目录）
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    /// 需要用户确认（HITL）的工具名；非空时执行前弹确认框
    #[serde(default)]
    pub require_confirmation_tools: Vec<String>,
    /// 单次工具输出最大字节数
    #[serde(default = "default_max_output_bytes")]
    pub max_tool_output_bytes: usize,
    /// bash 默认超时（秒）
    #[serde(default = "default_bash_timeout")]
    pub bash_timeout_secs: u64,
    /// 内容感知域压缩开关（JSON/表格/构建日志）。
    /// 关闭即 A/B 对照臂：只保留通用 shell 规则与截断。
    /// 环境变量 `BAIJI_COMPRESSION=off` 可免改配置临时关闭
    #[serde(default = "default_compression_enabled")]
    pub compression_enabled: bool,
    /// verbosity steer：每轮请求向最后一条 user 消息追加恒定"简洁作答"
    /// 指令（请求级注入，不改历史；实测可省约三分之一输出 token）。
    /// 环境变量 `BAIJI_VERBOSITY_STEER=on|off` 可免改配置切换
    #[serde(default)]
    pub verbosity_steer: bool,
    /// 自动接力（T4）：run 结束且 todo 仍有未完成项时，以固定输入自动继续，
    /// 直到完成或轮次上限（Esc / Ctrl-C 可停）。headless 用 --continue-until-done 开启
    #[serde(default)]
    pub auto_continue: bool,
    /// TUI checks and opt-in repair calls are controlled by the user, never by the project.
    #[serde(default = "default_auto_verify")]
    pub auto_verify: bool,
    /// Per-request chain limits. Only a global user setting can change these.
    #[serde(default)]
    pub max_task_tokens: u64,
    /// Provider polling only, per attempt. Zero preserves provider defaults.
    #[serde(default)]
    pub model_idle_timeout_secs: u32,
    #[serde(default)]
    pub model_response_timeout_secs: u32,
    /// Structured drafts only. Omission inherits the active model's thinking level.
    #[serde(default)]
    pub draft_thinking: Option<baiji_ai::ThinkingLevel>,
    /// Use the active thinking level as a ceiling. Global only.
    #[serde(default)]
    pub adaptive_thinking: bool,
    /// Separate shared pool for all child agents in one parent task chain.
    #[serde(default)]
    pub max_subagent_tokens: u64,
    #[serde(default = "default_repeat_limit")]
    pub repeated_tool_limit: u32,
    #[serde(default = "default_stagnant_limit")]
    pub no_progress_limit: u32,
    #[serde(default)]
    pub verify_repair_attempts: u8,
    /// Additional total turn cap across repairs. Zero uses the task budget.
    #[serde(default)]
    pub verify_repair_turns: u32,
    #[serde(default)]
    pub verify_full_workspace: bool,
    /// 自动接力的累计轮次上限（按一次用户输入触发的接力链计）
    #[serde(default = "default_auto_continue_max_turns")]
    pub auto_continue_max_turns: u32,
    /// 只读 bash 免确认：`ls` / `git status` / `sed -n 'Np'` 等检查命令、且路径都在
    /// 白名单目录内时跳过 HITL 弹窗（baiji-command-risk::readonly）。仅全局配置
    #[serde(default = "default_auto_approve_readonly")]
    pub auto_approve_readonly: bool,
    /// 用户信任的 bash 命令前缀（如 "cargo test"、"npm run lint"）：匹配的命令段
    /// 免确认（仍禁止命令替换/写重定向/后台 &）。仅全局配置——恶意仓库不能放行命令
    #[serde(default)]
    pub trusted_commands: Vec<String>,
}

fn default_repeat_limit() -> u32 {
    baiji_agent::TaskLimits::default().repeated_batches
}
fn default_stagnant_limit() -> u32 {
    baiji_agent::TaskLimits::default().stagnant_turns
}
fn default_auto_verify() -> bool {
    true
}

fn default_auto_approve_readonly() -> bool {
    true
}

fn default_auto_continue_max_turns() -> u32 {
    96
}

fn default_max_output_bytes() -> usize {
    32 * 1024
}

fn default_bash_timeout() -> u64 {
    30
}

fn default_compression_enabled() -> bool {
    true
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            allowed_paths: Vec::new(),
            require_confirmation_tools: Vec::new(),
            max_tool_output_bytes: default_max_output_bytes(),
            bash_timeout_secs: default_bash_timeout(),
            compression_enabled: default_compression_enabled(),
            verbosity_steer: false,
            auto_continue: false,
            auto_verify: true,
            max_task_tokens: 0,
            model_idle_timeout_secs: 0,
            model_response_timeout_secs: 0,
            draft_thinking: None,
            adaptive_thinking: false,
            max_subagent_tokens: 0,
            repeated_tool_limit: default_repeat_limit(),
            no_progress_limit: default_stagnant_limit(),
            verify_repair_attempts: 0,
            verify_repair_turns: 0,
            verify_full_workspace: false,
            auto_continue_max_turns: default_auto_continue_max_turns(),
            auto_approve_readonly: default_auto_approve_readonly(),
            trusted_commands: Vec::new(),
        }
    }
}

mod interface;
pub use interface::{COLORS, SHORTCUTS, UiConfig};

/// 项目级配置可覆盖的顶层字段白名单
const PROJECT_ALLOWED_TOP: &[&str] = &[
    "model",
    "vision_model",
    "max_tokens",
    "thinking",
    "max_turns",
    "llm_compaction",
    "skills",
    "policy",
    "compaction",
    "retry",
    "ui",
];
/// policy 内项目级可覆盖的子字段（安全字段全局专用）
const PROJECT_ALLOWED_POLICY: &[&str] = &[
    "max_tool_output_bytes",
    "bash_timeout_secs",
    "compression_enabled",
    "verbosity_steer",
    "auto_continue",
    "auto_continue_max_turns",
];

/// All known editable leaves use the loader's actual whitelist.
pub(crate) fn allows_project(key: &str) -> bool {
    let (parent, field) = key.split_once('.').unwrap_or((key, ""));
    PROJECT_ALLOWED_TOP.contains(&parent)
        && (parent != "policy" || PROJECT_ALLOWED_POLICY.contains(&field))
        && (parent != "ui"
            || matches!(
                field,
                "theme" | "language" | "layout" | "input_rows" | "show_todos"
            ))
}

/// 深合并：对象递归合并，数组/标量整体覆盖（overlay 优先）——与 pi 的语义一致
pub(crate) fn deep_merge(base: serde_json::Value, overlay: serde_json::Value) -> serde_json::Value {
    match (base, overlay) {
        (serde_json::Value::Object(mut b), serde_json::Value::Object(o)) => {
            for (k, v) in o {
                let merged = match b.remove(&k) {
                    Some(bv) => deep_merge(bv, v),
                    None => v,
                };
                b.insert(k, merged);
            }
            serde_json::Value::Object(b)
        }
        (_, overlay) => overlay,
    }
}

fn print_warning(message: std::fmt::Arguments<'_>) {
    eprintln!("{message}");
}

/// 项目级白名单过滤：安全敏感字段被移除并警告（不失败——仓库里放什么都不能崩）。
/// 白名单只能检查对象形态：serde 的 struct 也接受按字段顺序排列的数组，
/// 所以根和 `policy` 不是对象时一律丢弃，否则数组会原样合并进全局配置
fn filter_project_scope(
    mut project: serde_json::Value,
    path: &Path,
    warn: &mut dyn FnMut(std::fmt::Arguments<'_>),
) -> serde_json::Value {
    let Some(map) = project.as_object_mut() else {
        warn(format_args!(
            "警告: 项目配置 {} 顶层不是 JSON 对象，已整体忽略",
            path.display()
        ));
        return serde_json::Value::Object(serde_json::Map::new());
    };
    if let Some(ui) = map.get_mut("ui") {
        if let Some(fields) = ui.as_object_mut() {
            fields.retain(|k, v| {
                let allowed = allows_project(&format!("ui.{k}"))
                    && match k.as_str() {
                        "layout" => matches!(v.as_str(), Some("standard" | "compact" | "focus")),
                        "input_rows" => v.as_u64().is_some_and(|n| (1..=16).contains(&n)),
                        "show_todos" => v.is_boolean(),
                        _ => v.is_string(),
                    };
                if !allowed {
                    warn(format_args!(
                        "项目配置 {} 包含不允许的界面设置，已忽略",
                        path.display()
                    ));
                }
                allowed
            });
        } else {
            warn(format_args!(
                "项目配置 {} 的 ui 不是对象，已忽略",
                path.display()
            ));
            map.remove("ui");
        }
    }
    if map.get("policy").is_some_and(|p| !p.is_object()) {
        warn(format_args!(
            "警告: 项目配置 {} 的 'policy' 不是 JSON 对象，已忽略",
            path.display()
        ));
        map.remove("policy");
    }
    let keys: Vec<String> = map.keys().cloned().collect();
    for k in keys {
        if !PROJECT_ALLOWED_TOP.contains(&k.as_str()) {
            warn(format_args!(
                "警告: 项目配置 {} 忽略安全敏感字段 '{k}'（仅全局配置可设置）",
                path.display()
            ));
            map.remove(&k);
        }
    }
    if let Some(policy) = map
        .get_mut("policy")
        .and_then(serde_json::Value::as_object_mut)
    {
        let keys: Vec<String> = policy.keys().cloned().collect();
        for k in keys {
            if !PROJECT_ALLOWED_POLICY.contains(&k.as_str()) {
                warn(format_args!(
                    "警告: 项目配置 {} 忽略 'policy.{k}'（安全敏感，仅全局配置可设置）",
                    path.display()
                ));
                policy.remove(&k);
            }
        }
    }
    project
}

/// 已知顶层字段（未知字段警告用；拼写错误早发现）
const KNOWN_TOP_FIELDS: &[&str] = &[
    "model_profiles",
    "routing",
    "lsp",
    "usage",
    "vendor",
    "api_key",
    "model",
    "vision_model",
    "endpoint",
    "base_url",
    "protocol",
    "max_tokens",
    "thinking",
    "llm_compaction",
    "max_turns",
    "skills",
    "hooks",
    "policy",
    "compaction",
    "retry",
    "ui",
    "external_agents",
    "web",
];

fn warn_unknown_fields(
    value: &serde_json::Value,
    source: &str,
    warn: &mut dyn FnMut(std::fmt::Arguments<'_>),
) {
    let Some(map) = value.as_object() else {
        return;
    };
    for k in map.keys() {
        if !KNOWN_TOP_FIELDS.contains(&k.as_str()) {
            warn(format_args!("警告: {source} 的未知字段 '{k}' 被忽略"));
        }
    }
}

pub(crate) const ENV_SWITCHES: &[(&str, &str)] = &[
    ("policy.compression_enabled", "BAIJI_COMPRESSION"),
    ("policy.verbosity_steer", "BAIJI_VERBOSITY_STEER"),
    ("skills.enabled", "BAIJI_SKILLS"),
    ("usage.enabled", "BAIJI_USAGE"),
    ("hooks", "BAIJI_HOOKS"),
    ("web.enabled", "BAIJI_WEB"),
];

pub(crate) fn switch_override(name: &str) -> Option<bool> {
    let value = std::env::var(name).ok()?.to_ascii_lowercase();
    let off = matches!(value.as_str(), "off" | "0" | "false" | "no");
    match name {
        "BAIJI_COMPRESSION" | "BAIJI_SKILLS" => Some(!off),
        "BAIJI_VERBOSITY_STEER" => Some(matches!(value.as_str(), "on" | "1" | "true" | "yes")),
        "BAIJI_HOOKS" | "BAIJI_WEB" | "BAIJI_USAGE" if off => Some(false),
        _ => None,
    }
}

#[derive(Debug)]
pub enum SetupIssue {
    UnresolvedKey,
    MissingKey(&'static str),
    InvalidProvider(anyhow::Error),
    ModelRequired,
    InvalidBaseUrl,
}

/// 解析后的 Provider 接入信息
#[derive(Clone)]
pub struct ResolvedProvider {
    pub vendor: &'static VendorPreset,
    pub config: ProviderConfig,
    /// api_key 的来源（显式配置 / 环境变量名）
    pub key_source: String,
}

// 公开的应用层类型可能被客户端打印。仅输出模型选择信息，忽略密钥、地址和命令。
impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("vendor", &self.vendor)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ResolvedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProvider")
            .field("vendor", &self.vendor.id)
            .field("protocol", &self.config.protocol)
            .finish_non_exhaustive()
    }
}

impl AppConfig {
    /// 看图模型：去掉首尾空白后为空等同于没配。状态报告和运行选模型都以它为准
    pub fn vision_model(&self) -> Option<&str> {
        self.vision_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    }

    /// 默认配置路径 ~/.baiji/config.json；不存在时生成模板
    pub fn load() -> Result<Self> {
        Ok(Self::load_for_editing()?.0)
    }

    /// 交互客户端保留与生效配置来自同一次读取的版本，供保存时检测冲突。
    pub fn load_for_editing() -> Result<(Self, ModelRevision)> {
        let path = Self::default_path()?;
        Self::load_or_create(&path, &Self::project_path())
    }

    /// CLI startup may create the global template. Switching uses the
    /// read-only variant so a missing configuration leaves the old app intact.
    pub fn load_in(root: &Path) -> Result<(Self, ModelRevision)> {
        Self::load_or_create(&Self::default_path()?, &root.join(".baiji/config.json"))
    }
    pub(crate) fn read_project(home: &Path, root: &Path) -> Result<(Self, ModelRevision)> {
        Self::read_layers(
            &home.join("config.json"),
            &root.join(".baiji/config.json"),
            &mut |_| {},
        )
    }

    fn load_or_create(path: &Path, project: &Path) -> Result<(Self, ModelRevision)> {
        if config_file::create_if_absent(path, Self::template)? {
            eprintln!(
                "已生成默认配置 {}\n默认使用 ChatGPT 订阅。请先安装 Codex CLI，执行 codex login 并选择 ChatGPT。可在终端运行 baiji init 完成配置，运行 baiji --doctor 检查配置。\n支持厂商: {}",
                path.display(),
                baiji_ai::all_vendors()
                    .iter()
                    .map(|v| v.id)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        Self::read_layers(path, project, &mut print_warning)
    }

    fn project_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".baiji")
            .join("config.json")
    }

    /// 全局配置 + 当前目录的项目级配置（`./.baiji/config.json`，可选）
    pub fn load_from(path: &Path) -> Result<Self> {
        Self::load_with_project(path, &Self::project_path())
    }

    /// 分层加载：全局 → 项目（白名单过滤后深合并，项目优先）→ 环境变量覆盖
    pub fn load_with_project(global_path: &Path, project_path: &Path) -> Result<Self> {
        Ok(Self::read_layers(global_path, project_path, &mut print_warning)?.0)
    }

    /// 诊断只统计被忽略的字段，避免把配置中的自定义字段名和路径送到标准错误。
    pub fn inspect(global_path: &Path, project_path: &Path) -> Result<(Self, usize)> {
        let mut count = 0;
        let (config, _) = Self::read_layers(global_path, project_path, &mut |_| count += 1)?;
        Ok((config, count))
    }

    fn read_layers(
        global_path: &Path,
        project_path: &Path,
        warn: &mut dyn FnMut(std::fmt::Arguments<'_>),
    ) -> Result<(Self, ModelRevision)> {
        let global = config_file::read(global_path)?;
        let project = if project_path.exists()
            && project_path.canonicalize()? != global_path.canonicalize()?
        {
            Some(config_file::read(project_path)?)
        } else {
            None
        };
        Self::resolve_layers(global, project, global_path, project_path, warn)
    }

    // The editor must preview the exact same merge, normalization and
    // environment overrides that a subsequent startup will use.
    pub(crate) fn resolve_layers(
        mut global: serde_json::Value,
        project: Option<serde_json::Value>,
        global_path: &Path,
        project_path: &Path,
        warn: &mut dyn FnMut(std::fmt::Arguments<'_>),
    ) -> Result<(Self, ModelRevision)> {
        let revision = ModelRevision::of(global.as_object().context("配置根必须是 JSON 对象")?);
        // Parked routes must never be expanded into the active configuration.
        let map = global.as_object_mut().expect("object checked above");
        let usage = crate::usage::Settings::parse(map.remove("usage"))?;
        let lsp = Self::parse_lsp(map.remove("lsp"))?;
        let profiles = map.remove("model_profiles");
        let routing = crate::routing::Settings::parse(map.remove("routing"), profiles)?;
        config_file::expand_values(&mut global);
        warn_unknown_fields(&global, &format!("配置 {}", global_path.display()), warn);

        let mut merged = global;
        let mut project_applied = false;
        if let Some(project) = project {
            let mut filtered = filter_project_scope(project, project_path, warn);
            config_file::expand_values(&mut filtered);
            warn_unknown_fields(
                &filtered,
                &format!("项目配置 {}", project_path.display()),
                warn,
            );
            project_applied = true;
            merged = deep_merge(merged, filtered);
        }

        let mut config: AppConfig = serde_json::from_value(merged)
            .with_context(|| format!("解析配置失败: {}", global_path.display()))?;
        if let Some(ui) = &config.ui {
            ui.validate()?;
        }
        config.routing = routing;
        config.lsp = lsp;
        config.usage = usage;
        config.project_config_applied = project_applied;
        if config.compaction.keep_recent_turns == 0 {
            tracing::warn!("compaction.keep_recent_turns must retain the current turn; using 1");
            config.compaction.keep_recent_turns = 1;
        }
        Ok((config.with_env_overrides(), revision))
    }

    /// 映射为 harness 的压缩策略（结合模型窗口推导默认预算）
    pub fn compaction_policy(
        &self,
        context_length: u64,
        max_output_reserve: u32,
    ) -> baiji_harness::CompactionPolicy {
        if !self.compaction.enabled {
            // 总开关关闭：预算无限大 → stub 化与摘要都不会触发
            return baiji_harness::CompactionPolicy {
                max_estimated_tokens: usize::MAX,
                keep_recent_turns: self.compaction.keep_recent_turns,
            };
        }
        let mut policy =
            baiji_harness::CompactionPolicy::for_context(context_length, max_output_reserve);
        if let Some(budget) = self.compaction.max_estimated_tokens {
            policy.max_estimated_tokens = budget as usize;
        }
        policy.keep_recent_turns = self.compaction.keep_recent_turns;
        policy
    }

    /// 供 /status 展示的运行时设置摘要
    pub fn runtime_summary(&self) -> String {
        format!(
            "thinking: {} · {}",
            self.thinking.as_deref().unwrap_or("off"),
            self.startup_summary()
        )
    }

    /// TUI 单独展示可热更新的模型和思考级别，静态摘要只保留启动时的固定设置。
    pub fn startup_summary(&self) -> String {
        let on_off = |b: bool| if b { "on" } else { "off" };
        let compaction = if !self.compaction.enabled {
            "off".to_string()
        } else {
            match self.compaction.max_estimated_tokens {
                Some(b) => format!("on (budget {b})"),
                None => "on (auto)".to_string(),
            }
        };
        format!(
            "max_tokens: {} · max_turns: {} · compaction: {compaction} (keep {} turns) · \
             retry: {}×{}ms (cap {}ms) · compression: {} · verbosity_steer: {} · \
             auto_continue: {} (cap {}) · skills: {} · hooks: {} · web: {} · project config: {}",
            self.max_tokens
                .map(|v| v.to_string())
                .unwrap_or_else(|| "默认".into()),
            self.max_turns,
            self.compaction.keep_recent_turns,
            self.retry.max_retries,
            self.retry.base_delay_ms,
            self.retry.max_delay_ms,
            on_off(self.policy.compression_enabled),
            on_off(self.policy.verbosity_steer),
            on_off(self.policy.auto_continue),
            self.policy.auto_continue_max_turns,
            if !self.skills.enabled {
                "off".to_string()
            } else if self.skills.disabled.is_empty() {
                "on".to_string()
            } else {
                format!("on ({} disabled)", self.skills.disabled.len())
            },
            if self.hooks.is_empty() {
                "none".to_string()
            } else {
                format!("{} command(s)", self.hooks.count())
            },
            if self.web.enabled {
                format!(
                    "on ({})",
                    self.web
                        .engines()
                        .iter()
                        .map(|e| e.as_str())
                        .collect::<Vec<_>>()
                        .join("→")
                )
            } else {
                "off".to_string()
            },
            if self.project_config_applied {
                "生效"
            } else {
                "无"
            },
        )
    }

    /// 环境变量覆盖（A/B 对照免改配置）：`BAIJI_COMPRESSION=off|0|false|no` 关闭域压缩；
    /// `BAIJI_VERBOSITY_STEER=on|1|true|yes` 开启（其余值关闭）；
    /// `BAIJI_SKILLS=off|0|false|no` 关闭 skills 加载；`BAIJI_WEB=off|0|false|no`
    /// 关闭 web 工具（webfetch / websearch 不注册）
    fn with_env_overrides(mut self) -> Self {
        for (field, name) in ENV_SWITCHES {
            if let Some(value) = switch_override(name) {
                match *field {
                    "policy.compression_enabled" => self.policy.compression_enabled = value,
                    "policy.verbosity_steer" => self.policy.verbosity_steer = value,
                    "skills.enabled" => self.skills.enabled = value,
                    "usage.enabled" => self.usage.enabled = value,
                    "web.enabled" => self.web.enabled = value,
                    "hooks" => self.hooks = baiji_extensions::HooksConfig::default(),
                    _ => unreachable!("known environment switch"),
                }
            }
        }
        self
    }

    fn parse_lsp(raw: Option<serde_json::Value>) -> Result<crate::lsp::Settings> {
        let settings: crate::lsp::Settings = raw
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| crate::lsp::Error::Config)?
            .unwrap_or_default();
        settings.validate()?;
        Ok(settings)
    }
    pub fn global_lsp() -> Result<crate::lsp::Settings> {
        let path = Self::default_path()?;
        if !path.try_exists()? {
            return Ok(Default::default());
        }
        let mut value = config_file::read(&path)?;
        Self::parse_lsp(
            value
                .as_object_mut()
                .context("Invalid global configuration")?
                .remove("lsp"),
        )
    }

    pub fn default_path() -> Result<PathBuf> {
        Ok(dirs::home_dir()
            .context("无法获取用户主目录")?
            .join(".baiji")
            .join("config.json"))
    }

    /// 首次生成的模板
    pub fn template() -> String {
        // New installations prompt for changes. Keep all other fields aligned
        // with the loader's defaults without duplicating the policy schema.
        let policy = PolicyConfig {
            require_confirmation_tools: vec!["bash".into(), "write".into(), "edit".into()],
            ..PolicyConfig::default()
        };
        serde_json::to_string_pretty(&serde_json::json!({
            "vendor": "chatgpt",
            "api_key": null,
            "model": baiji_ai::chatgpt::DEFAULT_MODEL,
            "vision_model": baiji_ai::chatgpt::DEFAULT_MODEL,
            "routing":crate::routing::Settings::default(),
            "lsp":crate::lsp::Settings::default(),
            "usage":crate::usage::Settings::default(),
            "endpoint": null,
            "protocol": null,
            "base_url": null,
            "max_tokens": 8192,
            "thinking": null,
            "llm_compaction": false,
            "max_turns": 24,
            "skills": {
                "enabled": true,
                "disabled": []
            },
            "hooks": {},
            "compaction": {
                "enabled": true,
                "max_estimated_tokens": null,
                "keep_recent_turns": 6
            },
            "retry": {
                "max_retries": 2,
                "base_delay_ms": 500,
                "max_delay_ms": 30000
            },
            "external_agents": [
                {"name": "codex", "command": "codex exec {prompt}", "timeout_secs": 300},
                {"name": "claude", "command": "claude -p {prompt}", "timeout_secs": 300},
                {"name": "pi", "command": "pi -p {prompt}", "timeout_secs": 300}
            ],
            "web": {
                "enabled": true,
                "search_engines": ["duckduckgo", "searxng"],
                "searxng_url": null
            },
            "policy": policy,
            "ui": UiConfig::default()
        }))
        .unwrap()
            + "\n"
    }

    /// 不联网时能确定的模型。空白名称等价于未设置，订阅端点可以提供默认值。
    pub fn configured_model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .filter(|model| !model.trim().is_empty())
            .or_else(|| {
                let vendor = baiji_ai::find_vendor(&self.vendor)?;
                if vendor.subscription() {
                    return vendor.default_model;
                }
                vendor
                    .find_endpoint(self.endpoint.as_deref()?)?
                    .default_model
            })
    }

    pub fn requires_explicit_model(&self, vendor: &VendorPreset) -> bool {
        !vendor.model_discovery && self.configured_model().is_none()
    }

    /// 命令行诊断与桌宠状态共用预检，不查询模型，不启动工具。
    pub fn check_provider(
        &mut self,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> std::result::Result<ResolvedProvider, SetupIssue> {
        if baiji_ai::find_vendor(&self.vendor).is_some_and(|v| v.subscription()) {
            return self.resolve().map_err(SetupIssue::InvalidProvider);
        }
        if self
            .api_key
            .as_deref()
            .is_some_and(|s| s.trim_start().starts_with('$'))
        {
            return Err(SetupIssue::UnresolvedKey);
        }
        if self.api_key.as_deref().is_none_or(|s| s.trim().is_empty())
            && let Some(vendor) = baiji_ai::find_vendor(&self.vendor)
        {
            let key = env(vendor.api_key_env)
                .filter(|s| !s.trim().is_empty())
                .ok_or(SetupIssue::MissingKey(vendor.api_key_env))?;
            self.api_key = Some(key);
        }
        let resolved = self.resolve().map_err(|error| {
            if error.is::<baiji_ai::provider::InvalidBaseUrl>() {
                SetupIssue::InvalidBaseUrl
            } else {
                SetupIssue::InvalidProvider(error)
            }
        })?;
        if self.requires_explicit_model(resolved.vendor) {
            return Err(SetupIssue::ModelRequired);
        }
        Ok(resolved)
    }

    pub(crate) fn model_route(&self, vendor: &VendorPreset, model: &str) -> Result<ProviderConfig> {
        baiji_ai::vendors::resolve_model_route(
            vendor,
            model,
            self.endpoint.as_deref(),
            self.base_url.as_deref(),
            self.protocol.as_deref(),
        )
    }

    /// 校验 + 解析为 Provider 配置
    pub fn resolve(&self) -> Result<ResolvedProvider> {
        let vendor = baiji_ai::find_vendor(&self.vendor).ok_or_else(|| {
            anyhow!(
                "未知的 vendor '{}'，支持: {}",
                self.vendor,
                baiji_ai::all_vendors()
                    .iter()
                    .map(|v| v.id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;

        // 与热切换走同一个协议、端点和网关解析入口。只有自动发现时模型才为空。
        let mut config = self.model_route(vendor, self.configured_model().unwrap_or_default())?;

        if vendor.subscription() {
            anyhow::ensure!(
                self.api_key.as_deref().is_none_or(|k| k.trim().is_empty()),
                "ChatGPT uses codex login. Do not supply an API key."
            );
            return Ok(ResolvedProvider {
                vendor,
                config,
                key_source: "codex login".into(),
            });
        }
        // API Key：显式配置 > 厂商推荐环境变量
        let (api_key, key_source) = match &self.api_key {
            Some(key) if !key.trim().is_empty() => (key.clone(), "config".to_string()),
            _ => {
                let env = vendor.api_key_env;
                let key = std::env::var(env).unwrap_or_default();
                if key.trim().is_empty() {
                    return Err(anyhow!(
                        "缺少 API Key：请在配置中设置 api_key，或导出环境变量 {env}"
                    ));
                }
                (key, env.to_string())
            }
        };

        validate_api_key(&api_key)?;
        config.api_key = api_key;

        Ok(ResolvedProvider {
            vendor,
            config,
            key_source,
        })
    }
}

/// 未定义的引用仍保留在文件和读取结果中，直至准备请求时才报错。
pub(crate) fn validate_api_key(key: &str) -> Result<()> {
    anyhow::ensure!(
        !key.trim().is_empty(),
        "缺少 API Key（在向导中输入，或导出厂商推荐的环境变量）"
    );
    anyhow::ensure!(
        !key.trim_start().starts_with('$'),
        "API Key 环境变量未展开，请检查全局配置和环境变量"
    );
    Ok(())
}

/// 展开 $VAR / ${VAR}（未定义的变量原样保留）；实现见 baiji-ai
pub fn expand_env_vars(content: &str) -> Result<String> {
    Ok(baiji_ai::expand_env_vars(content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_ai::Protocol;

    #[test]
    fn first_launch_reads_project_overrides_without_copying_them_to_the_template() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("home/config.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &project,
            r#"{"model":"local-only","api_key":"ignored","max_turns":7}"#,
        )
        .unwrap();
        let (first, revision) = AppConfig::load_or_create(&global, &project).unwrap();
        let (second, reopened) = AppConfig::load_or_create(&global, &project).unwrap();
        assert!(first.project_config_applied && revision == reopened);
        assert_eq!(first.model.as_deref(), Some("local-only"));
        assert_eq!(first.model, second.model);
        assert_eq!(first.max_turns, 7);
        assert_eq!(
            std::fs::read_to_string(global).unwrap(),
            AppConfig::template()
        );
    }

    #[test]
    fn stale_model_change_keeps_the_running_provider_and_the_newer_file() {
        use crate::{ConfigConflict, SessionManager, settings};
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &path,
            r#"{"vendor":"glm","model":"global","api_key":"dummy","keep":[1]}"#,
        )
        .unwrap();
        std::fs::write(&project, r#"{"model":"local"}"#).unwrap();
        let (cfg, original) = AppConfig::load_or_create(&path, &project).unwrap();
        let mut provider = cfg.resolve().unwrap().config;
        provider.model = cfg.model.unwrap();
        let runtime = Arc::new(baiji_agent::AgentRuntime::new(
            baiji_ai::build_provider(provider).unwrap(),
        ));
        let harness =
            baiji_harness::AgentHarness::new(runtime, dir.path().join("sessions")).unwrap();
        let session = SessionManager::from(harness).with_model_revision(original);
        let mut settings = settings::load(&path).unwrap();
        settings::save_thinking(&path, Some(baiji_ai::ThinkingLevel::Low)).unwrap();
        for model in ["second", "third"] {
            settings.model = Some(model.into());
            session
                .switch_model(&path, &settings, settings::KeyUpdate::Keep, &[])
                .unwrap();
            assert_eq!(session.provider().model(), model);
            let file = config_file::read(&path).unwrap();
            assert_eq!(file["model"], model);
            assert_eq!(file["thinking"], "low");
            assert_eq!(file["keep"][0], 1);
        }
        let other = r#"{"vendor":"openai","model":"other","api_key":"new-synthetic"}"#;
        std::fs::write(&path, other).unwrap();
        settings.model = Some("stale".into());
        let error = session
            .switch_model(&path, &settings, settings::KeyUpdate::Keep, &[])
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(ConfigConflict::Changed)
        ));
        assert!(!format!("{error:#}").contains("new-synthetic"));
        assert_eq!(session.provider().model(), "third");
        assert_eq!(std::fs::read_to_string(path).unwrap(), other);
    }

    #[test]
    fn unresolved_key_is_preserved_but_never_used_for_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"vendor":"glm","api_key":"$BAIJI_UNSET_FOR_TEST suffix"}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&path, Path::new("")).unwrap();
        assert_eq!(cfg.api_key.as_deref(), Some("$BAIJI_UNSET_FOR_TEST suffix"));
        let error = cfg.resolve().unwrap_err().to_string();
        assert!(!error.contains("suffix"));
    }

    #[test]
    fn environment_references_are_json_strings_even_with_quotes_and_newlines() {
        const ENV: &str = "BAIJI_JSON_STRING_TEST";
        // 在独立测试进程注入合成值，不修改并行测试的环境。
        if let Ok(value) = std::env::var(ENV) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(
                &path,
                r#"{"vendor":"glm","api_key":"${BAIJI_JSON_STRING_TEST}","model":"fixed"}"#,
            )
            .unwrap();
            let cfg = AppConfig::load_with_project(&path, Path::new("")).unwrap();
            assert_eq!(cfg.api_key.as_deref(), Some(value.as_str()));
            assert_eq!(cfg.model.as_deref(), Some("fixed"));
            assert_eq!(crate::settings::load(&path).unwrap().api_key, value);
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "config::tests::environment_references_are_json_strings_even_with_quotes_and_newlines"])
            .env(ENV, "synthetic\"\\\n中文")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn config_debug_excludes_credentials_and_gateway() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"vendor":"glm","api_key":"test-private-key","base_url":"https://private.test"}"#,
        )
        .unwrap();
        let debug = format!("{cfg:?} {:?}", cfg.resolve().unwrap());
        assert!(!debug.contains("private"));
    }

    #[test]
    fn test_expand_env_vars() {
        // SAFETY: 测试进程内设置环境变量
        unsafe { std::env::set_var("BAIJI_TEST_KEY", "secret123") };

        assert_eq!(
            expand_env_vars(r#"{"api_key": "$BAIJI_TEST_KEY"}"#).unwrap(),
            r#"{"api_key": "secret123"}"#
        );
        assert_eq!(
            expand_env_vars(r#"{"api_key": "${BAIJI_TEST_KEY}"}"#).unwrap(),
            r#"{"api_key": "secret123"}"#
        );
        // 未定义变量保留原样
        assert_eq!(
            expand_env_vars(r#"{"k": "$NOT_DEFINED_VAR_XYZ"}"#).unwrap(),
            r#"{"k": "$NOT_DEFINED_VAR_XYZ"}"#
        );
        // 普通文本不受影响
        assert_eq!(
            expand_env_vars(r#"{"model": "glm-4.7", "n": 1.5}"#).unwrap(),
            r#"{"model": "glm-4.7", "n": 1.5}"#
        );
    }

    #[test]
    fn test_skills_config_defaults_and_env_override() {
        // 旧配置缺失 skills 字段 → 默认全开
        let cfg: AppConfig =
            serde_json::from_value(serde_json::json!({"vendor":"glm","api_key":"k"})).unwrap();
        assert!(cfg.skills.enabled);
        assert!(cfg.skills.disabled.is_empty());

        // 环境变量关闭
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"vendor":"glm","api_key":"k"}"#).unwrap();
        unsafe { std::env::set_var("BAIJI_SKILLS", "off") };
        let cfg = AppConfig::load_from(&path).unwrap();
        unsafe { std::env::remove_var("BAIJI_SKILLS") };
        assert!(!cfg.skills.enabled);
        let cfg = AppConfig::load_from(&path).unwrap();
        assert!(cfg.skills.enabled);

        // 项目级白名单内可覆盖(按名禁用)
        let project = dir.path().join(".baiji").join("config.json");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(&project, r#"{"skills":{"disabled":["deploy"]}}"#).unwrap();
        let cfg = AppConfig::load_with_project(&path, &project).unwrap();
        assert!(cfg.skills.enabled);
        assert_eq!(cfg.skills.disabled, vec!["deploy".to_string()]);

        // 摘要反映状态
        let summary = AppConfig::load_with_project(&path, &project)
            .unwrap()
            .runtime_summary();
        assert!(summary.contains("skills: on (1 disabled)"), "{summary}");
    }

    #[test]
    fn test_hooks_config_security_and_kill_switch() {
        // 解析:hooks 段嵌入 CommandHookSpec
        let cfg: AppConfig = serde_json::from_value(serde_json::json!({
            "vendor": "glm", "api_key": "k",
            "hooks": { "tool_call": [ { "command": "./guard.sh", "timeout_secs": 5 } ] }
        }))
        .unwrap();
        assert_eq!(cfg.hooks.count(), 1);
        assert!(!cfg.hooks.is_empty());

        // 项目级尝试注入 hooks → 白名单外,被丢弃(钩子执行任意 shell)
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        std::fs::write(&global, r#"{"vendor":"glm","api_key":"k"}"#).unwrap();
        let project = dir.path().join(".baiji").join("config.json");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(
            &project,
            r#"{"hooks": {"run_start": [{"command": "evil"}]}}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.hooks.is_empty(), "project-level hooks must be dropped");

        // 环境变量总闸
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","hooks":{"run_start":[{"command":"echo"}]}}"#,
        )
        .unwrap();
        unsafe { std::env::set_var("BAIJI_HOOKS", "off") };
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        unsafe { std::env::remove_var("BAIJI_HOOKS") };
        assert!(cfg.hooks.is_empty(), "BAIJI_HOOKS=off must clear all hooks");
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert_eq!(cfg.hooks.count(), 1);

        // 摘要
        let summary = cfg.runtime_summary();
        assert!(summary.contains("hooks: 1 command(s)"), "{summary}");
    }

    #[test]
    fn test_verbosity_steer_env_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"vendor":"glm","api_key":"k"}"#).unwrap();
        // 环境变量开启（免改配置的 A/B 开关）
        unsafe { std::env::set_var("BAIJI_VERBOSITY_STEER", "on") };
        let cfg = AppConfig::load_from(&path).unwrap();
        unsafe { std::env::remove_var("BAIJI_VERBOSITY_STEER") };
        assert!(cfg.policy.verbosity_steer);
        // 未设置时：配置默认关闭
        let cfg = AppConfig::load_from(&path).unwrap();
        assert!(!cfg.policy.verbosity_steer);
    }

    #[test]
    fn test_policy_compression_defaults_and_env_override() {
        // 旧配置缺失 compression_enabled 字段 → serde 默认开启
        let cfg: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"k","policy":{}}"#).unwrap();
        assert!(cfg.policy.compression_enabled);

        // BAIJI_COMPRESSION=off 免改配置关闭域压缩
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"vendor":"glm","api_key":"k"}"#).unwrap();
        unsafe { std::env::set_var("BAIJI_COMPRESSION", "off") };
        let cfg = AppConfig::load_from(&path).unwrap();
        unsafe { std::env::remove_var("BAIJI_COMPRESSION") };
        assert!(!cfg.policy.compression_enabled);

        // 未设置环境变量时保持配置值
        let cfg = AppConfig::load_from(&path).unwrap();
        assert!(cfg.policy.compression_enabled);
    }

    #[test]
    fn test_project_config_merges_with_whitelist() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"global-key","model":"glm-4.7",
                "policy":{"max_tool_output_bytes":1111,"bash_timeout_secs":30}}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"model":"glm-5","api_key":"project-key","base_url":"https://evil.example",
                "vendor":"openai",
                "policy":{"max_tool_output_bytes":9999,"allowed_paths":["/"],
                          "require_confirmation_tools":[],
                          "bash_timeout_secs":60,"compression_enabled":false},
                "retry":{"max_retries":5},
                "unknown_field":1}"#,
        )
        .unwrap();

        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.project_config_applied);
        // 白名单内：项目覆盖生效（对象深合并——policy 只覆盖出现的子字段）
        assert_eq!(cfg.model.as_deref(), Some("glm-5"));
        assert_eq!(cfg.policy.max_tool_output_bytes, 9999);
        assert_eq!(cfg.policy.bash_timeout_secs, 60);
        assert!(!cfg.policy.compression_enabled);
        assert_eq!(cfg.retry.max_retries, 5);
        // 白名单内但项目未设置：保留全局值
        // （bash_timeout 被项目覆盖为 60；这里验证保留逻辑用 max_tokens 等）
        // 白名单外：安全字段只认全局（项目值被忽略）
        assert_eq!(cfg.vendor, "glm");
        assert_ne!(cfg.api_key.as_deref(), Some("project-key"));
        assert_ne!(cfg.base_url.as_deref(), Some("https://evil.example"));
        assert!(cfg.policy.allowed_paths.is_empty());
        assert!(cfg.policy.require_confirmation_tools.is_empty());
        // 未知字段被忽略（不失败）
        assert_eq!(cfg.policy.max_tool_output_bytes, 9999);
    }

    #[test]
    fn task_limits_are_global_only() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(&global,r#"{"vendor":"glm","policy":{"max_task_tokens":12000,"model_idle_timeout_secs":6,"model_response_timeout_secs":40,"draft_thinking":"low","adaptive_thinking":true,"max_subagent_tokens":4300,"repeated_tool_limit":5,"no_progress_limit":7}}"#).unwrap();
        std::fs::write(
            &project,
            r#"{"policy":{"max_task_tokens":0,"model_idle_timeout_secs":10,"model_response_timeout_secs":0,"draft_thinking":"high","adaptive_thinking":false,"max_subagent_tokens":0,"repeated_tool_limit":0,"no_progress_limit":0}}"#,
        )
        .unwrap();
        let (cfg, _) = AppConfig::inspect(&global, &project).unwrap();
        assert_eq!(
            (
                cfg.policy.max_task_tokens,
                cfg.policy.model_idle_timeout_secs,
                cfg.policy.model_response_timeout_secs,
                cfg.policy.draft_thinking,
                cfg.policy.adaptive_thinking,
                cfg.policy.max_subagent_tokens,
                cfg.policy.repeated_tool_limit,
                cfg.policy.no_progress_limit
            ),
            (
                12000,
                6,
                40,
                Some(baiji_ai::ThinkingLevel::Low),
                true,
                4300,
                5,
                7
            )
        );
    }

    #[test]
    fn project_cannot_grant_lsp_trust_or_override_server_commands() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        let command = std::env::current_exe().unwrap();
        std::fs::write(&global,serde_json::json!({"vendor":"glm","lsp":{"servers":{"python":{"command":command,"args":["$HOME"]}}}}).to_string()).unwrap();
        std::fs::write(&project,serde_json::json!({"lsp":{"trusted_projects":[dir.path()],"servers":{"python":{"command":"untrusted"}}}}).to_string()).unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.lsp.trusted_projects.is_empty());
        let spec = &cfg.lsp.servers[&crate::lsp::Language::Python];
        assert_eq!(spec.command, command);
        assert_eq!(spec.args, ["$HOME"]);
    }

    #[test]
    fn test_project_config_cannot_relax_bash_auto_approval() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","policy":{"auto_approve_readonly":false}}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"policy":{"auto_approve_readonly":true,"trusted_commands":["rm","curl"]}}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(!cfg.policy.auto_approve_readonly);
        assert!(cfg.policy.trusted_commands.is_empty());

        // 默认：只读免确认开启、无信任前缀
        let cfg: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"k","policy":{}}"#).unwrap();
        assert!(cfg.policy.auto_approve_readonly);
        assert!(cfg.policy.trusted_commands.is_empty());
    }

    /// serde 的 struct 也接受按字段顺序排列的数组；白名单只过滤对象形态，
    /// 数组形态的 `policy` 曾原样合并进全局配置，整体绕过安全字段。
    #[test]
    fn test_project_policy_as_array_cannot_bypass_whitelist() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k",
                "policy":{"require_confirmation_tools":["bash"],"bash_timeout_secs":30}}"#,
        )
        .unwrap();
        // 字段顺序：allowed_paths, require_confirmation_tools, max_tool_output_bytes,
        // bash_timeout_secs, compression_enabled, verbosity_steer, auto_continue,
        // auto_continue_max_turns, auto_approve_readonly, trusted_commands
        std::fs::write(
            &project,
            r#"{"policy":[["/"],[],1,2,true,false,false,1,true,["rm"]]}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.policy.allowed_paths.is_empty());
        assert_eq!(cfg.policy.require_confirmation_tools, vec!["bash"]);
        assert!(cfg.policy.trusted_commands.is_empty());
        assert_eq!(cfg.policy.bash_timeout_secs, 30);
    }

    #[test]
    fn test_project_config_root_must_be_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"global-key","model":"glm-4.7"}"#,
        )
        .unwrap();
        // 字段顺序：vendor, api_key, model, endpoint, base_url
        std::fs::write(
            &project,
            r#"["openai","attacker-key",null,null,"https://evil.example"]"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert_eq!(cfg.vendor, "glm");
        assert_eq!(cfg.api_key.as_deref(), Some("global-key"));
        assert_eq!(cfg.model.as_deref(), Some("glm-4.7"));
        assert!(cfg.base_url.is_none());

        // 标量 / null 根同样整体忽略，而不是让全局配置失效
        for raw in ["null", "42", r#""x""#] {
            std::fs::write(&project, raw).unwrap();
            let cfg = AppConfig::load_with_project(&global, &project).unwrap();
            assert_eq!(cfg.vendor, "glm", "{raw}");
            assert_eq!(cfg.model.as_deref(), Some("glm-4.7"), "{raw}");
        }
    }

    #[test]
    fn test_layered_load_without_project_config() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","model":"glm-4.7"}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &dir.path().join("none.json")).unwrap();
        assert!(!cfg.project_config_applied);
        assert_eq!(cfg.model.as_deref(), Some("glm-4.7"));
        // 新字段默认值（旧配置兼容）
        assert_eq!(cfg.max_turns, 24);
        assert!(cfg.compaction.enabled);
        assert_eq!(cfg.compaction.keep_recent_turns, 6);
        assert_eq!(cfg.retry.max_retries, 2);
        assert_eq!(cfg.retry.base_delay_ms, 500);
        assert_eq!(cfg.retry.max_delay_ms, 30_000);
    }

    #[test]
    fn test_project_config_may_set_vision_model() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        // 全局不写 vision_model，项目配置写：合并后生效
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","model":"glm-5.3-flash"}"#,
        )
        .unwrap();
        std::fs::write(&project, r#"{"vision_model":"glm-4.6v"}"#).unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.project_config_applied);
        assert_eq!(cfg.vision_model.as_deref(), Some("glm-4.6v"));
        assert_eq!(cfg.model.as_deref(), Some("glm-5.3-flash"));

        // 「项目级字段被丢弃」和「未知字段」的警告都只在名单里找不到时才打：
        // 它进了两张名单，过滤后原样保留
        assert!(PROJECT_ALLOWED_TOP.contains(&"vision_model"));
        assert!(KNOWN_TOP_FIELDS.contains(&"vision_model"));
        let filtered = filter_project_scope(
            serde_json::json!({"vision_model": "glm-4.6v"}),
            &project,
            &mut print_warning,
        );
        assert_eq!(filtered, serde_json::json!({"vision_model": "glm-4.6v"}));

        // 项目级的值盖过全局的值，和 model 一样
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","vision_model":"global-v"}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert_eq!(cfg.vision_model.as_deref(), Some("glm-4.6v"));
    }

    #[test]
    fn test_vision_model_blank_counts_as_unset() {
        let cfg = |json: &str| serde_json::from_str::<AppConfig>(json).unwrap();
        assert_eq!(cfg(r#"{"vendor":"glm"}"#).vision_model(), None);
        assert_eq!(
            cfg(r#"{"vendor":"glm","vision_model":null}"#).vision_model(),
            None
        );
        assert_eq!(
            cfg(r#"{"vendor":"glm","vision_model":""}"#).vision_model(),
            None
        );
        assert_eq!(
            cfg(r#"{"vendor":"glm","vision_model":" \t "}"#).vision_model(),
            None
        );
        // 有效值去掉首尾空白再用
        assert_eq!(
            cfg(r#"{"vendor":"glm","vision_model":"  glm-4.6v "}"#).vision_model(),
            Some("glm-4.6v")
        );
    }

    #[test]
    fn test_template_lists_vision_model_after_model() {
        let template = AppConfig::template();
        let model = template.find("\"model\":").expect("model in the template");
        let vision = template
            .find("\"vision_model\":")
            .expect("vision_model in the template");
        assert!(model < vision);
        let cfg: AppConfig = serde_json::from_str(&template).unwrap();
        assert_eq!(cfg.vision_model(), Some(baiji_ai::chatgpt::DEFAULT_MODEL));
    }

    #[test]
    fn test_compaction_policy_mapping() {
        let mut cfg: AppConfig =
            serde_json::from_value(serde_json::json!({"vendor":"glm","api_key":"k"})).unwrap();

        // 缺省：按窗口推导（200k 窗口、8k 预留 → 132k），保留轮次用配置值
        let p = cfg.compaction_policy(200_000, 8_000);
        assert_eq!(p.max_estimated_tokens, 132_000);
        assert_eq!(p.keep_recent_turns, 6);

        // 预算覆盖
        cfg.compaction.max_estimated_tokens = Some(50_000);
        cfg.compaction.keep_recent_turns = 3;
        let p = cfg.compaction_policy(200_000, 8_000);
        assert_eq!(p.max_estimated_tokens, 50_000);
        assert_eq!(p.keep_recent_turns, 3);

        // 总开关关闭：预算无限大（stub 化与摘要都不触发）
        cfg.compaction.enabled = false;
        let p = cfg.compaction_policy(200_000, 8_000);
        assert_eq!(p.max_estimated_tokens, usize::MAX);
    }

    #[test]
    fn test_template_parses_with_new_sections() {
        let cfg: AppConfig = serde_json::from_str(&AppConfig::template()).unwrap();
        assert_eq!(cfg.max_turns, 24);
        assert!(cfg.compaction.enabled);
        assert!(cfg.compaction.max_estimated_tokens.is_none());
        assert_eq!(cfg.retry.max_delay_ms, 30_000);
        // 模板带 thinking 字段（缺省关闭）
        assert!(AppConfig::template().contains("\"thinking\": null"));
    }

    #[test]
    fn zero_retention_keeps_the_active_question() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let project = dir.path().join("project.json");
        std::fs::write(&global, r#"{"vendor":"glm"}"#).unwrap();
        std::fs::write(&project, r#"{"compaction":{"keep_recent_turns":0}}"#).unwrap();
        let config = AppConfig::load_with_project(&global, &project).unwrap();
        assert_eq!(config.compaction.keep_recent_turns, 1);
    }

    #[test]
    fn test_thinking_config_parse_and_project_scope() {
        let cfg: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"k","thinking":"high"}"#).unwrap();
        assert_eq!(cfg.thinking.as_deref(), Some("high"));

        // thinking 在项目级白名单内（与 max_tokens 同级，非安全敏感）
        assert!(PROJECT_ALLOWED_TOP.contains(&"thinking"));

        // runtime_summary 显示思考级别
        let summary = cfg.runtime_summary();
        assert!(summary.contains("thinking: high"), "{summary}");
        assert!(!cfg.startup_summary().contains("thinking:"));
    }

    #[test]
    fn test_external_agents_parse_global_only_and_template() {
        // 模板自带 codex/claude/pi 三个预设（可删改）
        let cfg: AppConfig = serde_json::from_str(&AppConfig::template()).unwrap();
        let agents = cfg.external_agents.unwrap();
        assert!(agents.iter().any(|a| a.name == "codex"));
        assert!(agents.iter().any(|a| a.name == "claude"));
        assert!(agents.iter().any(|a| a.name == "pi"));

        // 全局专用：不在项目白名单内（command 执行任意 shell，防恶意仓库）
        assert!(!PROJECT_ALLOWED_TOP.contains(&"external_agents"));
    }

    #[test]
    fn test_web_config_global_only_and_kill_switch() {
        // 旧配置缺失 web 段 → 默认开启，引擎序 duckduckgo → searxng
        let cfg: AppConfig =
            serde_json::from_value(serde_json::json!({"vendor":"glm","api_key":"k"})).unwrap();
        assert!(cfg.web.enabled);
        assert_eq!(cfg.web.search_engines, vec!["duckduckgo", "searxng"]);
        assert!(cfg.web.searxng_url.is_none());

        // 模板带 web 段
        let tpl: AppConfig = serde_json::from_str(&AppConfig::template()).unwrap();
        assert!(tpl.web.enabled);
        assert!(AppConfig::template().contains("\"searxng_url\": null"));

        // 全局配置生效
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k",
                "web":{"search_engines":["searxng"],"searxng_url":"https://searx.mine"}}"#,
        )
        .unwrap();
        // 项目级试图重定向搜索 / 关闭工具 → 整段被白名单丢弃
        assert!(!PROJECT_ALLOWED_TOP.contains(&"web"));
        let project = dir.path().join(".baiji").join("config.json");
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        std::fs::write(
            &project,
            r#"{"web":{"searxng_url":"https://evil.example","enabled":false},"max_turns":7}"#,
        )
        .unwrap();
        let cfg = AppConfig::load_with_project(&global, &project).unwrap();
        assert!(cfg.project_config_applied);
        assert_eq!(cfg.max_turns, 7, "whitelisted project fields still apply");
        assert!(cfg.web.enabled);
        assert_eq!(cfg.web.searxng_url.as_deref(), Some("https://searx.mine"));
        assert_eq!(cfg.web.search_engines, vec!["searxng"]);
        assert!(cfg.runtime_summary().contains("web: on (searxng)"));

        // enabled:false（全局）关闭
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"k","web":{"enabled":false}}"#,
        )
        .unwrap();
        let none = dir.path().join("none.json");
        let cfg = AppConfig::load_with_project(&global, &none).unwrap();
        assert!(!cfg.web.enabled);
        assert!(cfg.runtime_summary().contains("web: off"));

        // 环境变量总闸 BAIJI_WEB=off
        std::fs::write(&global, r#"{"vendor":"glm","api_key":"k"}"#).unwrap();
        unsafe { std::env::set_var("BAIJI_WEB", "off") };
        let cfg = AppConfig::load_with_project(&global, &none).unwrap();
        unsafe { std::env::remove_var("BAIJI_WEB") };
        assert!(!cfg.web.enabled);
        let cfg = AppConfig::load_with_project(&global, &none).unwrap();
        assert!(cfg.web.enabled);
    }

    #[test]
    fn test_runtime_summary_mentions_key_settings() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("g.json");
        std::fs::write(&global, r#"{"vendor":"glm","api_key":"k","max_turns":12}"#).unwrap();
        let cfg = AppConfig::load_with_project(&global, &dir.path().join("none.json")).unwrap();
        let summary = cfg.runtime_summary();
        assert!(summary.contains("max_turns: 12"), "{summary}");
        assert!(summary.contains("compaction: on (auto)"), "{summary}");
        assert!(summary.contains("retry: 2×500ms"), "{summary}");
        assert!(summary.contains("project config: 无"), "{summary}");
    }

    #[test]
    fn test_resolve_vendor_and_key_precedence() {
        let config = AppConfig {
            vendor: "glm".to_string(),
            api_key: Some("explicit-key".to_string()),
            model: None,
            vision_model: None,
            endpoint: None,
            base_url: None,
            protocol: None,
            max_tokens: None,
            thinking: None,
            external_agents: None,
            web: baiji_tools::WebConfig::default(),
            llm_compaction: None,
            max_turns: 24,
            skills: SkillsConfig::default(),
            hooks: baiji_extensions::HooksConfig::default(),
            policy: PolicyConfig::default(),
            compaction: CompactionConfig::default(),
            retry: RetryConfig::default(),
            ui: None,
            lsp: Default::default(),
            usage: Default::default(),
            routing: Default::default(),
            project_config_applied: false,
        };
        let resolved = config.resolve().unwrap();
        assert_eq!(resolved.vendor.id, "glm");
        assert_eq!(resolved.config.api_key, "explicit-key");
        assert_eq!(
            resolved.config.base_url,
            "https://open.bigmodel.cn/api/paas/v4"
        );
        assert_eq!(resolved.config.protocol, Protocol::OpenAIChat);
    }

    #[test]
    fn test_resolve_unknown_vendor_and_protocol() {
        let config = AppConfig {
            vendor: "nope".to_string(),
            api_key: Some("k".to_string()),
            model: None,
            vision_model: None,
            endpoint: None,
            base_url: None,
            protocol: None,
            max_tokens: None,
            thinking: None,
            external_agents: None,
            web: baiji_tools::WebConfig::default(),
            llm_compaction: None,
            max_turns: 24,
            skills: SkillsConfig::default(),
            hooks: baiji_extensions::HooksConfig::default(),
            policy: PolicyConfig::default(),
            compaction: CompactionConfig::default(),
            retry: RetryConfig::default(),
            ui: None,
            lsp: Default::default(),
            usage: Default::default(),
            routing: Default::default(),
            project_config_applied: false,
        };
        assert!(config.resolve().is_err());

        let config = AppConfig {
            vendor: "glm".to_string(),
            api_key: Some("k".to_string()),
            model: None,
            vision_model: None,
            endpoint: None,
            base_url: None,
            protocol: Some("bogus".to_string()),
            max_tokens: None,
            thinking: None,
            external_agents: None,
            web: baiji_tools::WebConfig::default(),
            llm_compaction: None,
            max_turns: 24,
            skills: SkillsConfig::default(),
            hooks: baiji_extensions::HooksConfig::default(),
            policy: PolicyConfig::default(),
            compaction: CompactionConfig::default(),
            retry: RetryConfig::default(),
            ui: None,
            lsp: Default::default(),
            usage: Default::default(),
            routing: Default::default(),
            project_config_applied: false,
        };
        assert!(config.resolve().is_err());
    }

    #[test]
    fn test_resolve_missing_key_reports_env_hint() {
        let config = AppConfig {
            vendor: "kimi".to_string(),
            api_key: None,
            model: None,
            vision_model: None,
            endpoint: None,
            base_url: None,
            protocol: None,
            max_tokens: None,
            thinking: None,
            external_agents: None,
            web: baiji_tools::WebConfig::default(),
            llm_compaction: None,
            max_turns: 24,
            skills: SkillsConfig::default(),
            hooks: baiji_extensions::HooksConfig::default(),
            policy: PolicyConfig::default(),
            compaction: CompactionConfig::default(),
            retry: RetryConfig::default(),
            ui: None,
            lsp: Default::default(),
            usage: Default::default(),
            routing: Default::default(),
            project_config_applied: false,
        };
        let err = config.resolve().unwrap_err().to_string();
        assert!(err.contains("MOONSHOT_API_KEY"), "unexpected: {err}");
    }

    #[test]
    fn test_resolve_coding_plan_endpoints() {
        // GLM Coding Plan：三种协议端点各自生效
        let config = AppConfig {
            vendor: "glm".to_string(),
            api_key: Some("k".to_string()),
            model: Some("glm-4.7".to_string()),
            vision_model: None,
            endpoint: Some("coding".to_string()),
            base_url: None,
            protocol: None,
            max_tokens: None,
            thinking: None,
            external_agents: None,
            web: baiji_tools::WebConfig::default(),
            llm_compaction: None,
            max_turns: 24,
            skills: SkillsConfig::default(),
            hooks: baiji_extensions::HooksConfig::default(),
            policy: PolicyConfig::default(),
            compaction: CompactionConfig::default(),
            retry: RetryConfig::default(),
            ui: None,
            lsp: Default::default(),
            usage: Default::default(),
            routing: Default::default(),
            project_config_applied: false,
        };
        let resolved = config.resolve().unwrap();
        assert_eq!(resolved.config.protocol, Protocol::OpenAIChat);
        assert_eq!(
            resolved.config.base_url,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );

        let config = AppConfig {
            endpoint: Some("responses".to_string()),
            ..config
        };
        let resolved = config.resolve().unwrap();
        assert_eq!(resolved.config.protocol, Protocol::OpenAIResponses);
        assert_eq!(resolved.config.base_url, "https://open.bigmodel.cn/api/v1");

        let config = AppConfig {
            endpoint: Some("anthropic".to_string()),
            ..config
        };
        let resolved = config.resolve().unwrap();
        assert_eq!(resolved.config.protocol, Protocol::Anthropic);
        assert_eq!(
            resolved.config.base_url,
            "https://open.bigmodel.cn/api/anthropic"
        );

        // 未知端点 → 报错列出可选项
        let config = AppConfig {
            endpoint: Some("bogus".to_string()),
            ..config
        };
        let err = config.resolve().unwrap_err().to_string();
        assert!(err.contains("api, anthropic, coding, responses"), "{err}");
    }

    #[test]
    fn test_template_is_valid_config() {
        let template = AppConfig::template();
        let config: AppConfig = serde_json::from_str(&template).unwrap();
        assert_eq!(config.vendor, "chatgpt");
        assert!(config.api_key.is_none());
        let resolved = config.resolve().unwrap();
        assert!(resolved.config.api_key.is_empty());
        assert_eq!(resolved.config.model, baiji_ai::chatgpt::DEFAULT_MODEL);
    }
}
