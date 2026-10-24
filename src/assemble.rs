//! 运行时装配：模型（Provider）解析 + 执行环境 / 工具 / 插件 / Runtime / Harness 的组装。
//!
//! 三种入口共用这一份装配：交互式 TUI、`baiji -e` 一次性执行、`baiji serve` 常驻模式
//! （后者按工作目录、按会话反复装配）。装配本身不读 CLI 参数、不取当前目录，
//! 一切输入都来自 [`AppConfig`]、[`ModelSetup`] 与 [`AssembleOptions`]，
//! 所以三种入口行为一致，也便于在临时目录里测试。
//!
//! - [`resolve_model`]：配置 → 厂商 / 端点 / 模型 / 上限 → Provider
//! - [`build_env`]：policy 段 + 额外放行目录 + 后台开关 → 执行环境
//! - [`assemble`]：工具、skills、MCP、子代理、插件、钩子、遥测、Runtime、Harness 全部装配

use crate::config::AppConfig;
use anyhow::Result;
use baiji_agent::{AgentRuntime, HookRegistry, ToolRegistry};
use baiji_harness::AgentHarness;
use baiji_telemetry::{NoopTelemetry, Telemetry};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

/// 续会话时会话文件不存在（serve 据此回 -32004）
#[derive(Debug)]
pub struct SessionNotFound(pub String);

impl std::fmt::Display for SessionNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "会话 {} 不存在", self.0)
    }
}

impl std::error::Error for SessionNotFound {}

/// 模型解析的结果：厂商、最终的 Provider 构建配置、已构建的 Provider、上限与密钥来源
#[derive(Clone)]
pub struct ModelSetup {
    pub vendor: &'static baiji_ai::VendorPreset,
    pub provider_config: baiji_ai::ProviderConfig,
    pub provider: Arc<dyn baiji_ai::Provider>,
    pub limits: baiji_ai::ModelLimits,
    /// api_key 的来源（显式配置 / 环境变量名）。
    /// TUI 与 headless 不读它（日志里已打印），留给 serve 的 status 使用
    #[allow(dead_code)]
    pub key_source: String,
}

/// 配置与 Provider：resolve → 显式模型 / 端点默认模型 / 自动发现 →
/// 聚合厂商按模型路由 → 上限 → build_provider
pub async fn resolve_model(app_config: &AppConfig) -> Result<ModelSetup> {
    let resolved = app_config.resolve()?;
    info!(
        "vendor: {} ({}) · endpoint: {} · protocol: {} · base_url: {} · key from: {}",
        resolved.vendor.display_name,
        resolved.vendor.id,
        app_config.endpoint.as_deref().unwrap_or("api"),
        resolved.config.protocol.as_str(),
        resolved.config.base_url,
        resolved.key_source
    );

    // 模型：显式配置 > 自动发现（按厂商偏好挑对话模型）
    let mut provider_config = resolved.config;
    let discovered: Option<baiji_ai::ModelInfo> = match app_config.model.as_deref() {
        Some(model) if !model.is_empty() => {
            provider_config.model = model.to_string();
            lookup_model_info(resolved.vendor, &provider_config).await
        }
        _ => {
            // 订阅制端点只接受固定模型 id（如 Kimi Code 的 kimi-for-coding）
            let variant_default = app_config
                .endpoint
                .as_deref()
                .and_then(|name| resolved.vendor.find_endpoint(name))
                .and_then(|variant| variant.default_model);
            match variant_default {
                Some(model) => {
                    info!("using endpoint default model '{model}'");
                    provider_config.model = model.to_string();
                    None
                }
                None => {
                    let picked = pick_model(resolved.vendor, &provider_config).await?;
                    provider_config.model = picked.id.clone();
                    Some(picked)
                }
            }
        }
    };

    // 聚合厂商（OpenCode Zen）按模型家族选协议；用户显式配置的 endpoint/protocol 优先
    if app_config.endpoint.is_none()
        && app_config.protocol.is_none()
        && let Some(endpoint) = baiji_ai::auto_endpoint(resolved.vendor, &provider_config.model)
    {
        let routed = baiji_ai::resolve_vendor(
            resolved.vendor,
            Some(endpoint),
            app_config.base_url.as_deref(),
            None,
        )?;
        if routed.protocol != provider_config.protocol {
            info!(
                "model '{}' routed to endpoint '{endpoint}' ({})",
                provider_config.model,
                routed.protocol.as_str()
            );
        }
        provider_config.protocol = routed.protocol;
        provider_config.base_url = routed.base_url;
    }
    let limits = baiji_ai::model_limits(&provider_config.model, discovered.as_ref());
    info!(
        "model limits: context={} max_output={:?} ({})",
        limits.context_length,
        limits.max_output_tokens,
        if limits.discovered {
            "from vendor API"
        } else {
            "built-in fallback"
        }
    );
    // clone 留底：子代理角色的 model 字段按此原料构建独立 provider
    let provider = baiji_ai::build_provider(provider_config.clone())?;
    info!("model: {}", provider_config.model);

    Ok(ModelSetup {
        vendor: resolved.vendor,
        provider_config,
        provider,
        limits,
        key_source: resolved.key_source,
    })
}

/// 一次装配的输入
pub struct AssembleOptions {
    pub workdir: PathBuf,
    /// 只在这次装配里额外放行的目录（绝对路径）
    pub extra_roots: Vec<PathBuf>,
    /// Some = 续这个会话；None = 新建归属 workdir 项目的会话
    pub session: Option<String>,
    pub plan: bool,
    pub background_jobs: bool,
}

/// 一次装配的产出
pub struct Assembled {
    pub harness: AgentHarness,
    /// 后台任务注册表（bash 生产、jobs 消费；TUI 的 /tasks、/kill 也用它）
    pub job_registry: Arc<baiji_tools::tools::jobs::JobRegistry>,
}

/// policy 段 + 额外目录 + 后台开关 → 执行环境
pub fn build_env(
    app_config: &AppConfig,
    workdir: &Path,
    baiji_dir: &Path,
    extra_roots: &[PathBuf],
    background_jobs: bool,
) -> baiji_tools::ExecutionEnv {
    let mut env = baiji_tools::ExecutionEnv::new(workdir)
        .with_ctx_store(baiji_dir.join("ctx-store"))
        .with_max_output_bytes(app_config.policy.max_tool_output_bytes)
        .with_command_timeout(std::time::Duration::from_secs(
            app_config.policy.bash_timeout_secs,
        ));
    for extra in &app_config.policy.allowed_paths {
        env = env.with_allowed_root(extra);
    }
    // 只在这次装配里放行的目录（桌宠拖入文件所在的文件夹等）
    for extra in extra_roots {
        env = env.with_allowed_root(extra);
    }
    if !app_config.policy.compression_enabled {
        env = env.without_compression();
    }
    if !background_jobs {
        env = env.without_background_jobs();
    }
    env
}

/// 执行环境与工具 → web / 记忆 / todo / skills / MCP / 子代理 / 外部 agent → 插件 →
/// 钩子 → 遥测 → Runtime → Harness（压缩、记忆、skills、system.md、项目说明、模板、遥测）。
///
/// `approver` 只在 `require_confirmation_tools` 非空时用到（与原来一致）。
/// 续会话（`opts.session` 为 Some）时会话文件不存在，返回 [`SessionNotFound`]
/// （在装配任何工具之前就检查）。
pub async fn assemble(
    app_config: &AppConfig,
    model: &ModelSetup,
    baiji_dir: &Path,
    approver: Arc<dyn baiji_agent::Approver>,
    opts: AssembleOptions,
) -> Result<Assembled> {
    // ---- 续会话先确认会话文件在 ----
    // 放在最前面：缺了就立刻失败，不白白装配工具、启动 MCP 服务（serve 的 -32004 路径）；
    // 给出可识别的错误，不落到 load 的泛化报错
    let sessions_dir = baiji_dir.join("sessions");
    if let Some(session_id) = &opts.session
        && !baiji_harness::JsonlStore::new(&sessions_dir).exists(session_id)
    {
        return Err(SessionNotFound(session_id.clone()).into());
    }

    // ---- 执行环境与工具 ----
    let workdir: &Path = &opts.workdir;
    let env = build_env(
        app_config,
        workdir,
        baiji_dir,
        &opts.extra_roots,
        opts.background_jobs,
    );
    // 外部 coding agent 工具共用同一执行环境（env 随后移入 builtin_tools）
    let agent_env = Arc::new(env.clone());

    let mut tools = ToolRegistry::new();
    // 注册表同 bash(生产)/jobs(消费) 共享，TUI 的 /tasks、/kill 也用它
    let (builtin, job_registry) = baiji_tools::builtin_tools_with_jobs(env);
    for tool in builtin {
        tools.register(tool);
    }

    // ---- web 工具（webfetch / websearch）：web 配置段全局专用，BAIJI_WEB=off 关闭 ----
    // 须在子代理工具子集收集之前注册（两者都在只读白名单内）
    let web = baiji_tools::web_tools(agent_env.clone(), &app_config.web);
    if web.is_empty() {
        info!("web tools disabled");
    } else {
        info!(
            "web tools registered (search engines: {})",
            app_config
                .web
                .engines()
                .iter()
                .map(|e| e.as_str())
                .collect::<Vec<_>>()
                .join(" → ")
        );
    }
    for tool in web {
        tools.register(tool);
    }

    // ---- 跨会话项目记忆（memory 工具 + 系统提示注入）----
    let memory_store = Arc::new(baiji_harness::MemoryStore::open(baiji_dir.join("memory")));
    let memory_project = baiji_harness::project_key(workdir);
    tools.register(Arc::new(baiji_harness::MemoryTool::new(
        memory_store.clone(),
        memory_project.clone(),
    )));
    info!("project memory enabled for '{memory_project}'");

    // ---- 会话任务清单（todo 工具 + 系统提示注入，长程任务状态外置）----
    let todo_store = Arc::new(baiji_harness::TodoStore::new());
    tools.register(Arc::new(baiji_harness::TodoTool::new(todo_store.clone())));
    // 历史会话检索 / 取回被压缩掉的原始轮次（与 harness 共享当前会话 id）
    let session_cursor: baiji_harness::SessionCursor = Default::default();
    tools.register(Arc::new(baiji_harness::RecallTool::new(
        baiji_dir.join("sessions"),
        Some(memory_project.clone()),
        session_cursor.clone(),
    )));

    // skills：同名时项目级 ./.baiji/skills 覆盖用户级 ~/.baiji/skills
    // （load_skills 后者覆盖前者，故用户级在前）。系统提示只列清单，正文经 skill 工具按需加载
    let skills = baiji_harness::load_skills(&[
        baiji_dir.join("skills"),
        workdir.join(".baiji").join("skills"),
    ]);
    // 配置过滤:skills.enabled 总开关 + disabled 按名禁用
    let (skills, skills_skipped) = baiji_harness::filter_skills(
        skills,
        app_config.skills.enabled,
        &app_config.skills.disabled,
    );
    if !app_config.skills.enabled {
        info!("skills disabled by config (BAIJI_SKILLS=off does the same without editing)");
    } else if !skills_skipped.is_empty() {
        warn!("skills disabled by name: {:?}", skills_skipped);
    }
    if !skills.is_empty() {
        info!(
            "loaded {} skills: {:?}",
            skills.len(),
            skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()
        );
        tools.register(Arc::new(baiji_harness::SkillTool::new(skills.clone())));
    }

    // ---- MCP 工具（项目根存在 mcporter.json 时启用）----
    let mcporter_config = workdir.join("mcporter.json");
    match baiji_extensions::register_mcp_tools(&mut tools, mcporter_config.clone()).await {
        Ok(count) if count > 0 => {
            info!(
                "registered {count} MCP tools from {}",
                mcporter_config.display()
            )
        }
        Ok(_) => {}
        Err(e) => warn!("MCP discovery failed: {e}"),
    }

    // ---- 子代理 task 工具（T8）：只读工具子集 + 独立上下文 + 可定义角色 ----
    // 中间输出不进主对话；角色（agents/*.md）经共享注册表分发，/subagents r 热重载
    let agent_dirs = vec![baiji_dir.join("agents"), workdir.join(".baiji/agents")];
    let subagent_registry = Arc::new(baiji_agent::SubagentRegistry::new(agent_dirs));
    let role_count = subagent_registry.load();
    info!("subagent roles loaded: {role_count}");
    let sub_tools: Vec<Arc<dyn baiji_agent::AgentTool>> = tools
        .tools()
        .iter()
        .filter(|t| baiji_agent::SUBAGENT_ALLOWED_TOOLS.contains(&t.name()))
        .cloned()
        .collect();
    tools.register(Arc::new(
        baiji_agent::SubagentTool::new(model.provider.clone(), sub_tools)
            .with_max_turns(20)
            .with_roles(subagent_registry.clone())
            // 角色 model 字段生效的原料（无则角色回落父级 provider）
            .with_provider_config(model.provider_config.clone()),
    ));
    info!("subagent task tool registered (read-only tools, max 20 turns, roles dispatchable)");

    // ---- 外部 coding agent 工具（codex/claude/pi 等；external_agents 配置）----
    // 名称非法或与已有工具冲突的条目跳过并告警；env 与内置工具同源
    let external_agent_specs = app_config.external_agents.clone().unwrap_or_default();
    let external_count =
        baiji_tools::register_external_agents(&mut tools, &agent_env, &external_agent_specs);
    if external_count > 0 {
        info!(
            "external coding agents registered ({external_count}): {}",
            external_agent_specs
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // ---- 插件 ----
    let mut hooks = HookRegistry::new();
    let applied = baiji_extensions::PluginManager::new()
        .add(Box::new(baiji_extensions::ClockPlugin))
        .add(Box::new(baiji_extensions::SafetyPlugin::new(workdir)))
        .apply(&mut tools, &mut hooks)?;
    info!(
        "tools: {} ({}) · plugins: {}",
        tools.len(),
        tools.names().join(", "),
        applied.join(", ")
    );

    // ---- 用户命令钩子（config `hooks` 段；BAIJI_HOOKS=off 总闸已在配置层处理） ----
    if !app_config.hooks.is_empty() {
        hooks.register(std::sync::Arc::new(
            baiji_extensions::CommandHooks::from_config(app_config.hooks.clone()),
        ));
        info!(
            "registered {} user command hook(s) (exit 2 on tool_call blocks; BAIJI_HOOKS=off disables)",
            app_config.hooks.count()
        );
    }

    // ---- 遥测（BAIJI_TELEMETRY=file 时落盘 JSONL，默认 Noop）----
    let telemetry: Arc<dyn Telemetry> = match std::env::var("BAIJI_TELEMETRY").as_deref() {
        Ok("file") | Ok("jsonl") => {
            let trace_file = baiji_dir
                .join("traces")
                .join(format!("trace_{}.jsonl", chrono_time_compact()));
            match baiji_telemetry::JsonlTelemetry::open(&trace_file) {
                Ok(t) => {
                    info!("telemetry → {}", trace_file.display());
                    Arc::new(t)
                }
                Err(e) => {
                    warn!("telemetry file backend unavailable ({e}), falling back to noop");
                    Arc::new(NoopTelemetry)
                }
            }
        }
        _ => Arc::new(NoopTelemetry),
    };

    // ---- Runtime + Harness ----
    let limits = model.limits;
    let mut runtime_builder = AgentRuntime::new(model.provider.clone())
        .with_tools(tools)
        .with_hooks(hooks)
        .with_telemetry(telemetry.clone());
    if let Some(max_tokens) = app_config.max_tokens {
        runtime_builder = runtime_builder.with_max_tokens(max_tokens);
    }
    // 思考级别（minimal/low/medium/high；非法值告警并忽略）
    if let Some(raw) = app_config.thinking.as_deref() {
        match baiji_ai::ThinkingLevel::parse(raw) {
            Some(level) => {
                info!("thinking level: {}", level.effort());
                runtime_builder = runtime_builder.with_thinking(Some(level));
            }
            None => warn!("ignoring invalid thinking level '{raw}' (minimal/low/medium/high)"),
        }
    }
    // 不超过模型自身的输出上限（超出会被 API 直接拒绝）
    if let Some(cap) = limits.max_output_tokens.and_then(|c| u32::try_from(c).ok())
        && runtime_builder.max_tokens() > cap
    {
        warn!("max_tokens clamped to model limit {cap}");
        runtime_builder = runtime_builder.with_max_tokens(cap);
    }
    if !app_config.policy.require_confirmation_tools.is_empty() {
        // 不可逆 bash 命令（git reset --hard / curl|sh …）无视 AllowAll 必弹并展示原因；
        // 只读检查命令（路径都在白名单内）免弹窗——headless 未加 --yes 时也能跑
        let mut gate = baiji_agent::ConfirmationGate::new(
            app_config.policy.require_confirmation_tools.clone(),
            approver,
        )
        .with_escalation(baiji_extensions::irreversible_escalation(
            workdir.to_path_buf(),
        ));
        if app_config.policy.auto_approve_readonly {
            gate = gate.with_auto_approve(baiji_extensions::readonly_auto_approve(
                agent_env.allowed_roots.clone(),
                &app_config.policy.trusted_commands,
            ));
        }
        runtime_builder = runtime_builder.with_confirmation(gate);
    }
    if app_config.policy.verbosity_steer {
        info!("verbosity steer enabled (constant conciseness suffix on the last user turn)");
        runtime_builder = runtime_builder.with_verbosity_steer(true);
    }
    // 计划模式（`--plan`）：只读规划态，非白名单工具在 runtime 内被拒绝
    if opts.plan {
        info!("plan mode enabled (read-only tool gate)");
        runtime_builder = runtime_builder.with_plan_mode(true);
    }
    // 运行中精简旧工具结果时的可逆 spill（与 expand 共用 ctx store；
    // 闭包注入避免 agent → tools 的依赖环）
    let ctx_store_dir = baiji_dir.join("ctx-store");
    runtime_builder = runtime_builder.with_spill({
        let dir = ctx_store_dir.clone();
        Arc::new(move |content: &str| baiji_tools::spill_to_store(&dir, content))
    });

    // 运行时限制与重试（配置 `max_turns` / `retry` 段；缺省值即旧行为）
    let effective_max_tokens = runtime_builder.max_tokens();
    runtime_builder = runtime_builder
        .with_limits(app_config.max_turns, effective_max_tokens)
        .with_retry(
            app_config.retry.max_retries,
            app_config.retry.base_delay_ms,
            app_config.retry.max_delay_ms,
        );
    let runtime = Arc::new(runtime_builder);

    let mut harness = match &opts.session {
        Some(session_id) => {
            info!("resuming session {session_id}");
            AgentHarness::load(runtime, sessions_dir, session_id)?
        }
        None => AgentHarness::new_with_project(
            runtime,
            sessions_dir,
            Some(baiji_harness::project_key(workdir)),
        )?,
    };

    // 压缩阈值随模型上下文窗口而定（不再固定 48k）；
    // `compaction` 段可覆盖预算/保留轮次，enabled=false 时两级压缩全关
    harness.set_context_window(limits.context_length);
    harness.set_compaction_policy(
        app_config.compaction_policy(limits.context_length, effective_max_tokens),
    );

    // 历史 tool result stub 化与 expand 工具共用同一 ctx store
    harness.set_ctx_store(ctx_store_dir);

    // 任务清单（与已注册的 TodoTool 共享存储）
    harness.set_todos(todo_store);
    harness.set_session_cursor(session_cursor);

    // 子代理角色（与已注册的 task 工具共享注册表：分发 + 系统提示段）
    harness.set_subagents(subagent_registry);

    // spec 驱动模式的规格文件目录（项目内 .baiji/specs）
    harness.set_spec_dir(workdir.join(".baiji/specs"));
    // 系统提示的 {{cwd}} 取这次运行的工作目录（serve 常驻进程的当前目录是 Host 的，不能用）
    harness.set_workdir(workdir);

    // LLM 压缩摘要（可选）
    if app_config.llm_compaction.unwrap_or(false) {
        info!("LLM compaction enabled");
        harness.set_llm_compaction(true);
    }

    // 跨会话记忆注入系统提示
    harness.set_memory(memory_store, memory_project);

    if !skills.is_empty() {
        harness.set_skills(&skills);
    }

    // 自定义系统提示：项目级 ./.baiji/system.md 优先于用户级 ~/.baiji/system.md
    // （模板变量 {{cwd}} {{date}} {{os}} {{model}} 每次运行时渲染）
    for candidate in [
        workdir.join(".baiji").join("system.md"),
        baiji_dir.join("system.md"),
    ] {
        if let Ok(custom) = std::fs::read_to_string(&candidate)
            && !custom.trim().is_empty()
        {
            info!("using custom system prompt {}", candidate.display());
            harness.set_base_prompt(custom);
            break;
        }
    }

    // 项目说明（AGENTS.md / CLAUDE.md：~/.baiji 全局 + git 根到当前目录逐级；BAIJI_AGENTS_MD=off 关闭）
    let instructions = baiji_harness::load_project_instructions(workdir, Some(baiji_dir));
    if instructions.is_some() {
        info!("project instructions loaded (AGENTS.md / CLAUDE.md)");
    }
    harness.set_project_instructions(instructions);

    // 用户 prompt 模板（/name 参数）：同名时项目级覆盖用户级
    let templates = baiji_harness::load_templates(&[
        baiji_dir.join("prompts"),
        workdir.join(".baiji").join("prompts"),
    ]);
    if !templates.is_empty() {
        info!(
            "loaded {} prompt templates: {:?}",
            templates.len(),
            templates
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
        );
        harness.set_templates(templates);
    }
    harness.set_telemetry(telemetry);

    Ok(Assembled {
        harness,
        job_registry,
    })
}

fn chrono_time_compact() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| format!("{}", d.as_secs()))
        .unwrap_or_else(|_| "0".to_string())
}

/// 模型自动发现：按厂商偏好从模型列表里挑一个对话模型；厂商不支持发现或
/// 发现失败时报错并引导用户显式配置。
async fn pick_model(
    vendor: &baiji_ai::VendorPreset,
    provider_config: &baiji_ai::ProviderConfig,
) -> Result<baiji_ai::ModelInfo> {
    let vendor_hint = "请在配置中显式设置 model 字段";
    if !vendor.model_discovery {
        warn!(
            "model not configured; vendor '{}' does not expose a models API, {vendor_hint}",
            vendor.id
        );
        anyhow::bail!("无法自动发现模型（{vendor_hint}）");
    }

    match baiji_ai::discover_models(vendor, provider_config).await {
        Ok(models) => match baiji_ai::pick_default_model(vendor, &models) {
            Some(picked) => {
                info!(
                    "discovered {} models via API, using '{}'",
                    models.len(),
                    picked.id
                );
                eprintln!(
                    "未配置 model，已自动选择 '{}'（共 {} 个可用；可用 /model 或配置文件更改）",
                    picked.id,
                    models.len()
                );
                Ok(picked.clone())
            }
            None => {
                warn!(
                    "no chat-capable model in list of {}, {vendor_hint}",
                    models.len()
                );
                anyhow::bail!("模型列表中没有可用的对话模型（{vendor_hint}）")
            }
        },
        Err(e) => {
            warn!("model discovery failed: {e}");
            anyhow::bail!("模型自动发现失败: {e}（{vendor_hint}）")
        }
    }
}

/// 已显式配置 model 时，尽力查询其元数据（上下文窗口/输出上限）。
/// 限时 4 秒、失败静默：拿不到就用内置兜底表，不拖慢也不阻断启动。
async fn lookup_model_info(
    vendor: &baiji_ai::VendorPreset,
    provider_config: &baiji_ai::ProviderConfig,
) -> Option<baiji_ai::ModelInfo> {
    if !vendor.model_discovery {
        return None;
    }
    let lookup = baiji_ai::discover_models(vendor, provider_config);
    match tokio::time::timeout(std::time::Duration::from_secs(4), lookup).await {
        Ok(Ok(models)) => models.into_iter().find(|m| m.id == provider_config.model),
        Ok(Err(e)) => {
            warn!("model metadata lookup failed: {e}");
            None
        }
        Err(_) => {
            warn!("model metadata lookup timed out");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use async_trait::async_trait;
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, Provider, ProviderConfig, StreamChunk};
    use futures::StreamExt as _;
    use futures::stream::BoxStream;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    /// 桩 Provider：流式返回固定答案，不联网
    struct StubProvider;

    #[async_trait]
    impl Provider for StubProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> anyhow::Result<BoxStream<'static, anyhow::Result<StreamChunk>>> {
            Ok(futures::stream::iter(vec![
                Ok(StreamChunk::Content("答案".into())),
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

    fn stub_model() -> ModelSetup {
        ModelSetup {
            vendor: baiji_ai::find_vendor("glm").unwrap(),
            provider_config: ProviderConfig::new(
                Protocol::OpenAIChat,
                "http://127.0.0.1:9",
                "k",
                "mock",
            ),
            provider: Arc::new(StubProvider),
            limits: baiji_ai::model_limits("mock", None),
            key_source: "test".into(),
        }
    }

    fn template_config() -> AppConfig {
        serde_json::from_str::<AppConfig>(&AppConfig::template()).unwrap()
    }

    /// 在临时目录里装配一次（home 充当 ~/.baiji，work 充当项目目录）
    async fn assemble_in(
        home: &std::path::Path,
        work: &std::path::Path,
        session: Option<String>,
    ) -> anyhow::Result<Assembled> {
        assemble(
            &template_config(),
            &stub_model(),
            home,
            Arc::new(baiji_agent::AutoApprover),
            AssembleOptions {
                workdir: work.into(),
                extra_roots: vec![],
                session,
                plan: false,
                background_jobs: true,
            },
        )
        .await
    }

    #[test]
    fn test_build_env_applies_policy_extra_roots_and_background_flag() {
        let work = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let mut cfg = template_config();
        cfg.policy.allowed_paths = vec!["sub".into()];
        let env = build_env(
            &cfg,
            work.path(),
            work.path(),
            &[extra.path().to_path_buf()],
            false,
        );
        assert_eq!(env.allowed_roots[0], work.path());
        assert!(env.allowed_roots.contains(&work.path().join("sub")));
        assert!(env.allowed_roots.contains(&extra.path().to_path_buf()));
        assert!(!env.background_jobs);
        assert!(build_env(&cfg, work.path(), work.path(), &[], true).background_jobs);
    }

    #[tokio::test]
    async fn test_assemble_new_session_runs_and_persists_under_the_project() {
        let work = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let built = assemble_in(home.path(), work.path(), None).await.unwrap();
        let mut harness = built.harness;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let answer = harness
            .run(
                "你好",
                &tx,
                &CancellationToken::new(),
                &baiji_agent::SteeringQueue::new(),
            )
            .await
            .unwrap();
        assert_eq!(answer, "答案");
        let id = harness.session().meta.id.clone();
        assert!(baiji_harness::JsonlStore::new(home.path().join("sessions")).exists(&id));
        assert_eq!(
            harness.session().meta.project.as_deref(),
            Some(baiji_harness::project_key(work.path()).as_str())
        );
    }

    #[tokio::test]
    async fn test_assemble_resumes_and_reports_a_missing_session() {
        let work = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();

        // 先按上一个测试的方式新建并跑一轮，记下 id
        let mut first = assemble_in(home.path(), work.path(), None)
            .await
            .unwrap()
            .harness;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        first
            .run(
                "你好",
                &tx,
                &CancellationToken::new(),
                &baiji_agent::SteeringQueue::new(),
            )
            .await
            .unwrap();
        let id = first.session().meta.id.clone();
        drop(first);

        // 续这个会话：同一个 id，历史完整（一问一答共两条）
        let resumed = assemble_in(home.path(), work.path(), Some(id.clone()))
            .await
            .unwrap()
            .harness;
        assert_eq!(resumed.session().meta.id, id);
        assert_eq!(resumed.session().messages.len(), 2);

        // 会话文件不存在：报 SessionNotFound，带上请求的 id
        let err = assemble_in(home.path(), work.path(), Some("missing_1".into()))
            .await
            .err()
            .expect("a missing session must be an error");
        assert_eq!(
            err.downcast_ref::<SessionNotFound>().map(|e| e.0.as_str()),
            Some("missing_1")
        );
    }

    /// 续一个不存在的会话要在装配工具和 MCP 之前就失败：
    /// serve 的 -32004 路径不该白白启动 MCP 服务
    #[tokio::test]
    async fn test_assemble_checks_the_session_before_starting_any_mcp_server() {
        let work = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        // 探针 MCP 服务：一旦被启动就留下标记文件
        let marker = work.path().join("mcp-started");
        let config = serde_json::json!({
            "mcpServers": {
                "probe": {
                    "command": "sh",
                    "args": ["-c", format!("touch '{}'", marker.display())]
                }
            }
        });
        std::fs::write(work.path().join("mcporter.json"), config.to_string()).unwrap();

        let err = assemble_in(home.path(), work.path(), Some("missing_1".into()))
            .await
            .err()
            .expect("a missing session must be an error");
        assert!(err.downcast_ref::<SessionNotFound>().is_some());
        assert!(
            !marker.exists(),
            "MCP server was started before the session check"
        );

        // 对照：新会话会装配 MCP，探针确实会被启动（证明上面的断言不是空转）
        assemble_in(home.path(), work.path(), None).await.unwrap();
        assert!(
            marker.exists(),
            "the probe must start when assembly proceeds"
        );
    }
}
