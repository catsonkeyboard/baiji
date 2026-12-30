//! baiji — 终端 AI Agent 客户端（composition root）
//!
//! 入口只做三件事：CLI 解析 / 日志 / 配置加载，选择确认策略（审批人），
//! 然后分发到 TUI 或 headless 一次性执行。模型解析与整套运行时装配
//! （执行环境、工具、插件、AgentRuntime、AgentHarness）都在 `baiji-app`，
//! 由 TUI、`baiji -e` 与常驻的 `baiji serve` 三种入口共用。
//!
//! CLI：
//! - `baiji`                 交互式 TUI
//! - `baiji init`            独立运行配置向导
//! - `baiji -e "<msg>"`      headless 执行（`--yes` 自动放行确认、`--session <id>` 续会话）
//! - `baiji --sessions`      列出会话
//! - `baiji serve`           给桌面程序调用的常驻模式（标准输入输出，按行 JSON）
//! - `baiji -V|--version`    打印版本

mod cli;
use baiji_app::{AgentService, AppConfig, AssembleOptions};
mod doctor;
mod evaluation;
mod headless;
mod projects;
mod serve;
mod skills;
mod usage;

use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::Arc;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<ExitCode> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let options = match cli::parse(&args) {
        Ok(opts) => opts,
        Err(err) => {
            let (json, stream) = cli::execution_format(&args);
            if json || stream {
                return headless::Output::new(json, stream, false)
                    .finish(Err(anyhow::anyhow!("invalid arguments")));
            }
            eprintln!("baiji: {err}\n使用 baiji --help 查看用法。");
            return Ok(ExitCode::FAILURE);
        }
    };
    let exec = options.exec.is_some();
    let mut output = headless::Output::new(
        exec && options.json,
        options.stream_json,
        options.output.is_some(),
    );
    let result = execute(options, &mut output).await;
    output.finish(result)
}

async fn run_lsp(command: cli::LspCommand, json: bool, root: &std::path::Path) -> Result<ExitCode> {
    use baiji_app::lsp::{Error, Manager};
    let manager = Manager::new(root, AppConfig::global_lsp()?)?;
    match command {
        cli::LspCommand::Status => {
            let rows = manager.statuses();
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                for row in rows {
                    println!(
                        "{} · {} · {} · {}",
                        row.language.name(),
                        row.server,
                        if !row.enabled {
                            "disabled"
                        } else if row.installed {
                            "found"
                        } else {
                            "missing"
                        },
                        if row.automatic { "automatic" } else { "manual" }
                    );
                }
            }
        }
        cli::LspCommand::Query(q) => {
            let reply = tokio::select! {
                _=tokio::signal::ctrl_c()=>Err(Error::Stopped),
                report=manager.query(&q,true)=>report,
            };
            manager.shutdown().await;
            match reply {
                Ok(report) if json => println!("{}", serde_json::to_string_pretty(&report)?),
                Ok(report) => println!("{}", report.render()),
                Err(e) if json => {
                    println!("{}", serde_json::json!({"error":e}));
                    return Ok(ExitCode::FAILURE);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn execute(mut options: cli::CliOptions, output: &mut headless::Output) -> Result<ExitCode> {
    if options.help {
        print!("{}", cli::USAGE);
        return Ok(ExitCode::SUCCESS);
    }
    if options.version {
        println!("baiji {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }

    let base = std::env::current_dir().context("无法获取当前目录")?;
    let workdir = match options.cwd.as_deref() {
        Some(path) => baiji_app::projects::directory(&base, path.as_ref())?,
        None => base,
    };
    let extra_roots = baiji_app::projects::extra_dirs(&workdir, &options.extra_dirs)?;
    if options.cwd.is_some()
        && let Some(path) = &mut options.output
    {
        *path = workdir
            .join(&*path)
            .to_str()
            .context("invalid output file name")?
            .to_owned();
    }
    output.prepare(options.output.as_deref())?;
    if let Some(name) = options.spec_check.take() {
        let runner = baiji_app::verification::Settings::load(&workdir, &Default::default())
            .has_spec_runner();
        match baiji_app::design::check(&workdir, &name) {
            Ok(report) if options.json => {
                let mut summary = serde_json::to_value(&report)?;
                summary["runner_configured"] = runner.into();
                println!("{}", serde_json::to_string_pretty(&summary)?);
            }
            Ok(report) => {
                println!(
                    "{} 项需求 · {} 项任务 · {} 个验收用例",
                    report.coverage.len(),
                    report.tasks,
                    report.cases
                );
                for row in report.coverage {
                    println!("  {} · {} 项任务 · {} 个用例", row.id, row.tasks, row.cases);
                }
                for stage in &report.stages {
                    println!(
                        "  {} · 前置 [{}] · {}",
                        stage.id,
                        stage.depends_on.join(", "),
                        stage.files.join(", ")
                    );
                }
                if !runner {
                    println!("未发现有效的 spec_runner，验收用例暂时无法执行。");
                }
                println!("SHA-256  {}", report.digest);
            }
            Err(e) if e.is::<baiji_app::design::PendingQuestions>() => {
                let questions = &e
                    .downcast_ref::<baiji_app::design::PendingQuestions>()
                    .unwrap()
                    .0;
                if options.json {
                    println!(
                        "{}",
                        serde_json::json!({"status":"needs_clarification","questions":questions})
                    );
                } else {
                    println!(
                        "请先确认以下问题，再用 --session <id> --clarify -e <回答> 更新草稿。"
                    );
                    for (i, question) in questions.iter().enumerate() {
                        println!("  {}. {question}", i + 1);
                    }
                }
                return Ok(ExitCode::from(2));
            }
            Err(e) if options.json => {
                println!("{}", serde_json::json!({"error":e.to_string()}));
                return Ok(ExitCode::FAILURE);
            }
            Err(e) => return Err(e),
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(eval) = options.evaluation.take() {
        return evaluation::run(eval, &workdir);
    }
    if let Some(query) = options.usage.take() {
        return usage::run(&query, options.json, &workdir);
    }
    if let Some(command) = options.projects.take() {
        return projects::run(command, options.json, &workdir);
    }
    if let Some(command) = options.skills.take() {
        return skills::run(command, options.json, &workdir);
    }
    if let Some(command) = options.lsp.take() {
        return run_lsp(command, options.json, &workdir).await;
    }
    if let Some(request) = options.index.take() {
        let home = AppConfig::default_path()?
            .parent()
            .context("missing data directory")?
            .to_owned();
        let root = workdir.clone();
        let report = tokio::task::spawn_blocking(move || {
            baiji_app::knowledge::query(
                &root,
                &home,
                &Default::default(),
                &request,
                &Default::default(),
            )
        })
        .await??;
        let comparison = options
            .migration_baseline
            .as_ref()
            .map(|file| baiji_app::knowledge::compare_migration(&workdir.join(file), &report))
            .transpose()?;
        if options.json {
            let mut data = serde_json::to_value(&report)?;
            if let Some(check) = &comparison {
                data["comparison"] = serde_json::to_value(check)?;
            }
            println!("{}", serde_json::to_string_pretty(&data)?);
        } else {
            println!("{}", report.render());
            if let Some(check) = &comparison {
                println!(
                    "原调用方迁移 {}/{} · {}",
                    check.migrated, check.expected, check.status
                );
                for caller in &check.missing {
                    println!("  待复查  {caller}");
                }
            }
        }
        return Ok(if comparison.is_some_and(|c| !c.passed) {
            ExitCode::from(3)
        } else {
            ExitCode::SUCCESS
        });
    }
    if options.verify_plan {
        let root = workdir.clone();
        let plan = baiji_app::verification::Settings::load(&root, &Default::default())
            .plan(&root, &options.changed)?;
        if options.json {
            let commands=plan.commands.iter().enumerate().map(|(i,command)|serde_json::json!({
                "index":i+1,"command":(!plan.is_custom()).then_some(command),"expects_json":plan.expects_json(i)
            })).collect::<Vec<_>>();
            println!(
                "{}",
                serde_json::json!({"project":plan.project,"custom":plan.is_custom(),"coverage":plan.coverage,"checks":commands})
            );
        } else if plan.commands.is_empty() {
            println!("未找到适用的验证命令。可配置 .baiji/verify.json。");
        } else {
            println!("{} · {} 项检查", plan.project, plan.commands.len());
            for (i, command) in plan.commands.iter().enumerate() {
                let prefix = if plan.expects_json(i) { "[JSON] " } else { "" };
                println!("  {prefix}{command}");
            }
        }
        if let Some(scope) = plan.coverage {
            if !options.json {
                println!(
                    "路径规则覆盖 {}/{} 个文件 · 直接匹配 {} 条 · 下游 {} 条",
                    scope.matched, scope.changed, scope.direct_rules, scope.downstream_rules
                );
            }
            if scope.blocked() {
                return Ok(ExitCode::from(2));
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let continue_task = options
        .exec
        .as_deref()
        .is_some_and(|s| s.trim() == "/continue");
    output.stage = "images";
    let images = if options.images.is_empty() {
        baiji_app::vision::Batch::default()
    } else {
        let root = workdir.clone();
        let paths = std::mem::take(&mut options.images);
        tokio::task::spawn_blocking(move || {
            baiji_app::vision::Batch::default().with_files(
                &root,
                &baiji_app::references::Selection::default(),
                &paths,
            )
        })
        .await??
    };
    output.stage = "references";
    let references = if options.refs || options.preview_refs || options.auto_refs {
        let input = options.exec.as_deref().context("missing -e prompt")?;
        let root = workdir.clone();
        let refs = if options.auto_refs {
            let home = AppConfig::default_path()?
                .parent()
                .context("missing data directory")?
                .to_owned();
            let text = input.to_owned();
            let explicit = options.refs;
            Some(
                tokio::task::spawn_blocking(move || {
                    baiji_app::knowledge::for_task(&root, &home, &text, explicit)
                })
                .await??,
            )
        } else if options.refs || images.is_empty() || baiji_app::references::has_references(input)
        {
            Some(baiji_app::references::prepare(&root, input)?)
        } else {
            None
        };
        if options.preview_refs {
            let mut items = refs
                .as_ref()
                .map_or(&[][..], |r| r.items())
                .iter()
                .map(serde_json::to_value)
                .collect::<serde_json::Result<Vec<_>>>()?;
            for info in images.metadata() {
                let mut value = serde_json::to_value(info)?;
                value["kind"] = serde_json::json!("image");
                items.push(value);
            }
            println!("{}", serde_json::to_string_pretty(&items)?);
            return Ok(ExitCode::SUCCESS);
        }
        let refs = refs.context("missing references")?;
        let omitted: usize = refs.items().iter().map(|item| item.omitted).sum();
        if omitted > 0 {
            eprintln!(
                "Git 引用已过滤或略过 {omitted} 个路径，可使用 --preview-refs 检查实际内容。"
            );
        }
        if refs.items().iter().any(|item| item.truncated) {
            eprintln!("引用已截断，可使用 --preview-refs 检查实际内容。");
        }
        Some(refs)
    } else {
        None
    };

    output.stage = "config";
    let baiji_dir = dirs::home_dir()
        .context("无法获取用户主目录")?
        .join(".baiji");
    if let Some(json) = options.doctor {
        return Ok(doctor::run(&baiji_dir, &workdir, json));
    }
    if options.untrust_mcp {
        if baiji_app::project::untrust_mcp(&baiji_dir, &workdir)? {
            println!("已撤销项目 MCP 信任 {}", workdir.display());
        } else {
            println!("当前项目没有 MCP 信任记录");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if options.trust_mcp {
        baiji_app::project::trust_mcp(&baiji_dir, &workdir)?;
        println!("已信任当前配置 {}", workdir.join("mcporter.json").display());
        return Ok(ExitCode::SUCCESS);
    }
    let service = AgentService::new(baiji_dir.clone());
    if let Some(command) = options.session_command.take() {
        let mut command = command;
        if options.cwd.is_some()
            && let cli::SessionCommand::Export(_, path) = &mut command
        {
            *path = workdir
                .join(&*path)
                .to_str()
                .context("invalid export path")?
                .to_owned();
        }
        headless::manage_session(&service.session_library(&workdir), command)?;
        return Ok(ExitCode::SUCCESS);
    }
    if options.list_sessions {
        headless::print_sessions(&service.session_library(&workdir), &options)?;
        return Ok(ExitCode::SUCCESS);
    }
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    output.stage = "session";
    if !options.serve && (options.resume_latest || options.session.is_some()) {
        let library = service.session_library(&workdir);
        if options.resume_latest {
            options.session = Some(library.latest()?);
        }
        if let Some(id) = &options.session {
            library.check_session(id)?;
        }
        anyhow::ensure!(
            interactive || options.exec.is_some(),
            "请在交互式终端恢复会话，或配合 -e 提供输入。"
        );
    }

    // 交互式配置在日志、工具装配、模型发现和会话创建之前完成。
    if options.init && !interactive {
        eprintln!("baiji init requires an interactive TTY. 请在交互式终端中运行 baiji init。");
        return Ok(ExitCode::FAILURE);
    }
    if interactive && options.exec.is_none() && !options.serve {
        let path = baiji_dir.join("config.json");
        let setup = baiji_app::setup::Setup::open(&path).map_err(|_| {
            anyhow::anyhow!(
                "Cannot read {}. 请检查全局配置的格式和权限，原文件未修改。",
                path.display()
            )
        })?;
        if options.init || setup.needs_setup() {
            let cache = (!options.init).then_some(service.models());
            let Some(lang) = baiji_tui::run_setup(&setup, cache).await? else {
                return Ok(ExitCode::from(130));
            };
            if options.init {
                println!("{}", lang.setup_saved());
                return Ok(ExitCode::SUCCESS);
            }
        }
    }

    // 只读命令无需初始化日志。日志路径不可用时保留配置诊断和 stdout 协议。
    let _log_guards = init_logging(&baiji_dir).unwrap_or_else(|error| {
        eprintln!("警告：无法初始化文件日志，本次运行将跳过文件日志。{error}");
        Vec::new()
    });

    // serve：常驻模式，配置每次运行时现读（不生成模板），标准输出只写协议消息
    if options.serve {
        serve::run(baiji_dir).await?;
        return Ok(ExitCode::SUCCESS);
    }

    // ---- 配置与 Provider ----
    output.stage = "config";
    let (mut app_config, revision) = match AppConfig::load_in(&workdir) {
        Ok(config) => config,
        Err(e) if output.structured() => return Err(e),
        Err(e) => {
            eprintln!("配置加载失败: {e:#}");
            let path = AppConfig::default_path()?;
            eprintln!("\n请编辑 {} 后重新启动。", path.display());
            return Err(e);
        }
    };

    app_config.routing.pin_model = options.model.is_some();
    if !images.is_empty() {
        if let Some(model) = options.model.take() {
            app_config.vision_model = Some(model);
        }
        if !app_config.routing.vision_primary()
            && !app_config
                .vision_model()
                .is_some_and(baiji_app::vision::valid_model)
        {
            return Err(baiji_app::vision::Error::Model.into());
        }
    } else if let Some(model) = options.model.take() {
        app_config.model = Some(model);
    }
    if output.structured() {
        app_config.resolve()?;
    }
    if baiji_ai::find_vendor(&app_config.vendor).is_some_and(|v| v.subscription()) {
        app_config.resolve()?;
        output.stage = "subscription";
        tokio::task::spawn_blocking(baiji_ai::chatgpt::check_login).await??;
        output.stage = "config";
    }

    // ---- HITL 确认策略（按模式选择）----
    // - TUI：配置了名单 → InteractiveApprover 弹框
    // - headless --yes：AutoApprover 自动放行
    // - headless（默认）：DenyAllApprover 拒绝（无人值守安全默认）
    let mut confirm_rx: Option<tokio::sync::mpsc::UnboundedReceiver<baiji_tui::ConfirmDialog>> =
        None;
    let approver: Arc<dyn baiji_agent::Approver> = if options.exec.is_some() {
        if options.yes {
            info!("headless mode: confirmations auto-approved (--yes)");
            Arc::new(baiji_agent::AutoApprover)
        } else {
            info!(
                "headless mode: confirmations DENIED for {} (pass --yes to approve)",
                app_config.policy.require_confirmation_tools.join(", ")
            );
            Arc::new(baiji_agent::DenyAllApprover)
        }
    } else {
        info!(
            "confirmation required for: {}",
            app_config.policy.require_confirmation_tools.join(", ")
        );
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        confirm_rx = Some(rx);
        Arc::new(baiji_tui::InteractiveApprover::new(tx))
    };

    let verification = baiji_app::verification::Settings::load(&workdir, &app_config.policy);
    output.stage = "prepare";
    if options.exec.is_some() {
        // Ctrl-C：第一次优雅取消（杀掉正在跑的命令、落盘已完成的轮次），第二次强退
        let on_signal = output.cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                on_signal.cancel();
                if tokio::signal::ctrl_c().await.is_ok() {
                    std::process::exit(130);
                }
            }
        });
    }
    let assembled = service
        .prepare_cancellable(
            &app_config,
            approver,
            AssembleOptions {
                workdir: workdir.clone(),
                extra_roots,
                session: options.session,
                plan: options.plan,
                background_jobs: true,
            },
            !images.is_empty(),
            &output.cancel,
        )
        .await?;
    if let Err(e) = baiji_app::projects::Store::new(&baiji_dir).remember(&workdir) {
        tracing::warn!("project history unavailable: {e}");
    }
    assembled.session.expose_project_dirs().await;
    let mut session = assembled
        .session
        .with_model_revision(revision)
        .with_verification(verification);

    // ---- headless 一次性执行 ----
    if let Some(input) = options.exec {
        session.set_route(options.route)?;
        output.bind(&session, &assembled.settings, !images.is_empty());
        output.stage = "resume";
        if options.design {
            output.stage = "design";
            let slug = if options.stages {
                session.draft_stages(&input).await?
            } else {
                session.draft_design(&input).await?
            };
            if output.diagnostics() {
                eprintln!("[design] .baiji/specs/{slug}.md");
            }
        }
        if let Some(digest) = options.approve_spec.as_deref() {
            output.stage = "spec_approval";
            session.approve_design(digest).await?;
        }
        let resuming_draft = continue_task && session.workflow_snapshot().structured_draft();
        let input = if options.clarify {
            output.stage = "design";
            session.clarify_spec(&input).await?
        } else if continue_task {
            session.continue_task().await?.to_owned()
        } else {
            input
        };
        let (input, images) = images.attach(input);
        let request = baiji_app::RunRequest {
            images,
            references,
            ..baiji_app::RunRequest::text(input)
        };
        if (options.verify || options.continue_until_done || output.structured())
            && let Some(history) = session.change_history()
        {
            history.begin_task();
        }
        let result = headless::execute(
            &session,
            request,
            output,
            options.continue_until_done,
            options.verify,
            app_config.policy.auto_continue_max_turns,
        )
        .await;
        if let Some(manager) = session.lsp() {
            manager.shutdown().await;
        }
        output.collect(&session);
        output.exit = result?;
        if (options.design || options.clarify || resuming_draft) && output.exit == 0 {
            output.stage = "design";
            let review = match session.review_spec().await {
                Ok(review) => review,
                Err(err) if err.is::<baiji_app::design::PendingQuestions>() => {
                    if output.diagnostics() {
                        eprintln!("草稿仍有待确认的问题。使用 baiji spec check <规格名> 查看。");
                    }
                    output.exit = 2;
                    return Ok(ExitCode::from(2));
                }
                Err(err) => return Err(err),
            };
            if output.diagnostics() {
                eprintln!(
                    "[design] {} requirements · {} steps · {} cases · SHA-256 {}",
                    review.coverage.len(),
                    review.tasks,
                    review.cases,
                    review.digest
                );
            }
        }
        info!("headless run completed (exit code {})", output.exit);
        return Ok(ExitCode::from(output.exit as u8));
    }

    // ---- TUI ----
    let opened = baiji_app::projects::Opened {
        prepared: baiji_app::PreparedSession {
            session: session.with_active_config(&app_config),
            ..assembled
        },
        config: app_config,
    };
    if let Err(e) = baiji_tui::run_workspace(Arc::new(service), opened, confirm_rx).await {
        error!("TUI error: {e}");
        return Err(e);
    }
    info!("baiji exited normally");
    Ok(ExitCode::SUCCESS)
}

/// 日志：写入 `~/.baiji/logs/`（info.log + error.log），不落终端（stdout 归答案流）。
///
/// 返回的 guard 必须存活到进程结束：non_blocking 的后台写线程随 guard 析构而停止，
/// 提前丢弃会让之后的日志全部丢失。
/// 不写到当前目录：那会在用户项目里留下 logs/，还会被 agent 自己的 grep/find 扫到。
fn init_logging(
    baiji_dir: &std::path::Path,
) -> Result<Vec<tracing_appender::non_blocking::WorkerGuard>> {
    use tracing_appender::rolling::{RollingFileAppender, Rotation};
    let log_dir = baiji_dir.join("logs");
    let daily = |prefix: &str| {
        RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix(prefix)
            .build(&log_dir)
            .with_context(|| format!("请检查目录 {}", log_dir.display()))
    };
    let info_appender = daily("info.log")?;
    let error_appender = daily("error.log")?;
    let (info_nb, info_guard) = tracing_appender::non_blocking(info_appender);
    let (error_nb, error_guard) = tracing_appender::non_blocking(error_appender);

    use tracing_subscriber::fmt::writer::MakeWriterExt;
    let info_writer = info_nb.with_max_level(tracing::Level::INFO);
    let error_writer = error_nb.with_max_level(tracing::Level::ERROR);

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(false)
        .with_writer(info_writer.and(error_writer))
        .try_init()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(vec![info_guard, error_guard])
}
