//! AgentRuntime — 流式工具调用循环（ReAct）
//!
//! ```text
//! run()
//!   ├─ 注入 steering 消息
//!   ├─ loop (≤ max_turns):
//!   │    ├─ ChatRequest(system + history + tools)
//!   │    ├─ chat_stream（瞬时错误自动重试）
//!   │    │    累积 TextDelta / ToolCallStart / ToolCallArguments
//!   │    ├─ 无工具调用 → 最终答案，结束
//!   │    └─ 有工具调用 → 逐个执行：
//!   │         hooks.on_tool_call（可 Deny）→ execute → hooks.on_tool_result
//!   │         每个工具后检查 steering（发现则跳过剩余工具）
//!   └─ 新增消息（assistant/tool/steering）回写 `messages`
//! ```

use crate::EventSink;
use crate::confirmation::ConfirmationGate;
use crate::event::AgentEvent;
use crate::hooks::HookRegistry;
use crate::queue::SteeringQueue;
use crate::runtime::helpers::{
    SpillFn, WorkingHistory, commit, elide_old_tool_results, steer_last_user, user_input_of,
};
use crate::tool::ToolRegistry;
use anyhow::Result;
use baiji_ai::{ChatRequest, Message, Provider, Role, StopReason};
use baiji_telemetry::{AttrValue, NoopTelemetry, Telemetry, TraceSpan, attrs};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

mod budget;
mod coding;
mod effort;
pub use coding::{CodingStats, EditFailures, EditIssue};
pub use effort::EffortUsage;
pub(crate) mod pool;
pub use budget::{TaskBudget, TaskLimits, TaskUsage};
mod executor;
mod helpers;
mod markup;
mod read_pages;
mod repair;
mod request_view;
mod scheduler;
mod streaming;
mod timing;
pub use timing::{ModelTiming, Phase as ModelPhase, Timeout as ModelTimeout};

/// 连续空响应最多重试次数（之后报错）
const MAX_EMPTY_RETRIES: u32 = 3;
/// 正文工具调用信封解析失败时最多提醒重发次数
const MAX_MARKUP_RETRIES: u32 = 2;
/// 最终回答触及 max_tokens 时最多自动续写次数（之后保留截断标记）
const MAX_CONTINUATIONS: u32 = 2;
const EMPTY_RESPONSE_NOTICE: &str = "[system notice] Your previous response was empty. Continue \
the task: call the next tool you need, or give your final answer now.";
const CONTINUE_NOTICE: &str = "[system notice] Your previous answer was cut off by the output \
token limit. Continue exactly where you left off — do not repeat anything already written.";

/// `run_loop` 的结束方式：决定 `run` 发哪一个结束事件
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopEnd {
    Completed,
    /// 用户取消，统一由 run 发出终结事件。
    Interrupted,
}

/// 保留面向用户的错误说明。遥测只记录稳定分类。
#[derive(Debug)]
pub enum RunError {
    TurnLimit(u32),
    TokenLimit(u64),
    RepeatedTools(u32),
    NoProgress(u32),
    NoBudget,
    EmptyResponse,
    Hook(anyhow::Error),
    InvalidStream(&'static str),
    ModelTimeout(ModelTimeout, ModelPhase),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TurnLimit(limit) => write!(f, "达到最大迭代次数 ({limit})"),
            Self::TokenLimit(limit) => write!(
                f,
                "Task token budget exhausted ({limit}). No further tools or requests will run."
            ),
            Self::RepeatedTools(n) => {
                write!(f, "Stopped after {n} identical tool batches and results.")
            }
            Self::NoProgress(n) => {
                write!(f, "Stopped after {n} consecutive steps without progress.")
            }
            Self::NoBudget => f.write_str("turn budget exhausted"),
            Self::EmptyResponse => f.write_str("LLM 返回了空响应"),
            Self::Hook(err) => std::fmt::Display::fmt(err, f),
            Self::ModelTimeout(kind, phase) => write!(
                f,
                "Model wait limit reached ({kind:?}, {phase:?}). Inspect saved progress before continuing."
            ),
            Self::InvalidStream(msg) => f.write_str(msg),
        }
    }
}
impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Hook(error) => error.source(),
            _ => None,
        }
    }
}

pub fn error_kind(error: &anyhow::Error) -> &'static str {
    match error.downcast_ref::<RunError>() {
        Some(RunError::TurnLimit(_) | RunError::NoBudget) => "turn_limit",
        Some(RunError::TokenLimit(_)) => "token_limit",
        Some(RunError::RepeatedTools(_)) => "repeated_tools",
        Some(RunError::NoProgress(_)) => "no_progress",
        Some(RunError::EmptyResponse) => "empty_response",
        Some(RunError::Hook(_)) => "hook",
        Some(RunError::ModelTimeout(..)) => "timeout",
        Some(RunError::InvalidStream(_)) => "protocol",
        None => baiji_ai::classify_error(error).kind.as_str(),
    }
}

/// A staged implementation validates both model requests and the resolved,
/// prepared changes. A callback is only issued for successful writes.
pub trait StagePolicy: Send + Sync {
    fn validate(&self, name: &str, args: &serde_json::Value) -> Result<(), crate::ToolOutput>;
    fn review(&self, change: &crate::PreparedFileChange) -> Result<(), crate::ToolOutput>;
    fn applied(&self, target: &std::path::Path, change: &crate::FileChange);
    /// Narrow the advertised schemas for this turn. Never replaces validation.
    fn guide_tools(&self, _tools: &mut Vec<baiji_ai::ToolDefinition>) {}
    /// Return a host checkpoint label for a finished intermediate stage only.
    /// The harness still decides whether another run is permitted.
    fn handoff(&self) -> Option<String> {
        None
    }
}

/// Per-run overrides. Extra user context only lives in the model's working copy.
#[derive(Clone, Copy, Default)]
pub struct RunOptions<'a> {
    pub turn_limit: Option<u32>,
    /// Structured drafting permits local inspection and changes to this file only.
    pub draft_file: Option<&'a std::path::Path>,
    pub stage: Option<&'a dyn StagePolicy>,
    pub input_context: &'a str,
    pub task: Option<&'a TaskBudget>,
    pub permissions: Option<&'a crate::permissions::TaskPermissions>,
}

#[derive(Clone, Copy)]
enum Constraint<'a> {
    Draft(&'a std::path::Path),
    Stage(&'a dyn StagePolicy),
    Json(&'a serde_json::Value, Option<&'a [u8]>),
    Mutant(&'a serde_json::Value, &'a [u8]),
}

/// 每次 run 独享的执行上下文；同一运行的多轮工具调用共享审批记录。
struct RunContext<'a> {
    task: Option<&'a TaskBudget>,
    constraint: Option<Constraint<'a>>,
    events: &'a dyn EventSink,
    cancel: &'a CancellationToken,
    steering: &'a SteeringQueue,
    confirmation: ConfirmationGate,
    max_turns: u32,
}

/// 可传给子运行时的执行配置，不包含会话、审批状态和工具注册表。
#[derive(Clone)]
pub(crate) struct ExecutionPolicy {
    usage: Option<Arc<dyn crate::usage::UsageSink>>,
    pub(crate) source: crate::usage::Source,
    parallel_limit: usize,
    compact_reads: bool,
    window_reads: bool,
    timeouts: timing::Limits,
    draft_thinking: Option<baiji_ai::ThinkingLevel>,
    adaptive_thinking: bool,
    max_retries: u32,
    retry_base_delay: Duration,
    retry_max_delay: Duration,
    spill: Option<SpillFn>,
}

impl Default for ExecutionPolicy {
    fn default() -> Self {
        Self {
            usage: None,
            source: Default::default(),
            parallel_limit: 8,
            compact_reads: true,
            window_reads: true,
            timeouts: Default::default(),
            draft_thinking: None,
            adaptive_thinking: false,
            max_retries: 2,
            retry_base_delay: Duration::from_millis(500),
            retry_max_delay: Duration::from_millis(30_000),
            spill: None,
        }
    }
}

/// Agent 运行时
pub struct AgentRuntime {
    /// 可热替换的 Provider（TUI 内切换厂商/端点时 swap）
    model: crate::ModelHandle,
    tools: ToolRegistry,
    hooks: HookRegistry,
    confirmation: ConfirmationGate,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    /// 最大 LLM 轮次
    max_turns: u32,
    pub(crate) policy: ExecutionPolicy,
    /// 运行中上下文预算（token；0 = 不限）。单个长轮次内超出时就地精简旧工具结果
    context_budget: std::sync::atomic::AtomicUsize,
    /// verbosity steer：向请求内最后一条 user 消息追加恒定"简洁作答"指令
    /// （请求级注入，不改会话历史；参考 lean-ctx，输出 token 实测可省约三分之一）
    verbosity_steer: bool,
    /// 思考级别（请求级推理强度；RwLock 支持运行中热切换，如 TUI 的 /thinking）。
    /// None = 不发送思考字段（协议默认行为）
    thinking: std::sync::RwLock<Option<baiji_ai::ThinkingLevel>>,
    /// 计划模式（只读规划态；AtomicBool 支持运行中热切换）。
    /// 开启后：发给模型的工具定义过滤为只读白名单，白名单外的调用直接拒绝
    plan_mode: std::sync::atomic::AtomicBool,
}

/// 计划模式（只读规划态）可用的工具白名单。
/// 探索类只读工具 + 状态外置工具（todo/memory 不进文件系统）+ 子代理
/// （其工具集本身已是只读子集）。白名单外的工具（write/edit/bash 及全部
/// MCP 工具）在计划模式下：定义不发给模型，模型经历史发起的调用直接拒绝。
pub const PLAN_MODE_ALLOWED_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "search",
    "imports",
    "expand",
    "task",
    "todo",
    "memory",
    "skill",
    "now",
    "webfetch",
    "websearch",
    "recall",
];

impl AgentRuntime {
    pub fn new(provider: Arc<dyn Provider>) -> Self {
        Self {
            model: crate::ModelHandle::new(provider),
            tools: ToolRegistry::new(),
            hooks: HookRegistry::new(),
            confirmation: ConfirmationGate::default(),
            telemetry: Arc::new(NoopTelemetry),
            max_turns: 24,
            policy: ExecutionPolicy::default(),
            context_budget: std::sync::atomic::AtomicUsize::new(0),
            verbosity_steer: false,
            thinking: std::sync::RwLock::new(None),
            plan_mode: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn with_usage_sink(mut self, sink: Arc<dyn crate::usage::UsageSink>) -> Self {
        self.policy.usage = Some(sink);
        self
    }
    pub fn usage_sink(&self) -> Option<&dyn crate::usage::UsageSink> {
        self.policy.usage.as_deref()
    }
    pub fn context_saved(&self, saved: usize) {
        if saved != 0
            && let Some(sink) = self.usage_sink()
        {
            crate::usage::report(
                sink,
                self.policy.source,
                self.provider().as_ref(),
                crate::usage::Sample::Context {
                    tokens_saved: saved as u64,
                },
            );
        }
    }

    pub fn with_tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_hooks(mut self, hooks: HookRegistry) -> Self {
        self.hooks = hooks;
        self
    }

    /// 设置 HITL 确认门控（命中的工具执行前需审批）
    pub fn permissions(&self) -> crate::permissions::Permissions {
        self.confirmation.permissions()
    }

    pub fn required_tools(&self) -> Vec<String> {
        self.confirmation.required_tools()
    }

    pub fn with_confirmation(mut self, confirmation: ConfirmationGate) -> Self {
        self.confirmation = confirmation;
        self
    }

    pub fn with_adaptive_thinking(mut self, enabled: bool) -> Self {
        self.policy.adaptive_thinking = enabled;
        self
    }

    /// Optional draft-only override. Do not mutate the interactive thinking setting.
    pub fn with_draft_thinking(mut self, level: Option<baiji_ai::ThinkingLevel>) -> Self {
        self.policy.draft_thinking = level;
        self
    }

    /// Independent per-attempt provider wait limits. Zero disables each one.
    pub fn with_model_timeouts(mut self, idle: Duration, response: Duration) -> Self {
        self.policy.timeouts = timing::Limits { idle, response };
        self
    }

    pub fn with_telemetry(mut self, telemetry: Arc<dyn Telemetry>) -> Self {
        self.telemetry = telemetry;
        self
    }

    /// 单次 LLM 响应的输出上限（对应配置 `max_tokens`）
    pub fn with_max_tokens(self, max_tokens: u32) -> Self {
        self.model.set_requested_tokens(max_tokens);
        self
    }

    /// Keep the original tool results in history, but avoid sending identical
    /// large reads twice in one active tool loop.
    pub fn with_read_deduplication(mut self, enabled: bool) -> Self {
        self.policy.compact_reads = enabled;
        self
    }

    /// Allow reversible, request-only reduction of older subscription lookups.
    pub fn with_subscription_read_window(mut self, enabled: bool) -> Self {
        self.policy.window_reads = enabled;
        self
    }

    /// 启用 verbosity steer（配置 `policy.verbosity_steer`）。
    /// 每轮请求向最后一条 user 消息追加恒定的简洁指令
    pub fn with_verbosity_steer(mut self, enabled: bool) -> Self {
        self.verbosity_steer = enabled;
        self
    }

    /// 设置思考级别（对应配置 `thinking`；None = 不启用）
    pub fn with_thinking(self, thinking: Option<baiji_ai::ThinkingLevel>) -> Self {
        *self.thinking.write().unwrap() = thinking;
        self
    }

    /// 以计划模式启动（headless `--plan`；运行中仍可用 set_plan_mode 切换）
    pub fn with_plan_mode(self, on: bool) -> Self {
        self.set_plan_mode(on);
        self
    }

    /// 热切换思考级别（TUI /thinking；下一次请求生效）
    pub fn set_thinking(&self, thinking: Option<baiji_ai::ThinkingLevel>) {
        *self.thinking.write().unwrap() = thinking;
    }

    /// 当前思考级别
    pub fn thinking(&self) -> Option<baiji_ai::ThinkingLevel> {
        *self.thinking.read().unwrap()
    }

    /// 热切换计划模式（TUI /plan；下一次请求与工具调用生效）
    pub fn set_plan_mode(&self, on: bool) {
        self.plan_mode
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// 是否处于计划模式（只读规划态）
    pub fn plan_mode(&self) -> bool {
        self.plan_mode.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 计划模式同时约束定义和执行。即使外部代理与未启用的只读工具同名也不能放行。
    fn tool_allowed(&self, name: &str) -> bool {
        !self.plan_mode()
            || (PLAN_MODE_ALLOWED_TOOLS.contains(&name)
                && self
                    .tools
                    .get(name)
                    .is_some_and(|tool| !tool.is_external_agent()))
    }

    fn draft_tool(&self, name: &str) -> bool {
        matches!(
            name,
            "read" | "search" | "grep" | "find" | "ls" | "imports" | "write" | "edit"
        ) && self.tools.get(name).is_some_and(|t| !t.is_external_agent())
    }

    fn stage_tool(&self, name: &str) -> bool {
        self.draft_tool(name)
            || (name == "todo" && self.tools.get(name).is_some_and(|t| !t.is_external_agent()))
            || (name == "task" && self.subagent_tool().is_some())
    }

    /// Estimate only schemas actually exposed by the current tool policy.
    pub fn tool_schema_tokens(&self) -> usize {
        Self::schema_tokens(&self.request_tool_definitions())
    }

    fn schema_tokens(definitions: &[baiji_ai::ToolDefinition]) -> usize {
        if definitions.is_empty() {
            return 0;
        }
        let json = serde_json::to_string(definitions).expect("serializable tool schemas");
        baiji_context::estimate_text_tokens(&json)
    }

    fn request_tool_definitions(&self) -> Vec<baiji_ai::ToolDefinition> {
        let concise =
            self.policy.compact_reads && self.provider().protocol() == baiji_ai::Protocol::ChatGPT;
        self.tools
            .tools()
            .iter()
            .filter(|tool| tool.available() && self.tool_allowed(tool.name()))
            .map(|tool| {
                if concise {
                    crate::tool::concise_definition(tool.as_ref())
                } else {
                    tool.definition()
                }
            })
            .collect()
    }

    /// 注入 spill 能力：运行中精简旧工具结果时原文可逆（ctx 句柄 + expand 取回）
    pub fn with_spill(mut self, spill: SpillFn) -> Self {
        self.policy.spill = Some(spill);
        self
    }

    /// 瞬时错误重试策略（配置 `retry` 段）：次数 + 指数退避基距 + 单次上限
    pub fn with_retry(mut self, max_retries: u32, base_delay_ms: u64, max_delay_ms: u64) -> Self {
        self.policy.max_retries = max_retries;
        self.policy.retry_base_delay = Duration::from_millis(base_delay_ms.max(1));
        self.policy.retry_max_delay = Duration::from_millis(max_delay_ms.max(1));
        self
    }

    /// 同一批次最多同时执行的工具数，1 表示只走串行路径。
    pub fn with_parallel_limit(mut self, limit: usize) -> Self {
        self.policy.parallel_limit = limit.max(1);
        self
    }

    pub fn with_limits(mut self, max_turns: u32, max_tokens: u32) -> Self {
        self.max_turns = max_turns;
        self.with_max_tokens(max_tokens)
    }

    /// 设置运行中的上下文预算（token）。可在热切换模型时调用。
    pub fn set_context_budget(&self, tokens: usize) {
        self.context_budget
            .store(tokens, std::sync::atomic::Ordering::Relaxed);
    }

    /// 当前运行中上下文预算（token；0 = 不限/未知，UI 不据此显示百分比）
    pub fn context_budget(&self) -> usize {
        self.context_budget
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn max_turns(&self) -> u32 {
        self.max_turns
    }

    pub fn max_tokens(&self) -> u32 {
        self.model.max_tokens()
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// 当前 Provider（克隆句柄）
    pub fn provider(&self) -> Arc<dyn Provider> {
        self.model.provider()
    }

    /// 热切换 Provider（下一次 LLM 调用生效）
    pub fn swap_provider(&self, provider: Arc<dyn Provider>) {
        let limits = baiji_ai::model_limits(provider.model(), None);
        self.model.replace(provider, None, limits);
    }

    pub fn model_handle(&self) -> crate::ModelHandle {
        self.model.clone()
    }

    pub fn set_model(
        &self,
        provider: Arc<dyn Provider>,
        config: baiji_ai::ProviderConfig,
        limits: baiji_ai::ModelLimits,
    ) {
        self.model.replace(provider, Some(config), limits);
    }

    /// 执行一次 Agent 运行。
    ///
    /// - `system_prompt`：系统提示（由 Harness 组装：基础 prompt + skills 等）
    /// - `messages`：持久化会话历史（不含 system；**已包含**本次 user 输入）。
    ///   运行中产生的新消息（steering/assistant/tool）会追加到该列表
    /// - 返回最终答案文本；用户取消时返回空串并发送 [`AgentEvent::Interrupted`]
    pub async fn run(
        &self,
        system_prompt: &str,
        messages: &mut Vec<Message>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
    ) -> Result<String> {
        self.run_with_turn_limit(system_prompt, messages, events, cancel, steering, None)
            .await
    }

    /// 本次接力的剩余轮次只影响这次运行，不改共享 Runtime 的原始上限。
    pub async fn run_with_turn_limit(
        &self,
        system_prompt: &str,
        messages: &mut Vec<Message>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
        turn_limit: Option<u32>,
    ) -> Result<String> {
        self.run_with_options(
            system_prompt,
            messages,
            events,
            cancel,
            steering,
            RunOptions {
                turn_limit,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn run_with_options(
        &self,
        system_prompt: &str,
        messages: &mut Vec<Message>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
        options: RunOptions<'_>,
    ) -> Result<String> {
        let turn_limit = options.turn_limit;
        let provider = self.provider();
        let run_span = TraceSpan::start(self.telemetry.as_ref(), "agent.run", || {
            attrs(&[
                ("model", AttrValue::from(provider.model())),
                ("protocol", provider.protocol().as_str().into()),
                (
                    "turn_limit",
                    u64::from(self.max_turns.min(turn_limit.unwrap_or(u32::MAX))).into(),
                ),
            ])
        });

        let mut final_answer = String::new();
        let run = RunContext {
            task: options.task,
            constraint: options
                .draft_file
                .map(Constraint::Draft)
                .or_else(|| options.stage.map(Constraint::Stage)),
            events,
            cancel,
            steering,
            confirmation: self.confirmation.for_task(options.permissions),
            max_turns: self.max_turns.min(turn_limit.unwrap_or(u32::MAX)),
        };
        // 所有正常返回路径都只在这里提交一次终结事件，包含生命周期钩子失败。
        let result = run_span
            .scope(async {
                let input = user_input_of(messages);
                self.hooks.run_start(&input).await.map_err(RunError::Hook)?;
                let outcome = {
                    let mut history = WorkingHistory::new(system_prompt, messages);
                    // Only mutate an existing user message in the working copy. Its original
                    // slot is never drained back into history, including on cancellation.
                    if !options.input_context.is_empty() {
                        let user = history
                            .convo
                            .last_mut()
                            .filter(|m| m.role == Role::User)
                            .ok_or_else(|| {
                                anyhow::anyhow!("missing user message for references")
                            })?;
                        user.content.push_str(options.input_context);
                    }
                    self.run_loop(&mut history.convo, &run, &mut final_answer, &input)
                        .await
                };
                let cleanup = self.hooks.run_end(&final_answer).await;
                // 保留执行错误，避免次生的收尾错误掩盖根因。
                let end = outcome?;
                cleanup.map_err(RunError::Hook)?;
                Ok::<_, anyhow::Error>(end)
            })
            .await;

        let terminal = match &result {
            Ok(end) => {
                run_span.finish(if matches!(end, LoopEnd::Interrupted) {
                    "cancelled"
                } else {
                    "completed"
                });
                match end {
                    LoopEnd::Completed => AgentEvent::RunCompleted {
                        answer: final_answer.clone(),
                    },
                    LoopEnd::Interrupted => AgentEvent::Interrupted,
                }
            }
            Err(error) => {
                run_span.fail(error_kind(error));
                let error = error.to_string();
                AgentEvent::RunFailed { error }
            }
        };
        events.emit(terminal).await;
        result.map(|_| final_answer)
    }

    async fn run_loop(
        &self,
        convo: &mut Vec<Message>,
        run: &RunContext<'_>,
        final_answer: &mut String,
        input: &str,
    ) -> Result<LoopEnd> {
        let mut effort = self
            .policy
            .adaptive_thinking
            .then(|| effort::Effort::from_input(input));
        let task = run.task;
        let (events, cancel, steering) = (run.events, run.cancel, run.steering);
        let mut turn: u32 = 0;
        let mut estimate = baiji_context::TokenEstimate::default();
        let request_start = convo.len();
        // 补救用的请求后缀（仅进入下一次请求副本，不进历史）：空响应/信封解析失败提醒、
        // 截断续写的"半截回答 + 继续"
        let mut request_suffix: Vec<Message> = Vec::new();
        let mut draft_advised = false;
        let mut empty_retries: u32 = 0;
        let mut markup_retries: u32 = 0;
        let mut continuations: u32 = 0;
        // 已截断的半截最终回答（续写完成后与后续内容拼成一条 assistant 消息）
        let mut partial_answer = String::new();

        loop {
            if cancel.is_cancelled() {
                self.commit_partial_answer(convo, events, &mut partial_answer)
                    .await;
                return Ok(LoopEnd::Interrupted);
            }

            turn += 1;
            if turn > run.max_turns {
                return Err(RunError::TurnLimit(run.max_turns).into());
            }

            // 注入 steering 消息（用户运行中的新指令）
            for msg in steering.drain() {
                if let Some(meter) = task {
                    meter.redirected();
                }
                if let Some(state) = &mut effort {
                    *state = effort::Effort::from_input(&msg);
                }
                info!("Steering message received ({} bytes)", msg.len());
                commit(convo, events, Message::user(msg)).await;
            }

            self.hooks.turn_start(turn).await.map_err(RunError::Hook)?;
            events.emit(AgentEvent::TurnStarted { turn }).await;
            let turn_span = TraceSpan::start(self.telemetry.as_ref(), "agent.turn", || {
                attrs(&[("turn", AttrValue::Uint(turn as u64))])
            });

            // LLM 流式调用（带重试）。verbosity steer 只注入请求副本，
            // 会话历史（convo / messages）不受影响，也不会被持久化
            // 轮次预算告急提醒（同样仅请求副本）：倒计时 2 轮起提示收尾，
            // 最后一轮强制"只作答不再调工具"——避免跑满预算直接报
            // "达到最大迭代次数"而拿不到任何结果（子代理尤其常见）
            let remaining = run.max_turns.saturating_sub(turn);
            if remaining == 1 {
                request_suffix.push(Message::user(
                    "[system notice] You have ONE turn left after this one before the hard turn \
                     limit. Wrap up now: finish the current step only, then prepare your final \
                     answer.",
                ));
            } else if remaining == 0 {
                request_suffix.push(Message::user(
                    "[system notice] FINAL TURN — the turn limit is reached. Do NOT call any \
                     tools. Give your final answer NOW based on what you have gathered.",
                ));
            }
            let suffix = std::mem::take(&mut request_suffix);
            let mut tools = self.request_tool_definitions();
            if let Some(Constraint::Draft(path)) = run.constraint {
                tools.retain(|tool| self.draft_tool(&tool.name));
                // Advertise only the exact relative filename. Final authorization
                // still validates both the post-hook arguments and prepared target.
                if let Some(file) = path.file_name().and_then(|s| s.to_str()) {
                    let target = format!(".baiji/specs/{file}");
                    for tool in &mut tools {
                        if matches!(tool.name.as_str(), "write" | "edit")
                            && let Some(schema) = tool.parameters.pointer_mut("/properties/path")
                            && schema.is_object()
                        {
                            schema["enum"] = serde_json::json!([target]);
                        }
                    }
                }
            } else if let Some(Constraint::Stage(stage)) = run.constraint {
                tools.retain(|tool| self.stage_tool(&tool.name));
                stage.guide_tools(&mut tools);
            }
            let mut view =
                request_view::RequestView::inspect(convo, request_start, self.policy.compact_reads);
            let subscription = self.provider().protocol() == baiji_ai::Protocol::ChatGPT;
            if subscription
                && self.policy.compact_reads
                && self.policy.window_reads
                && let Some(spill) = &self.policy.spill
                && tools.iter().any(|t| t.name == "expand")
                && self
                    .tools
                    .get("expand")
                    .is_some_and(|tool| !tool.is_external_agent())
            {
                view.window_reads(convo, spill);
            }
            if convo.len() > request_start && task.is_some_and(TaskBudget::repeat_warning) {
                view.warn_repeated_reads(convo);
            }
            let input = if task.is_some() || self.usage_sink().is_some() {
                view.estimate(estimate.extend(convo))
                    .saturating_add(baiji_context::estimate_tokens(&suffix))
            } else {
                0
            };
            let max_tokens = match task {
                Some(meter) => meter.begin(input, self.max_tokens())?,
                None => self.max_tokens(),
            };
            let pool = task.and_then(|m| m.pool.as_ref());
            let schema_tokens = pool.map_or(0, |_| Self::schema_tokens(&tools));
            let reservation = if let Some(pool) = pool {
                Some(
                    pool.reserve(
                        input.saturating_add(schema_tokens) as u64,
                        max_tokens.max(1),
                    )
                    .await?,
                )
            } else {
                None
            };
            let max_tokens = reservation.as_ref().map_or(max_tokens, |r| r.output);
            if view.saved > 0 {
                self.context_saved(view.saved);
                if let Some(meter) = task {
                    meter.saved_reads(view.saved);
                }
            }
            let draft = matches!(run.constraint, Some(Constraint::Draft(_)));
            let staged = matches!(run.constraint, Some(Constraint::Stage(_)));
            let choice = match (
                draft,
                self.policy.draft_thinking,
                effort.as_ref(),
                self.thinking(),
            ) {
                (true, Some(level), _, _) => Some((level, "draft_override")),
                (_, _, Some(state), Some(cap)) => Some(state.select(cap, staged, draft)),
                (_, _, _, fixed) => fixed.map(|level| (level, "fixed")),
            };
            if let (Some(task), Some((level, reason))) = (task, choice) {
                task.record_effort(level, reason);
            }
            let thinking = choice.map(|(level, _)| level);
            // 按实际请求次数才构造消息副本。重试复用同一轮的后缀和参数。
            let request = || {
                let mut messages = view.project(convo, suffix.len());
                if self.verbosity_steer {
                    steer_last_user(&mut messages);
                }
                messages.extend_from_slice(&suffix);
                ChatRequest::new(messages)
                    .with_tools(tools.clone())
                    .with_max_tokens(max_tokens)
                    .with_thinking(thinking)
            };
            let mut response = match turn_span
                .scope(self.stream_with_retry(request, &partial_answer, run))
                .await
            {
                Ok(Some(response)) => response,
                Ok(None) => {
                    // 用户取消
                    self.commit_partial_answer(convo, events, &mut partial_answer)
                        .await;
                    turn_span.finish("cancelled");
                    return Ok(LoopEnd::Interrupted);
                }
                Err(e) => {
                    self.commit_partial_answer(convo, events, &mut partial_answer)
                        .await;
                    turn_span.fail(error_kind(&e));
                    return Err(e);
                }
            };
            if task.is_some() || self.usage_sink().is_some() {
                let usage = TaskUsage::completion(
                    response.usage,
                    input,
                    &response.content,
                    response.tool_calls.as_deref(),
                    response.reasoning.as_deref().unwrap_or_default(),
                );
                if let Some(sink) = self.usage_sink() {
                    crate::usage::report(
                        sink,
                        self.policy.source,
                        self.provider().as_ref(),
                        crate::usage::Sample::Completion(usage),
                    );
                }
                if let Some(meter) = task {
                    meter.add(usage)?;
                }
                if let Some(hold) = reservation {
                    let schema = if usage.estimated {
                        schema_tokens as u64
                    } else {
                        0
                    };
                    hold.settle(usage.tokens.saturating_add(schema))?;
                }
            }
            // 还有轮次可用于补救（最后一轮不再重试/续写，直接收尾）
            let can_retry = turn < run.max_turns;

            // 正文泄漏的工具调用信封（DSML invoke/parameter、to=functions.X {json}）：
            // 只在没有结构化调用时扫描，且只认已注册工具
            // Subscription answers are explicit data. Only the validated calls
            // array can authorize a proposal, even if an answer quotes markup.
            if !subscription
                && self.provider().serving_model().0 != "chatgpt"
                && response.tool_calls.as_ref().is_none_or(|c| c.is_empty())
            {
                match repair::recover_text_tool_calls(&response.content, &self.tools) {
                    repair::TextToolRecovery::Recovered { calls, sanitized } => {
                        warn!(
                            "recovered {} tool call(s) written as text markup: {}",
                            calls.len(),
                            calls
                                .iter()
                                .map(|c| c.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                        // 已流出的正文含信封原文：让 UI 清掉流式缓冲，换成去掉信封后的正文
                        streaming::reset_stream(events, &partial_answer).await;
                        if !sanitized.trim().is_empty() {
                            events
                                .emit(AgentEvent::TextDelta {
                                    text: sanitized.clone(),
                                })
                                .await;
                        }
                        response.content = sanitized;
                        response.tool_calls = Some(calls);
                    }
                    repair::TextToolRecovery::Unparseable(reason)
                        if can_retry && markup_retries < MAX_MARKUP_RETRIES =>
                    {
                        markup_retries += 1;
                        warn!(
                            "unparseable tool-call markup in text ({reason}); asking to re-issue"
                        );
                        streaming::reset_stream(events, &partial_answer).await;
                        request_suffix = vec![
                            Message::assistant(response.content.clone()),
                            Message::user(markup::unparsed_markup_notice(&reason)),
                        ];
                        events.emit(AgentEvent::TurnFinished { turn }).await;
                        turn_span.finish("markup_retry");
                        continue;
                    }
                    _ => {}
                }
            }

            debug!(
                "LLM response: {} chars, {} tool_calls",
                response.content.len(),
                response.tool_calls.as_ref().map(|t| t.len()).unwrap_or(0)
            );

            match response.tool_calls {
                Some(tool_calls) if !tool_calls.is_empty() => {
                    // Text envelopes are recovered after accounting for usage.
                    if let Some(meter) = task {
                        meter.check_tools_allowed()?;
                    }
                    let batch_start = std::time::Instant::now();
                    let tool_results = turn_span
                        .scope(self.schedule_tools(
                            &tool_calls,
                            &response.invalid_args,
                            response.stop.as_ref(),
                            run,
                        ))
                        .await;
                    if let Some(task) = task {
                        task.update_timing(|t| {
                            t.tool_batches_ms = t
                                .tool_batches_ms
                                .saturating_add(batch_start.elapsed().as_millis() as u64)
                        });
                    }
                    turn_span.set_attribute("tool_calls", (tool_results.len() as u64).into());
                    turn_span.set_attribute(
                        "tool_errors",
                        (tool_results
                            .iter()
                            .filter(|r| r.status.is_some_and(|s| s.is_error()))
                            .count() as u64)
                            .into(),
                    );
                    turn_span.set_attribute(
                        "tool_denials",
                        (tool_results
                            .iter()
                            .filter(|r| r.status.is_some_and(|s| s.is_denied()))
                            .count() as u64)
                            .into(),
                    );

                    if let Some(state) = &mut effort {
                        state.observe(&tool_calls, &tool_results);
                    }
                    let final_write = matches!(run.constraint, Some(Constraint::Draft(_)))
                        && tool_calls.last().is_some_and(|c| c.name == "write");
                    let clean_batch = tool_results
                        .iter()
                        .all(|r| r.status == Some(crate::ToolStatus::Success));
                    let guard = task
                        .map(|meter| meter.tools(&tool_calls, &tool_results))
                        .transpose();
                    empty_retries = 0;
                    commit(
                        convo,
                        events,
                        Message {
                            role: Role::Assistant,
                            content: std::mem::take(&mut partial_answer) + &response.content,
                            tool_calls: Some(tool_calls),
                            tool_results: None,
                            // 思考模型要求在工具循环内回传（由各 provider 决定如何带上）
                            reasoning: response.reasoning,
                            images: Vec::new(),
                        },
                    )
                    .await;
                    commit(
                        convo,
                        events,
                        Message {
                            role: Role::Tool,
                            content: String::new(),
                            tool_calls: None,
                            tool_results: Some(tool_results),
                            reasoning: None,
                            images: Vec::new(),
                        },
                    )
                    .await;

                    // All tool IDs and their results have been checkpointed. Avoid asking
                    // the model to advance under a now-closed file scope.
                    let handoff = if clean_batch
                        && guard.is_ok()
                        && !cancel.is_cancelled()
                        && steering.is_empty()
                    {
                        match run.constraint {
                            Some(Constraint::Stage(stage)) => stage.handoff(),
                            Some(Constraint::Draft(path)) if final_write => {
                                match events.draft_checkpoint(path) {
                                    Some(Ok(label)) => Some(label),
                                    Some(Err(hint)) if !draft_advised && remaining > 1 => {
                                        draft_advised = true;
                                        request_suffix.push(Message::user(format!("[Draft review] {hint} Fix only the draft. Approval is still required.")));
                                        None
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(label) = handoff
                        && !cancel.is_cancelled()
                        && steering.is_empty()
                    {
                        *final_answer = label.clone();
                        events
                            .emit(AgentEvent::TextDelta {
                                text: label.clone(),
                            })
                            .await;
                        commit(convo, events, Message::assistant(label)).await;
                        events.emit(AgentEvent::TurnFinished { turn }).await;
                        turn_span.finish(if final_write {
                            "draft_handoff"
                        } else {
                            "stage_handoff"
                        });
                        return Ok(LoopEnd::Completed);
                    }

                    // 单个长轮次内上下文逼近窗口：就地精简旧的工具结果。
                    // （轮次之间的压缩由 Harness 负责，但它只在 run 开始前执行）
                    let budget = self
                        .context_budget
                        .load(std::sync::atomic::Ordering::Relaxed);
                    if budget > 0 {
                        // usage 覆盖至 assistant 调用为止，本轮刚产生的工具结果必须另计。
                        let prefix = estimate.extend(&convo[..convo.len() - 1]);
                        let before = estimate.extend(convo);
                        // A subscription replays the projected history. Counting
                        // already omitted results again would trigger emergency
                        // elision of unrelated evidence far below the ceiling.
                        // The actual provider count remains a lower bound.
                        let projected = if subscription {
                            view.estimate(prefix)
                        } else {
                            prefix
                        };
                        let reported = response
                            .usage
                            .map(|u| {
                                (u.input_tokens as usize).saturating_add(u.output_tokens as usize)
                            })
                            .unwrap_or_default();
                        let observed = projected
                            .max(reported)
                            .saturating_add(before.saturating_sub(prefix));
                        if observed > budget {
                            let freed = elide_old_tool_results(convo, self.policy.spill.as_ref());
                            if freed > 0 {
                                estimate.reset();
                                if self.usage_sink().is_some() {
                                    self.context_saved(
                                        before.saturating_sub(estimate.extend(convo)),
                                    );
                                }
                                warn!(
                                    "context ~{observed} tokens over budget {budget}: elided {freed} bytes of old tool results"
                                );
                            }
                        }
                    }

                    events.emit(AgentEvent::TurnFinished { turn }).await;
                    turn_span.finish(if cancel.is_cancelled() {
                        "cancelled"
                    } else {
                        "tools"
                    });
                    if !cancel.is_cancelled() && steering.is_empty() {
                        guard?;
                    }
                    // 继续下一轮（新一轮开头注入 steering）
                }
                _ => {
                    // 无工具调用 — 最终答案
                    if response.content.trim().is_empty() {
                        // 空响应（多见于工具结果之后、或只有 reasoning）：提醒后重试，
                        // 而不是让整个 run 失败
                        if can_retry && empty_retries < MAX_EMPTY_RETRIES {
                            empty_retries += 1;
                            warn!("empty LLM response (retry {empty_retries}/{MAX_EMPTY_RETRIES})");
                            if !response.content.is_empty() || response.reasoning.is_some() {
                                streaming::reset_stream(events, &partial_answer).await;
                            }
                            request_suffix = if partial_answer.is_empty() {
                                vec![Message::user(EMPTY_RESPONSE_NOTICE)]
                            } else {
                                vec![
                                    Message::assistant(partial_answer.clone()),
                                    Message::user(CONTINUE_NOTICE),
                                ]
                            };
                            events.emit(AgentEvent::TurnFinished { turn }).await;
                            turn_span.finish("empty_retry");
                            continue;
                        }
                        self.commit_partial_answer(convo, events, &mut partial_answer)
                            .await;
                        turn_span.fail("empty_response");
                        return Err(RunError::EmptyResponse.into());
                    }
                    empty_retries = 0;
                    let truncated = response.stop == Some(StopReason::MaxTokens);
                    // 截断的最终回答：自动续写（半截回答 + 继续提示只进请求副本），
                    // 续写内容与半截拼成一条 assistant 消息
                    if truncated && can_retry && continuations < MAX_CONTINUATIONS {
                        continuations += 1;
                        partial_answer.push_str(&response.content);
                        warn!(
                            "final answer truncated at max_tokens={}; auto-continuing ({continuations}/{MAX_CONTINUATIONS})",
                            self.max_tokens()
                        );
                        request_suffix = vec![
                            Message::assistant(partial_answer.clone()),
                            Message::user(CONTINUE_NOTICE),
                        ];
                        events.emit(AgentEvent::TurnFinished { turn }).await;
                        turn_span.finish("continuation");
                        continue;
                    }
                    let mut answer = std::mem::take(&mut partial_answer) + &response.content;
                    if truncated {
                        warn!("final answer truncated at max_tokens={}", self.max_tokens());
                        // 标记进入答案与历史：用户看到截断提示，
                        // 模型下一轮也能看到并从中断处续写
                        let marker = self.truncation_marker();
                        answer.push_str(&marker);
                        events.emit(AgentEvent::TextDelta { text: marker }).await;
                    }
                    *final_answer = answer.clone();
                    commit(convo, events, Message::assistant(answer)).await;
                    events.emit(AgentEvent::TurnFinished { turn }).await;
                    turn_span.finish("completed");
                    // 最终回答期间到达的 steering 留在队列里：由调用方（TUI）以新 run
                    // 提交——新 run 有完整轮次预算，答案也不会与下一段输出粘连
                    break;
                }
            }
        }

        Ok(LoopEnd::Completed)
    }

    fn truncation_marker(&self) -> String {
        format!(
            "\n\n[答案因 max_tokens={} 被截断 — 可发送\u{201c}继续\u{201d}获取剩余部分]",
            self.max_tokens()
        )
    }

    /// 截断续写途中被取消/出错：已流给用户的半截回答带截断标记落入历史，不丢
    async fn commit_partial_answer(
        &self,
        convo: &mut Vec<Message>,
        events: &dyn EventSink,
        partial_answer: &mut String,
    ) {
        if partial_answer.is_empty() {
            return;
        }
        let mut answer = std::mem::take(partial_answer);
        answer.push_str(&self.truncation_marker());
        commit(convo, events, Message::assistant(answer)).await;
    }
}

#[cfg(test)]
mod tests;
