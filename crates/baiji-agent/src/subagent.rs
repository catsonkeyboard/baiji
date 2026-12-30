//! 子代理 task 工具（T8）——探索型子任务的上下文隔离 + 可定义角色
//!
//! 子任务（"找出所有调用点并总结"）的中间输出会污染主上下文；
//! `task` 工具 spawn 一个嵌套 [`AgentRuntime`]（独立对话、独立轮次预算、
//! 默认只读工具集）执行任务，给父级回传最终答案。
//! 对主上下文的保护与 P3 的可逆 stub 是同一哲学的放大。
//!
//! - 可定义角色（agent 文件）：`~/.baiji/agents/*.md`（用户级）+
//!   `./.baiji/agents/*.md`（项目级，同名覆盖）。frontmatter 声明
//!   name/description/tools/model/thinking/max_turns，正文即子代理系统提示。
//!   调用方在 task 的 `agent` 参数里按名分发（[`AgentRole`] / [`SubagentRegistry`]）
//! - 并行编排：`task` 声明 [`AgentTool::parallel`]——一轮里的多个 task 调用
//!   由父 runtime 限流并发执行，结果按原顺序配对回传
//! - 递归深度上限 1：子工具集构造时剔除 `task` 自身
//! - 取消传播：父 runtime 在 `select!` 中 await 工具 future，Esc 取消时
//!   future 被 drop，子代理的内部流随之中止（无额外机制）
//! - 子代理失败（超轮次/LLM 错误）以 `is_error` 工具结果返回，不炸父 run
//! - 子代理事件由独立的会话面板消费，不向父流转发。Provider 按
//!   角色构建后缓存，父级热切换时替换整份模型快照。

mod review;
pub mod runs;
use crate::AgentRuntime;
use crate::queue::SteeringQueue;
use crate::tool::{AgentTool, ToolOutput, ToolRegistry};
use baiji_ai::{Message, Provider, ThinkingLevel};
use runs::{Runs, Ticket};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use tokio_util::sync::CancellationToken;

/// 子代理默认可用的工具（只读集；写入类工具由装配方显式追加）
pub const SUBAGENT_ALLOWED_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "search",
    "imports",
    "expand",
    "webfetch",
    "websearch",
    "recall",
];

/// 子代理系统提示
const SUB_SYSTEM_PROMPT: &str = "\
You are a focused subagent executing a single research task inside a parent agent's session. \
Complete the task with the tools available, then return a concise, self-contained result — \
the parent ONLY sees your final answer. \
Locate with search/grep first, read only the ranges you need, and cite file:line in the result.";

/// 子代理单次运行的轮次上限（防失控；父级/角色可在构造时覆盖）。
/// 研究型任务常需 10+ 次检索——12 轮太紧（跑满即失败），20 + 运行时的
/// 倒计时收尾提醒让子代理几乎总能带回结果
const DEFAULT_MAX_TURNS: u32 = 20;
/// 回传答案的字符上限——超长说明任务应拆小，截断并提示
const MAX_ANSWER_CHARS: usize = 16 * 1024;

// ===== 可定义角色（agent 文件）=====

/// 一个可定义子代理角色（`agents/<name>.md`：frontmatter + 系统提示正文）
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRole {
    pub name: String,
    pub description: String,
    /// frontmatter 之后的正文 = 子代理系统提示（空 = 沿用默认子代理提示）
    pub system_prompt: String,
    /// 工具子集（角色限定；None = 全部只读工具）
    pub tools: Option<Vec<String>>,
    /// 指定模型（构建独立 provider；None = 继承父级）
    pub model: Option<String>,
    /// 思考级别（None = 不启用）
    pub thinking: Option<ThinkingLevel>,
    /// 轮次上限（None = 工具默认）
    pub max_turns: Option<u32>,
}

/// 从多个角色目录加载（后者覆盖同名前者；同目录内同名文件后读覆盖——
/// 目录序由装配方保证确定性）。`*.md` 之外的文件忽略，解析失败跳过
pub fn load_agent_roles(dirs: &[PathBuf]) -> Vec<AgentRole> {
    let mut roles: Vec<AgentRole> = Vec::new();
    for dir in dirs {
        if dir.is_symlink() || dir.parent().is_some_and(|parent| parent.is_symlink()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "md"))
            .collect();
        files.sort(); // 目录内确定性
        for file in files {
            if !file
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&file) else {
                continue;
            };
            let fallback_name = file
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if let Some(role) = parse_agent_role(&content, &fallback_name) {
                if let Some(existing) = roles.iter_mut().find(|r| r.name == role.name) {
                    *existing = role;
                } else {
                    roles.push(role);
                }
            }
        }
    }
    roles.sort_by(|a, b| a.name.cmp(&b.name));
    roles
}

/// 解析单个 agent 文件：`---` frontmatter（name/description/tools/model/
/// thinking/max_turns）+ 正文系统提示。name 缺省取文件名；frontmatter 缺失
/// 或 name 解析为空 → None（跳过该文件）
pub fn parse_agent_role(content: &str, fallback_name: &str) -> Option<AgentRole> {
    let (frontmatter, body) = split_frontmatter(content);
    let mut name = None;
    let mut description = String::new();
    let mut tools = None;
    let mut model = None;
    let mut thinking = None;
    let mut max_turns = None;
    if let Some(fm) = &frontmatter {
        for line in fm.lines() {
            if let Some(v) = parse_field(line, "name") {
                name = Some(v);
            } else if let Some(v) = parse_field(line, "description") {
                description = v;
            } else if let Some(v) = parse_field(line, "model") {
                model = Some(v);
            } else if let Some(v) = parse_field(line, "thinking") {
                thinking = ThinkingLevel::parse(&v);
            } else if let Some(v) = parse_field(line, "max_turns") {
                max_turns = v.parse::<u32>().ok();
            } else if let Some(v) = parse_field(line, "tools") {
                // `[a, b]` 或逗号分隔
                let list = v
                    .trim()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                // An explicit [] grants no tools. Omission inherits the read-only set.
                tools = Some(list);
            }
        }
    }
    let name = match name {
        // parse_field 过滤空值：能到这里的都是非空显式名
        Some(n) => n,
        None if !fallback_name.is_empty() => fallback_name.to_string(),
        None => return None,
    };
    if name.len() > 128
        || name.chars().any(char::is_control)
        || description.chars().any(char::is_control)
        || model.as_ref().is_some_and(|m| {
            m.len() > 256 || m.chars().any(|c| c.is_control() || c.is_whitespace())
        })
    {
        return None;
    }
    Some(AgentRole {
        name,
        description,
        system_prompt: body.trim().to_string(),
        tools,
        model,
        thinking,
        max_turns,
    })
}

/// 分离 `---` 包裹的 frontmatter 与正文
fn split_frontmatter(content: &str) -> (Option<String>, String) {
    let trimmed = content.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---")
        && let Some(end) = rest.find("\n---")
    {
        let frontmatter = rest[..end].trim().to_string();
        let body = rest[end + 4..]
            .trim_start_matches('-')
            .trim_start()
            .to_string();
        return (Some(frontmatter), body);
    }
    (None, content.to_string())
}

/// `key: value` 行解析（引号去除；空值返回 None）
fn parse_field(line: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    line.trim()
        .strip_prefix(&prefix)
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|v| !v.is_empty())
}

/// 角色注册表：`SubagentTool`（分发）与 harness（系统提示段）共享同一 Arc；
/// RwLock 支持 TUI `/subagents r` 运行中热重载
pub struct SubagentRegistry {
    dirs: Vec<PathBuf>,
    roles: std::sync::RwLock<Vec<AgentRole>>,
}

impl SubagentRegistry {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            roles: std::sync::RwLock::new(Vec::new()),
        }
    }

    /// 从目录（重新）加载，返回角色数
    pub fn load(&self) -> usize {
        let roles = load_agent_roles(&self.dirs);
        let count = roles.len();
        *self.roles.write().unwrap() = roles;
        count
    }

    /// 当前角色快照
    pub fn roles(&self) -> Vec<AgentRole> {
        self.roles.read().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.roles.read().unwrap().len()
    }

    /// 按名查找
    pub fn find(&self, name: &str) -> Option<AgentRole> {
        self.roles
            .read()
            .unwrap()
            .iter()
            .find(|r| r.name == name)
            .cloned()
    }

    /// 角色目录（管理界面展示）
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }
}

/// `task` 工具：独立上下文跑子任务，回传最终答案。
/// 指定 `agent` 参数时按 [`AgentRole`] 分发（专属系统提示/工具集/模型/预算）
pub struct SubagentTool {
    runs: Runs,
    model: crate::ModelHandle,
    policy: crate::runtime::ExecutionPolicy,
    telemetry: Arc<dyn baiji_telemetry::Telemetry>,
    tools: Vec<Arc<dyn AgentTool>>,
    max_turns: u32,
    registry: Option<Arc<SubagentRegistry>>,
    slots: Arc<tokio::sync::Semaphore>,
}

impl SubagentTool {
    pub fn new(provider: Arc<dyn Provider>, tools: Vec<Arc<dyn AgentTool>>) -> Self {
        Self::from_model(crate::ModelHandle::new(provider), tools)
    }

    /// 保留独立对话、角色提示、工具子集和轮次预算。网络重试、并发上限和可逆精简与父级一致。
    pub fn from_runtime(parent: &AgentRuntime, tools: Vec<Arc<dyn AgentTool>>) -> Self {
        Self {
            policy: parent.policy.clone(),
            telemetry: parent.telemetry.clone(),
            ..Self::from_model(parent.model_handle(), tools)
        }
    }

    pub fn from_model(model: crate::ModelHandle, tools: Vec<Arc<dyn AgentTool>>) -> Self {
        Self {
            model,
            runs: Runs::default(),
            policy: Default::default(),
            telemetry: Arc::new(baiji_telemetry::NoopTelemetry),
            // 递归防护：深度上限 1——子工具集里绝不含 task 自身
            tools: tools
                .into_iter()
                .filter(|t| t.name() != Self::name_static())
                .collect(),
            max_turns: DEFAULT_MAX_TURNS,
            registry: None,
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }

    /// 在同一应用服务的多个父会话间共享子代理配额。
    pub fn with_slots(mut self, slots: Arc<tokio::sync::Semaphore>) -> Self {
        self.slots = slots;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    /// 启用可定义角色（`agent` 参数分发）
    pub fn with_roles(mut self, registry: Arc<SubagentRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// 提供构建角色专属 provider 的原料（角色 `model` 字段生效的前提）
    pub fn with_provider_config(mut self, config: baiji_ai::ProviderConfig) -> Self {
        // 保持独立构造的兼容接口，避免通过 builder 修改共享的主模型。
        let provider = self.model.provider();
        let limits = baiji_ai::model_limits(provider.model(), None);
        self.model = crate::ModelHandle::new(provider.clone());
        self.model.replace(provider, Some(config), limits);
        self
    }

    pub fn with_shared_token_limit(self, cap: u64) -> Self {
        self.runs.configure_pool(cap);
        self
    }

    pub fn runs(&self) -> &Runs {
        &self.runs
    }
    pub fn registry(&self) -> Option<&SubagentRegistry> {
        self.registry.as_deref()
    }
    pub(crate) fn retry(&self, id: u64) -> Option<(Ticket, serde_json::Value)> {
        self.runs.retry(id, |name| self.registry()?.find(name))
    }

    fn name_static() -> &'static str {
        "task"
    }

    /// 子代理实际可用的工具名（测试/诊断用）
    pub fn sub_tool_names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }
}

#[async_trait::async_trait]
impl AgentTool for SubagentTool {
    fn name(&self) -> &str {
        Self::name_static()
    }

    fn concise_description(&self) -> Option<&str> {
        Some(
            "Read-only subagent, final summary only. Give a self-contained prompt. Optional named role overrides tools. Batch independent investigations with relative focus paths, reconcile overlaps. Use the same review_id on independent checks of one claim for verdicts and evidence.",
        )
    }

    fn description(&self) -> &str {
        "Run a subagent with its OWN context on a research subtask (e.g. 'find all callers \
         of X and summarize'). The subagent has read-only tools, its own turn budget, and \
         returns only its final answer — intermediate output never enters this conversation. \
         Pass 'agent' to dispatch a named role from the 'Subagents' system-prompt section \
         (its own prompt/tools/model). Issue MULTIPLE task calls in one turn to run \
         subagents in parallel. Use for broad exploration; do direct reads/greps for \
         simple lookups. The prompt must be self-contained (the subagent sees nothing \
         of this conversation). Split by module using focus lists. Reconcile shared files before editing."
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "Self-contained subtask description"},
                "review_id":{"type":"string","description":"Use the same short ID for two or more independent checks of one explicit claim in this turn. Each child must return a verdict and evidence."},
                "focus":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string"},"description":"Project-relative files to investigate. Report anchors, dependencies, risks and checks. Does not grant access."},
                "max_turns":{"type":"integer","minimum":1,"description":"Lower this task's turn cap"},
                "summary_chars":{"type":"integer","minimum":256,"maximum":16384,"description":"Maximum final answer characters before truncation"},
                "agent": {"type": "string", "description": "Optional role name from the 'Subagents' section — uses that role's prompt/tools/model/budget"},
                "tools": {"type": "array", "items": {"type": "string"}, "description": "Restrict the read-only tool set to these names (a role's own list takes precedence)"}
            },
            "required": ["prompt"]
        })
    }

    /// 子代理各自独立上下文：同轮多个 task 可并发执行
    fn parallel(&self) -> bool {
        true
    }

    fn as_subagent(&self) -> Option<&SubagentTool> {
        Some(self)
    }

    fn parallel_slots(&self, args: &serde_json::Value) -> Option<Arc<tokio::sync::Semaphore>> {
        // 无效调用无需等配额。实际校验仍在 execute_inner 中对钩子处理后的参数执行。
        if args["prompt"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return None;
        }
        if let Some(agent) = args["agent"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let registry = self.registry.as_ref()?;
            if !registry
                .roles
                .read()
                .unwrap()
                .iter()
                .any(|role| role.name == agent)
            {
                return None;
            }
        }
        Some(self.slots.clone())
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        self.standalone(args, None).await
    }

    async fn execute_with_permit(
        &self,
        args: serde_json::Value,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> anyhow::Result<ToolOutput> {
        anyhow::ensure!(
            Arc::ptr_eq(permit.semaphore(), &self.slots),
            "invalid subagent permit"
        );
        self.standalone(args, Some(permit)).await
    }
}

impl SubagentTool {
    async fn standalone(
        &self,
        args: serde_json::Value,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> anyhow::Result<ToolOutput> {
        let ticket = self.runs.enqueue(&args, None);
        let output = self.tracked(args, permit, &ticket, true).await?;
        ticket.finish(&output);
        Ok(output)
    }

    pub(crate) async fn tracked(
        &self,
        args: serde_json::Value,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        ticket: &Ticket,
        replayable: bool,
    ) -> anyhow::Result<ToolOutput> {
        tokio::select! {
            biased;
            _ = ticket.cancel.cancelled() => Ok(Ticket::cancelled()),
            result = self.execute_inner(args,permit,ticket,replayable) => result,
        }
    }

    async fn execute_inner(
        &self,
        args: serde_json::Value,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        ticket: &Ticket,
        replayable: bool,
    ) -> anyhow::Result<ToolOutput> {
        let Some(prompt) = args["prompt"]
            .as_str()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            return Ok(ToolOutput::err(
                "[Error] task requires a non-empty 'prompt'",
            ));
        };

        if args.get("review_id").is_some() && review::id(&args).is_none() {
            return Ok(ToolOutput::err(
                "[Error] review_id must use 1–48 ASCII letters, digits, dots, underscores or hyphens",
            ));
        }
        let Some(focus) = runs::focus(&args) else {
            return Ok(ToolOutput::err(
                "[Error] focus requires 1–8 relative project file paths",
            ));
        };
        let positive = |key: &str, default: u64| {
            args.get(key)
                .map_or(Some(default), |v| v.as_u64().filter(|n| *n > 0))
        };
        let Some(turn_cap) =
            positive("max_turns", u32::MAX.into()).and_then(|n| u32::try_from(n).ok())
        else {
            return Ok(ToolOutput::err(
                "[Error] max_turns must be a positive integer",
            ));
        };
        let Some(answer_cap) = positive("summary_chars", MAX_ANSWER_CHARS as u64)
            .filter(|n| (256..=MAX_ANSWER_CHARS as u64).contains(n))
            .map(|n| n as usize)
        else {
            return Ok(ToolOutput::err(
                "[Error] summary_chars must be between 256 and 16384",
            ));
        };
        // 角色分发：按名取角色；未知角色列出可用项
        let role = match args["agent"]
            .as_str()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            Some(agent_name) => match self.registry.as_ref().and_then(|r| r.find(agent_name)) {
                Some(role) => Some(role),
                None => {
                    let available: Vec<String> = self
                        .registry
                        .as_ref()
                        .map(|r| r.roles().iter().map(|x| x.name.clone()).collect())
                        .unwrap_or_default();
                    return Ok(ToolOutput::err(format!(
                        "[Error] unknown agent '{agent_name}'. Available: {}",
                        if available.is_empty() {
                            "(none defined)".to_string()
                        } else {
                            available.join(", ")
                        }
                    )));
                }
            },
            None => None,
        };

        // 父级取消会丢弃本 future，排队和执行阶段的许可都由 RAII 自动释放。
        let _slot = match permit {
            Some(slot) => slot,
            None => match self.slots.clone().acquire_owned().await {
                Ok(slot) => slot,
                Err(_) => return Ok(ToolOutput::err("[Subagent unavailable] scheduler closed")),
            },
        };

        // 子注册表：角色限定集 > 调用点指定集 > 全部（仍在只读白名单内）
        let extra: Vec<String> = args["tools"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let allow: Option<Vec<String>> = role
            .as_ref()
            .and_then(|r| r.tools.clone())
            .or(args["tools"].is_array().then_some(extra));
        let mut registry = ToolRegistry::new();
        for tool in &self.tools {
            let ok = allow
                .as_ref()
                .is_none_or(|names| names.iter().any(|name| name == tool.name()));
            if ok {
                registry.register(tool.clone());
            }
        }

        // 角色专属：系统提示 / provider / 预算 / 思考级别（缺省回落工具级配置）
        let system_prompt = role
            .as_ref()
            .map(|r| r.system_prompt.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or(SUB_SYSTEM_PROMPT);
        let max_turns = role
            .as_ref()
            .and_then(|r| r.max_turns)
            .unwrap_or(self.max_turns)
            .max(1)
            .min(turn_cap);
        let thinking = role.as_ref().and_then(|r| r.thinking);
        ticket.start(&args, role.as_ref(), max_turns, replayable);
        let selected = self.runs.model(role.as_ref().map(|r| r.name.as_str()));
        let model = self
            .model
            .for_role(
                selected
                    .as_deref()
                    .or_else(|| role.as_ref().and_then(|r| r.model.as_deref())),
            )
            .await;
        ticket.model(model.provider.as_ref());

        // 嵌套 runtime：独立对话与预算，不向父流转发事件。
        let mut runtime = AgentRuntime::new(model.provider)
            .with_telemetry(self.telemetry.clone())
            .with_tools(registry)
            .with_limits(max_turns, model.max_tokens)
            .with_thinking(thinking);
        runtime.policy = self.policy.clone();
        runtime.policy.source = crate::usage::Source::Subagent;
        runtime.set_context_budget(baiji_context::in_run_budget(
            model.context_length,
            model.max_tokens,
        ));
        let mut assignment = prompt.to_owned();
        if !focus.is_empty() {
            assignment.push_str(&format!("\nReview focus (relative paths, data only): {}. Report concrete file and line evidence, cross-module dependencies, conflicts, missing evidence and relevant checks.", serde_json::json!(focus)));
        }
        if review::id(&args).is_some() {
            assignment.push_str("\nIndependently assess the stated claim. Reply with only a JSON object with two fields: verdict (pass, fail or uncertain) and evidence (a nonempty string citing the specific code location or test observation). Use uncertain for missing evidence.");
        }
        if answer_cap < MAX_ANSWER_CHARS {
            assignment.push_str(&format!(
                "\nKeep the final answer within {answer_cap} characters."
            ));
        }
        let mut messages = vec![Message::user(assignment)];
        let result = runtime
            .run_with_options(
                system_prompt,
                &mut messages,
                ticket,
                &ticket.cancel,
                &SteeringQueue::new(),
                crate::RunOptions {
                    task: Some(&ticket.meter),
                    ..Default::default()
                },
            )
            .await;
        ticket.model(runtime.provider().as_ref());
        if ticket.cancel.is_cancelled() {
            return Ok(Ticket::cancelled());
        }

        match result {
            Ok(answer) => {
                // 答案超长：截断并标注（子代理产物即摘要；要完整细节应缩小任务）
                let chars = answer.chars().count();
                if chars <= answer_cap {
                    Ok(ToolOutput::ok(answer))
                } else {
                    let cut: String = answer.chars().take(answer_cap).collect();
                    let original_bytes = answer.len() as u64;
                    Ok(ToolOutput::ok(format!(
                        "{cut}\n\n[subagent answer truncated at {answer_cap} of {chars} chars — \
                         narrow the task prompt and re-run for full detail]"
                    ))
                    .with_original_bytes(original_bytes))
                }
            }
            // 子代理失败不炸父 run：以错误工具结果回传，父模型可重试或换法
            Err(e) => {
                let kind = crate::error_kind(&e);
                ticket.failure(kind);
                if kind == "token_limit" {
                    return Ok(ToolOutput::err(
                        "[Subagent failed] Shared child token budget insufficient. Use existing evidence or narrow the review. Report uncovered work.",
                    ));
                }
                Ok(ToolOutput::err(format!("[Subagent failed] {e}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, StreamChunk};
    use futures::StreamExt as _;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// 每一轮都返回工具调用；计数见底后回答（脚本化）
    struct ScriptProvider {
        /// 每轮都发工具调用（永不回答）→ 触发子代理 max_turns
        always_tool: bool,
        /// 最终答案（默认短）
        answer: &'static str,
        calls: AtomicU32,
    }

    impl ScriptProvider {
        fn answering(answer: &'static str) -> Self {
            Self {
                always_tool: false,
                answer,
                calls: AtomicU32::new(0),
            }
        }

        fn never_answering() -> Self {
            Self {
                always_tool: true,
                answer: "",
                calls: AtomicU32::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl Provider for ScriptProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>>
        {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let chunks: Vec<anyhow::Result<StreamChunk>> = if self.always_tool || n == 1 {
                vec![
                    Ok(StreamChunk::ToolCallStart {
                        id: "t1".into(),
                        name: "lookup".into(),
                    }),
                    Ok(StreamChunk::ToolCallArguments {
                        id: "t1".into(),
                        arguments: "{}".into(),
                    }),
                    Ok(StreamChunk::Done),
                ]
            } else {
                vec![
                    Ok(StreamChunk::Content(self.answer.to_string())),
                    Ok(StreamChunk::Done),
                ]
            };
            Ok(futures::stream::iter(chunks).boxed())
        }
        fn protocol(&self) -> Protocol {
            Protocol::OpenAIChat
        }
        fn model(&self) -> &str {
            "mock"
        }
        fn provider_name(&self) -> &str {
            "mock"
        }
    }

    /// 返回大块标记文本的"检索"工具（子代理中间输出的替身）
    struct LookupTool;

    #[async_trait::async_trait]
    impl AgentTool for LookupTool {
        fn name(&self) -> &str {
            "lookup"
        }
        fn description(&self) -> &str {
            "bulk lookup"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("BULK-INTERMEDIATE-OUTPUT ".repeat(500)))
        }
    }

    fn task_tool(provider: Arc<ScriptProvider>) -> SubagentTool {
        SubagentTool::new(provider, vec![Arc::new(LookupTool)])
    }

    #[tokio::test]
    async fn task_uses_new_parent_and_discards_old_role_cache_on_swap() {
        let runtime =
            AgentRuntime::new(Arc::new(ScriptProvider::answering("first"))).with_max_tokens(5000);
        let task = SubagentTool::from_model(runtime.model_handle(), vec![Arc::new(LookupTool)]);
        let args = serde_json::json!({"prompt":"test"});
        let mut limits = baiji_ai::model_limits("mock", None);
        limits.max_output_tokens = Some(2048);
        let config = baiji_ai::ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.test",
            "test",
            "mock",
        );
        runtime.set_model(runtime.provider(), config.clone(), limits);
        let role = task.model.for_role(Some("review")).await;
        assert_eq!(role.max_tokens, 5000);
        assert!(Arc::ptr_eq(
            &role.provider,
            &task.model.for_role(Some("review")).await.provider
        ));
        assert_eq!(task.model.for_role(None).await.max_tokens, 2048);
        assert_eq!(task.execute(args.clone()).await.unwrap().content, "first");
        runtime.set_model(
            Arc::new(ScriptProvider::answering("second")),
            config,
            limits,
        );
        assert_eq!(task.execute(args).await.unwrap().content, "second");
        assert!(!Arc::ptr_eq(
            &role.provider,
            &task.model.for_role(Some("review")).await.provider
        ));
    }

    #[tokio::test]
    async fn subagent_permits_are_shared_and_cancelled_waiters_release_the_queue() {
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let held = slots.acquire().await.unwrap();
        let provider = Arc::new(ScriptProvider::answering("done"));
        let task = task_tool(provider.clone()).with_slots(slots.clone());
        let args = serde_json::json!({"prompt": "test"});
        {
            let blocked = task.execute(args.clone());
            tokio::pin!(blocked);
            assert!(futures::poll!(&mut blocked).is_pending());
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        }
        drop(held);
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), task.execute(args))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.content, "done");
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_task_returns_summary_not_intermediate_output() {
        let provider = Arc::new(ScriptProvider::answering(
            "SUMMARY: found 3 call sites (see file:line refs)",
        ));
        let tool = task_tool(provider);

        let out = tool
            .execute(serde_json::json!({"prompt": "find all callers of foo"}))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        // 父上下文只见最终答案
        assert!(
            out.content.contains("SUMMARY: found 3 call sites"),
            "{}",
            out.content
        );
        assert!(
            !out.content.contains("BULK-INTERMEDIATE-OUTPUT"),
            "intermediate output must not leak to the parent context"
        );
    }

    #[tokio::test]
    async fn test_subagent_failure_is_error_result_not_panic() {
        // 每轮都调工具 → 触发子代理 max_turns(2)
        let provider = Arc::new(ScriptProvider::never_answering());
        let tool = SubagentTool::new(provider, vec![Arc::new(LookupTool)]).with_max_turns(2);

        let out = tool
            .execute(serde_json::json!({"prompt": "loop forever"}))
            .await
            .unwrap();
        assert!(out.is_error, "{}", out.content);
        assert!(out.content.contains("[Subagent failed]"), "{}", out.content);
        assert!(out.content.contains("最大迭代"), "{}", out.content);
    }

    #[tokio::test]
    async fn test_recursion_filtered_from_sub_tools() {
        let provider = Arc::new(ScriptProvider::answering("inner"));
        let nested = task_tool(Arc::new(ScriptProvider::answering("nested")));
        let tool = SubagentTool::new(provider, vec![Arc::new(LookupTool), Arc::new(nested)]);
        // 子工具集里没有 task（深度上限 1）
        assert!(!tool.sub_tool_names().contains(&"task"));
        assert!(tool.sub_tool_names().contains(&"lookup"));
    }

    #[tokio::test]
    async fn test_long_answer_truncated_with_note() {
        let long = "x".repeat(20 * 1024);
        // 直接构造长答案 provider
        struct LongAnswer;
        #[async_trait::async_trait]
        impl Provider for LongAnswer {
            async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
                unreachable!()
            }
            async fn chat_stream(
                &self,
                _: ChatRequest,
            ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>>
            {
                Ok(futures::stream::iter(vec![
                    Ok(StreamChunk::Content("y".repeat(20 * 1024))),
                    Ok(StreamChunk::Done),
                ])
                .boxed())
            }
            fn protocol(&self) -> Protocol {
                Protocol::OpenAIChat
            }
            fn model(&self) -> &str {
                "mock"
            }
            fn provider_name(&self) -> &str {
                "mock"
            }
        }
        let _ = long;
        let tool = SubagentTool::new(Arc::new(LongAnswer), vec![Arc::new(LookupTool)]);
        let out = tool
            .execute(serde_json::json!({"prompt": "p"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(
            out.content.contains("truncated at"),
            "{}",
            out.content.chars().rev().take(200).collect::<String>()
        );
        assert!(out.original_bytes.is_some());
    }

    /// 父侧 provider：第一轮调 task 工具，第二轮给最终答案
    struct ParentProvider;

    #[async_trait::async_trait]
    impl Provider for ParentProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>>
        {
            static CALLS: AtomicU32 = AtomicU32::new(0);
            let n = CALLS.fetch_add(1, Ordering::SeqCst) + 1;
            let chunks: Vec<anyhow::Result<StreamChunk>> = if n == 1 {
                vec![
                    Ok(StreamChunk::ToolCallStart {
                        id: "p1".into(),
                        name: "task".into(),
                    }),
                    Ok(StreamChunk::ToolCallArguments {
                        id: "p1".into(),
                        arguments: r#"{"prompt":"find all callers of foo"}"#.into(),
                    }),
                    Ok(StreamChunk::Done),
                ]
            } else {
                vec![
                    Ok(StreamChunk::Content(
                        "done based on subagent findings".into(),
                    )),
                    Ok(StreamChunk::Done),
                ]
            };
            Ok(futures::stream::iter(chunks).boxed())
        }
        fn protocol(&self) -> Protocol {
            Protocol::OpenAIChat
        }
        fn model(&self) -> &str {
            "mock"
        }
        fn provider_name(&self) -> &str {
            "mock"
        }
    }

    #[tokio::test]
    async fn test_parent_context_isolation_end_to_end() {
        let sub = Arc::new(ScriptProvider::answering(
            "SUMMARY: 3 call sites (a.rs:12, b.rs:7, c.rs:99)",
        ));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(SubagentTool::new(sub, vec![Arc::new(LookupTool)])));

        let runtime = AgentRuntime::new(Arc::new(ParentProvider)).with_tools(registry);
        let mut history = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let answer = runtime
            .run(
                "sys",
                &mut history,
                &tx,
                &CancellationToken::new(),
                &SteeringQueue::new(),
            )
            .await
            .unwrap();
        assert!(answer.contains("done based on subagent findings"));

        // 父历史:task 工具结果携带子代理摘要;子代理中间输出与其 lookup
        // 调用一律不出现
        let tool_results: String = history
            .iter()
            .filter_map(|m| m.tool_results.as_ref())
            .flat_map(|rs| rs.iter().map(|r| r.content.clone()))
            .collect();
        assert!(
            tool_results.contains("SUMMARY: 3 call sites"),
            "{tool_results}"
        );
        assert!(
            !tool_results.contains("BULK-INTERMEDIATE-OUTPUT"),
            "subagent intermediate output leaked into the parent history"
        );
        let parent_calls: Vec<String> = history
            .iter()
            .filter_map(|m| m.tool_calls.as_ref())
            .flat_map(|cs| cs.iter().map(|c| c.name.clone()))
            .collect();
        assert_eq!(
            parent_calls,
            vec!["task"],
            "only the task call in parent history"
        );
    }

    #[tokio::test]
    async fn invalid_assignments_do_not_contact_the_provider_or_widen_a_role() {
        let provider = Arc::new(ScriptProvider::answering("a"));
        let tool = task_tool(provider.clone()).with_max_turns(1);
        for mut args in [
            serde_json::json!({"focus":["../secret"]}),
            serde_json::json!({"focus":["/root/file"]}),
            serde_json::json!({"focus":["."]}),
            serde_json::json!({"focus": ["x","y",3]}),
            serde_json::json!({"focus": []}),
            serde_json::json!({"max_turns":0}),
            serde_json::json!({"summary_chars":255}),
            serde_json::json!({"summary_chars":16385}),
        ] {
            args["prompt"] = serde_json::json!("inspect");
            assert!(tool.execute(args).await.unwrap().is_error);
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let result = tool
            .execute(serde_json::json!({"prompt":"inspect","max_turns":99}))
            .await
            .unwrap();
        assert!(result.is_error);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(tool.runs().snapshot().last().unwrap().max_turns, 1);
    }

    #[tokio::test]
    async fn test_prompt_required() {
        let provider = Arc::new(ScriptProvider::answering("a"));
        let tool = SubagentTool::new(provider, vec![Arc::new(LookupTool)]);
        let out = tool.execute(serde_json::json!({})).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("requires a non-empty 'prompt'"));
    }

    // ===== 可定义角色 =====

    #[test]
    fn test_parse_agent_role_frontmatter() {
        let role = parse_agent_role(
            "---\nname: reviewer\ndescription: finds issues\nmodel: glm-4.7\nthinking: high\nmax_turns: 20\ntools: [read, grep]\n---\nYou are a code reviewer.",
            "fallback",
        )
        .unwrap();
        assert_eq!(role.name, "reviewer");
        assert_eq!(role.description, "finds issues");
        assert_eq!(role.model.as_deref(), Some("glm-4.7"));
        assert_eq!(role.thinking, Some(ThinkingLevel::High));
        assert_eq!(role.max_turns, Some(20));
        assert_eq!(
            role.tools,
            Some(vec!["read".to_string(), "grep".to_string()])
        );
        assert_eq!(role.system_prompt, "You are a code reviewer.");

        // 无 frontmatter：文件名兜底，正文即提示
        let role = parse_agent_role("Just a body.", "generic-role").unwrap();
        assert_eq!(role.name, "generic-role");
        assert_eq!(role.system_prompt, "Just a body.");
        assert!(role.tools.is_none());

        assert_eq!(
            parse_agent_role("---\ntools: []\n---\ntest", "empty")
                .unwrap()
                .tools,
            Some(vec![])
        );

        // tools 逗号形式
        let role = parse_agent_role("---\nname: x\ntools: read, grep,ls\n---\nbody", "f").unwrap();
        assert_eq!(
            role.tools,
            Some(vec!["read".into(), "grep".into(), "ls".into()])
        );
    }

    #[test]
    fn test_load_agent_roles_project_overrides_user() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            user.path().join("reviewer.md"),
            "---\nname: reviewer\ndescription: old\n---\nold body",
        )
        .unwrap();
        std::fs::write(
            user.path().join("explorer.md"),
            "---\nname: explorer\ndescription: walks the tree\n---\nexplore body",
        )
        .unwrap();
        std::fs::write(
            project.path().join("reviewer.md"),
            "---\nname: reviewer\ndescription: new\n---\nnew body",
        )
        .unwrap();
        std::fs::write(user.path().join("not-markdown.txt"), "ignore me").unwrap();

        let roles = load_agent_roles(&[user.path().to_path_buf(), project.path().to_path_buf()]);
        assert_eq!(roles.len(), 2);
        // 项目同名覆盖用户级
        let reviewer = roles.iter().find(|r| r.name == "reviewer").unwrap();
        assert_eq!(reviewer.description, "new");
        assert_eq!(reviewer.system_prompt, "new body");
        // 字典序
        assert_eq!(roles[0].name, "explorer");
    }

    #[test]
    fn test_registry_load_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let registry = SubagentRegistry::new(vec![dir.path().to_path_buf()]);
        assert_eq!(registry.load(), 0);
        assert_eq!(registry.count(), 0);

        std::fs::write(
            dir.path().join("r1.md"),
            "---\nname: r1\ndescription: one\n---\nbody one",
        )
        .unwrap();
        assert_eq!(registry.load(), 1);
        assert!(registry.find("r1").is_some());
        assert!(registry.find("missing").is_none());

        // 热重载可见新增（TUI /subagents r 路径）
        std::fs::write(
            dir.path().join("r2.md"),
            "---\nname: r2\ndescription: two\n---\nbody two",
        )
        .unwrap();
        assert_eq!(registry.load(), 2);
        assert_eq!(registry.roles().len(), 2);
    }

    /// 捕获子代理请求（系统提示 / 工具定义 / 思考级别）的 Provider
    struct CapturingSubProvider {
        systems: std::sync::Mutex<Vec<String>>,
        tool_names: std::sync::Mutex<Vec<Vec<String>>>,
        thinking: std::sync::Mutex<Vec<Option<ThinkingLevel>>>,
    }

    #[async_trait::async_trait]
    impl Provider for CapturingSubProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            request: ChatRequest,
        ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>>
        {
            let system = request
                .messages
                .first()
                .map(|m| m.content.clone())
                .unwrap_or_default();
            self.systems.lock().unwrap().push(system);
            self.tool_names.lock().unwrap().push(
                request
                    .tools
                    .iter()
                    .flatten()
                    .map(|t| t.name.clone())
                    .collect(),
            );
            self.thinking.lock().unwrap().push(request.thinking);
            Ok(futures::stream::iter(vec![
                Ok(StreamChunk::Content("role answer".into())),
                Ok(StreamChunk::Done),
            ])
            .boxed())
        }
        fn protocol(&self) -> Protocol {
            Protocol::OpenAIChat
        }
        fn model(&self) -> &str {
            "mock"
        }
        fn provider_name(&self) -> &str {
            "mock"
        }
    }

    #[tokio::test]
    async fn test_role_dispatch_prompt_tools_thinking() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("reviewer.md"),
            "---\nname: reviewer\ndescription: finds issues\ntools: [lookup]\nthinking: high\n---\nYou are a senior code reviewer.",
        )
        .unwrap();
        let registry = Arc::new(SubagentRegistry::new(vec![dir.path().to_path_buf()]));
        registry.load();

        let provider = Arc::new(CapturingSubProvider {
            systems: std::sync::Mutex::new(Vec::new()),
            tool_names: std::sync::Mutex::new(Vec::new()),
            thinking: std::sync::Mutex::new(Vec::new()),
        });
        struct OtherTool;
        #[async_trait::async_trait]
        impl AgentTool for OtherTool {
            fn name(&self) -> &str {
                "other"
            }
            fn description(&self) -> &str {
                "other"
            }
            fn parameters(&self) -> serde_json::Value {
                serde_json::json!({"type": "object"})
            }
            async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("other"))
            }
        }
        let tool = SubagentTool::new(
            provider.clone(),
            vec![Arc::new(LookupTool), Arc::new(OtherTool)],
        )
        .with_roles(registry);

        let out = tool
            .execute(serde_json::json!({
                "prompt": "review this diff",
                "agent": "reviewer"
            }))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("role answer"));

        // 角色的系统提示/工具集/思考级别全部生效
        assert!(
            provider.systems.lock().unwrap()[0].contains("You are a senior code reviewer."),
            "{}",
            provider.systems.lock().unwrap()[0]
        );
        assert_eq!(provider.tool_names.lock().unwrap()[0], vec!["lookup"]);
        assert_eq!(
            provider.thinking.lock().unwrap()[0],
            Some(ThinkingLevel::High)
        );
    }

    #[tokio::test]
    async fn test_unknown_agent_lists_available() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.md"),
            "---\nname: alpha\ndescription: d\n---\nbody",
        )
        .unwrap();
        let registry = Arc::new(SubagentRegistry::new(vec![dir.path().to_path_buf()]));
        registry.load();
        let tool = SubagentTool::new(
            Arc::new(ScriptProvider::answering("x")),
            vec![Arc::new(LookupTool)],
        )
        .with_roles(registry);

        let out = tool
            .execute(serde_json::json!({"prompt": "p", "agent": "nope"}))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(
            out.content.contains("unknown agent 'nope'"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("alpha"),
            "lists available: {}",
            out.content
        );
    }
}
