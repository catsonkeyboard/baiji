//! 运行时装配：模型（Provider）解析 + 执行环境 / 工具 / 插件 / Runtime / Harness 的组装。
//!
//! 三种入口共用这一份装配：交互式 TUI、`baiji -e` 一次性执行、`baiji serve` 常驻模式
//! （后者按工作目录、按会话反复装配）。装配本身不读 CLI 参数、不取当前目录，
//! 一切输入都来自 [`AppConfig`]、[`ModelSetup`] 与 [`AssembleOptions`]，
//! 所以三种入口行为一致，也便于在临时目录里测试。
//!
//! - [`build_env`]：policy 段 + 额外放行目录 + 后台开关 → 执行环境
//! - [`assemble`]：工具、skills、MCP、子代理、插件、钩子、遥测、Runtime、Harness 全部装配

use crate::config::AppConfig;
use crate::models::ModelSetup;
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

pub(crate) fn check_session(dir: &Path, options: &AssembleOptions) -> Result<()> {
    if let Some(id) = &options.session {
        let store = baiji_harness::JsonlStore::new(dir);
        if !store.exists(id) {
            return Err(SessionNotFound(id.clone()).into());
        }
        store.check_project(id, &baiji_harness::project_key(&options.workdir))?;
    }
    Ok(())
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
pub(crate) struct Assembled {
    pub lsp: crate::lsp::Manager,
    pub access: crate::project::ProjectAccess,
    pub harness: AgentHarness,
    pub changes: baiji_tools::changes::ChangeHistory,
    /// 后台任务注册表（bash 生产、jobs 消费；TUI 的 /tasks、/kill 也用它）
    pub job_registry: Arc<baiji_tools::tools::jobs::JobRegistry>,
}

/// policy 段 + 额外目录 + 后台开关 → 执行环境
fn build_env(
    app_config: &AppConfig,
    workdir: &Path,
    baiji_dir: &Path,
    extra_roots: &[PathBuf],
    background_jobs: bool,
) -> baiji_tools::ExecutionEnv {
    let mut env = baiji_tools::ExecutionEnv::new(workdir)
        .with_index_dir(baiji_dir.join("index"))
        .with_ctx_store(crate::projects::context_dir(baiji_dir, workdir))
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
pub(crate) async fn assemble(
    app_config: &AppConfig,
    model: &ModelSetup,
    baiji_dir: &Path,
    approver: Arc<dyn baiji_agent::Approver>,
    shared: &crate::SharedResources,
    cancel: &tokio_util::sync::CancellationToken,
    opts: AssembleOptions,
) -> Result<Assembled> {
    // ---- 续会话先确认会话文件在 ----
    // 放在最前面：缺了就立刻失败，不白白装配工具、启动 MCP 服务（serve 的 -32004 路径）；
    // 给出可识别的错误，不落到 load 的泛化报错
    let sessions_dir = baiji_dir.join("sessions");
    anyhow::ensure!(!cancel.is_cancelled(), "preparation cancelled");
    check_session(&sessions_dir, &opts)?;

    // ---- 执行环境与工具 ----
    let workdir: &Path = &opts.workdir;
    let lsp = crate::lsp::Manager::new(workdir, app_config.lsp.clone())?;
    let mut env = build_env(
        app_config,
        workdir,
        baiji_dir,
        &opts.extra_roots,
        opts.background_jobs,
    );
    // 外部 coding agent 工具共用同一执行环境（env 随后移入 builtin_tools）
    env.lsp = Some(lsp.clone());
    let agent_env = Arc::new(env.clone());

    let mut tools = ToolRegistry::new();
    if lsp.enabled() {
        tools.register(Arc::new(crate::lsp::LspTool(
            lsp.clone(),
            agent_env.clone(),
        )));
    }
    // 注册表同 bash(生产)/jobs(消费) 共享，TUI 的 /tasks、/kill 也用它
    let (builtin, job_registry) =
        baiji_tools::builtin_tools_with_search_cache(env, shared.search.clone());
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
    tools.register(Arc::new(
        baiji_harness::RecallTool::new(
            baiji_dir.join("sessions"),
            Some(memory_project.clone()),
            session_cursor.clone(),
        )
        .project_scoped(),
    ));

    // Keep one tool registered, even for an empty initial inventory. Its
    // dynamic availability and the harness prompt share the same registry.
    let skills = baiji_harness::skills::Registry::new(
        crate::skills::discover(baiji_dir, workdir),
        app_config.skills.enabled,
        &app_config.skills.disabled,
    );
    tools.register(Arc::new(baiji_harness::SkillTool::managed(skills.clone())));

    // 计划模式不暴露 MCP 工具，也不启动其进程。其他入口只使用用户批准过的快照。
    let mut servers = Vec::new();
    if !opts.plan {
        let discovery = crate::project::register_mcp(baiji_dir, workdir, &mut tools);
        let mcp = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("preparation cancelled"),
            result = discovery => result,
        };
        match mcp {
            Ok(registered) => servers = registered,
            Err(err) => {
                warn!("MCP discovery skipped: {err}");
                eprintln!("MCP: {err}");
            }
        }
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
    // ---- 遥测（BAIJI_TELEMETRY=file 时落盘 JSONL，默认 Noop）----
    let telemetry: Arc<dyn Telemetry> = match std::env::var("BAIJI_TELEMETRY").as_deref() {
        Ok("file") | Ok("jsonl") => {
            match baiji_telemetry::JsonlTelemetry::create_in(&baiji_dir.join("traces")) {
                Ok((t, trace_file)) => {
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

    // 在装配 task 之前确定父子运行时共用的执行配置。
    let ctx_store_dir = agent_env
        .ctx_store()
        .expect("build_env sets the context store")
        .to_path_buf();
    let usage = Arc::new(crate::usage::Ledger::new(
        baiji_dir,
        memory_project.clone(),
        session_cursor.clone(),
        app_config.usage.clone(),
    ));
    let runtime = AgentRuntime::new(model.provider.clone())
        .with_read_deduplication(app_config.policy.compression_enabled)
        .with_subscription_read_window(app_config.compaction.enabled)
        .with_draft_thinking(app_config.policy.draft_thinking)
        .with_adaptive_thinking(app_config.policy.adaptive_thinking)
        .with_model_timeouts(
            std::time::Duration::from_secs(app_config.policy.model_idle_timeout_secs.into()),
            std::time::Duration::from_secs(app_config.policy.model_response_timeout_secs.into()),
        )
        .with_usage_sink(usage.clone())
        .with_telemetry(telemetry.clone())
        .with_retry(
            app_config.retry.max_retries,
            app_config.retry.base_delay_ms,
            app_config.retry.max_delay_ms,
        )
        .with_spill({
            let dir = ctx_store_dir.clone();
            Arc::new(move |content: &str| baiji_context::spill_to_store(&dir, content))
        });
    runtime.set_model(
        model.provider.clone(),
        model.provider_config.clone(),
        model.limits,
    );
    tools.register(Arc::new(
        baiji_agent::SubagentTool::from_runtime(&runtime, sub_tools)
            .with_slots(shared.subagent_slots.clone())
            .with_shared_token_limit(app_config.policy.max_subagent_tokens)
            .with_max_turns(20)
            .with_roles(subagent_registry.clone()),
    ));
    info!("subagent task tool registered (read-only tools, max 20 turns, roles dispatchable)");

    // ---- 插件 ----
    let mut hooks = HookRegistry::new();
    let applied = baiji_extensions::PluginManager::new()
        .with_plugin(baiji_extensions::ClockPlugin)
        .with_plugin(baiji_extensions::SafetyPlugin::new(workdir))
        .apply_with_info(&mut tools, &mut hooks)?;
    // 内置工具和插件优先。斜杠命令从最终注册表生成，不能使用被跳过的配置。
    baiji_tools::register_external_agents(
        &mut tools,
        &agent_env,
        app_config.external_agents.as_deref().unwrap_or_default(),
    );
    info!(
        "tools: {} ({}) · plugins: {}",
        tools.len(),
        tools.names().join(", "),
        applied
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

    // ---- 用户命令钩子（config `hooks` 段；BAIJI_HOOKS=off 总闸已在配置层处理） ----
    if !app_config.hooks.is_empty() {
        hooks.register(std::sync::Arc::new(
            baiji_extensions::CommandHooks::from_config(app_config.hooks.clone())
                .with_workdir(workdir),
        ));
        info!(
            "registered {} user command hook(s) (exit 2 on tool_call blocks; BAIJI_HOOKS=off disables)",
            app_config.hooks.count()
        );
    }

    // ---- Runtime + Harness ----
    let limits = model.limits;
    let mut runtime_builder = runtime.with_tools(tools).with_hooks(hooks);
    // 原配置和模型上限分别保留，换到更大模型时可以恢复用户设置。
    let requested_max_tokens = app_config.max_tokens.unwrap_or(8192).max(1);
    runtime_builder = runtime_builder.with_limits(app_config.max_turns, requested_max_tokens);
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
    if runtime_builder.max_tokens() < requested_max_tokens {
        warn!(
            "max_tokens clamped to model limit {}",
            runtime_builder.max_tokens()
        );
    }
    // Keep an approver for verification even when regular tools need no confirmation.
    {
        // 不可逆 bash 命令（git reset --hard / curl|sh …）无视 AllowAll 必弹并展示原因；
        // 只读检查命令（路径都在白名单内）免弹窗——headless 未加 --yes 时也能跑
        let mut gate = baiji_agent::ConfirmationGate::new(
            app_config.policy.require_confirmation_tools.clone(),
            approver,
        )
        .with_individual_actions(baiji_extensions::individual_git_actions)
        .with_command_class(baiji_extensions::command_class)
        .with_mandatory_escalation(
            "bash",
            baiji_extensions::irreversible_escalation(workdir.to_path_buf()),
        );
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
    let effective_max_tokens = runtime_builder.max_tokens();
    let runtime = Arc::new(runtime_builder);

    anyhow::ensure!(!cancel.is_cancelled(), "preparation cancelled");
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
    if app_config.compaction.enabled && app_config.compaction.max_estimated_tokens.is_none() {
        harness.set_auto_compaction(
            limits.context_length,
            app_config.compaction.keep_recent_turns,
        );
    } else {
        harness.set_compaction_policy(
            app_config.compaction_policy(limits.context_length, effective_max_tokens),
        );
        harness.set_context_window(limits.context_length);
    }

    // 历史 tool result stub 化与 expand 工具共用同一 ctx store
    harness.set_ctx_store(ctx_store_dir);

    // 任务清单（与已注册的 TodoTool 共享存储）
    harness.set_todos(todo_store);
    let journal = agent_env.change_history();
    harness.set_change_revision(move || journal.task_revision());
    harness.set_session_cursor(session_cursor);

    // 子代理角色（与已注册的 task 工具共享注册表：分发 + 系统提示段）
    harness.set_subagents(subagent_registry);

    // spec 驱动模式的规格文件目录（项目内 .baiji/specs）
    harness.set_spec_dir(workdir.join(".baiji/specs"));
    // 系统提示的 {{cwd}} 取这次运行的工作目录（serve 常驻进程的当前目录是 Host 的，不能用）
    harness
        .session()
        .meta
        .check_project(Some(&memory_project))?;
    harness.set_workdir(workdir);

    // LLM 压缩摘要（可选）
    if app_config.llm_compaction.unwrap_or(false) {
        info!("LLM compaction enabled");
        harness.set_llm_compaction(true);
    }

    // 跨会话记忆注入系统提示
    harness.set_memory(memory_store, memory_project);

    harness.set_skill_registry(skills.clone());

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
        lsp,
        access: crate::project::ProjectAccess {
            usage,
            skills,
            plugins: applied,
            hooks: app_config.hooks.count(),
            home: baiji_dir.to_owned(),
            workdir: workdir.to_owned(),
            readonly: app_config.policy.auto_approve_readonly,
            prefixes: app_config.policy.trusted_commands.len(),
            roots: agent_env.allowed_roots.len(),
            extra_roots: opts.extra_roots,
            allowed_roots: agent_env.allowed_roots.clone(),
            skipped_for_plan: opts.plan,
            servers,
        },
        changes: agent_env.change_history(),
        harness,
        job_registry,
    })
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
            &crate::SharedResources::default(),
            &CancellationToken::new(),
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

    #[tokio::test]
    async fn skills_reload_from_empty_and_reset_on_new_session() {
        use crate::skills::{Error, Status};
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let built = assemble_in(home.path(), work.path(), None).await.unwrap();
        let session = crate::SessionManager::from(built.harness).with_project_access(built.access);
        let tool = session.runtime.tools().get("skill").unwrap();
        assert!(!tool.available());
        let before = session.extensions().unwrap();
        assert!(
            before
                .plugins
                .iter()
                .any(|p| p.id == "clock" && p.tools == ["now"])
        );
        assert!(
            before
                .plugins
                .iter()
                .any(|p| p.id == "safety" && p.hooks == 1)
        );
        let dir = work.path().join(".baiji/skills/example");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "new instructions").unwrap();
        let cfg = work.path().join(".baiji/config.json");
        std::fs::write(&cfg, r#"{"skills":{"disabled":["example"]}}"#).unwrap();
        let data = session.reload_skills().await.unwrap();
        assert_ne!(data.items[0].status, Status::Active);
        assert!(!tool.available());
        assert_eq!(
            session.set_skill_enabled("example", true).unwrap_err(),
            Error::ConfiguredOff
        );
        std::fs::write(&cfg, "{}").unwrap();
        let data = session.reload_skills().await.unwrap();
        if !data.enabled {
            return;
        } // Respect an explicit BAIJI_SKILLS=off in the test environment.
        assert!(tool.available());
        assert!(
            tool.execute(serde_json::json!({"name":"example"}))
                .await
                .unwrap()
                .content
                .contains("new instructions")
        );
        std::fs::write(&cfg, "{").unwrap();
        assert_eq!(session.reload_skills().await.unwrap_err(), Error::Config);
        assert!(tool.available());
        {
            let _active = session.harness.lock().await;
            assert_eq!(
                session.set_skill_enabled("example", false).unwrap_err(),
                Error::Busy
            );
            assert_eq!(session.reload_skills().await.unwrap_err(), Error::Busy);
        }
        session.set_skill_enabled("example", false).unwrap();
        assert!(!tool.available());
        assert_eq!(session.extensions().unwrap().skills.calls.len(), 1);
        session.new_session().await.unwrap();
        assert!(tool.available());
        assert!(session.extensions().unwrap().skills.calls.is_empty());
    }

    #[test]
    fn context_handles_are_project_scoped_and_stable_when_reopening() {
        let home = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let env = |path: &Path| build_env(&template_config(), path, home.path(), &[], false);
        let key = env(a.path()).spill("project A result").unwrap();
        assert_eq!(env(a.path()).retrieve(&key).unwrap(), "project A result");
        assert!(env(b.path()).retrieve(&key).is_err());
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

        // 新会话同样不能启动未经授权的项目进程。
        assemble_in(home.path(), work.path(), None).await.unwrap();
        assert!(!marker.exists());
        baiji_extensions::mcp::ProjectMcp::read(work.path())
            .unwrap()
            .unwrap()
            .trust(home.path())
            .unwrap();
        assemble(
            &template_config(),
            &stub_model(),
            home.path(),
            Arc::new(baiji_agent::AutoApprover),
            &crate::SharedResources::default(),
            &CancellationToken::new(),
            AssembleOptions {
                workdir: work.path().to_path_buf(),
                extra_roots: vec![],
                session: None,
                plan: true,
                background_jobs: false,
            },
        )
        .await
        .unwrap();
        assert!(!marker.exists(), "plan mode started MCP");
        // 已授权时，续不存在的会话仍需在装配前失败。
        assert!(
            assemble_in(home.path(), work.path(), Some("missing_1".into()))
                .await
                .is_err()
        );
        assert!(!marker.exists());
        // 对照：授权的普通新会话确实会启动探针。
        assemble_in(home.path(), work.path(), None).await.unwrap();
        assert!(
            marker.exists(),
            "the probe must start when assembly proceeds"
        );
    }
}
