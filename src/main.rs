//! baiji — 终端 AI Agent 客户端（composition root）
//!
//! 入口只做三件事：CLI 解析 / 日志 / 配置加载，选择确认策略（审批人），
//! 然后分发到 TUI 或 headless 一次性执行。模型解析与整套运行时装配
//! （执行环境、工具、插件、AgentRuntime、AgentHarness）都在 `baiji-app`，
//! 由 TUI、`baiji -e` 与常驻的 `baiji serve` 三种入口共用。
//!
//! CLI：
//! - `baiji`                 交互式 TUI
//! - `baiji -e "<msg>"`      headless 执行（`--yes` 自动放行确认、`--session <id>` 续会话）
//! - `baiji --sessions`      列出会话
//! - `baiji serve`           给桌面程序调用的常驻模式（标准输入输出，按行 JSON）
//! - `baiji -V|--version`    打印版本

mod cli;
use baiji_app::{AgentService, AppConfig, AssembleOptions};
mod doctor;
mod headless;
mod serve;

use anyhow::{Context, Result};
use std::process::ExitCode;
use std::sync::Arc;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<ExitCode> {
    let options = cli::parse(&std::env::args().skip(1).collect::<Vec<_>>());
    if options.help {
        print!("{}", cli::USAGE);
        return Ok(ExitCode::SUCCESS);
    }
    if options.version {
        println!("baiji {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }

    let baiji_dir = dirs::home_dir()
        .context("无法获取用户主目录")?
        .join(".baiji");
    if let Some(json) = options.doctor {
        return Ok(doctor::run(&baiji_dir, &std::env::current_dir()?, json));
    }
    if options.trust_mcp {
        let workdir = std::env::current_dir()?;
        baiji_app::project::trust_mcp(&baiji_dir, &workdir)?;
        println!("已信任当前配置 {}", workdir.join("mcporter.json").display());
        return Ok(ExitCode::SUCCESS);
    }
    if options.list_sessions {
        headless::print_sessions(&AgentService::new(baiji_dir))?;
        return Ok(ExitCode::SUCCESS);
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

    let service = AgentService::new(baiji_dir);

    // ---- 配置与 Provider ----
    let (app_config, revision) = match AppConfig::load_for_editing() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("配置加载失败: {e:#}");
            let path = AppConfig::default_path()?;
            eprintln!("\n请编辑 {} 后重新启动。", path.display());
            return Err(e);
        }
    };

    let workdir = std::env::current_dir().context("无法获取当前目录")?;

    // ---- HITL 确认策略（按模式选择）----
    // - TUI：配置了名单 → InteractiveApprover 弹框
    // - headless --yes：AutoApprover 自动放行
    // - headless（默认）：DenyAllApprover 拒绝（无人值守安全默认）
    let mut confirm_rx: Option<tokio::sync::mpsc::UnboundedReceiver<baiji_tui::ConfirmDialog>> =
        None;
    let approver: Arc<dyn baiji_agent::Approver> =
        if app_config.policy.require_confirmation_tools.is_empty() {
            Arc::new(baiji_agent::AutoApprover)
        } else if options.exec.is_some() {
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

    let assembled = service
        .prepare(
            &app_config,
            approver,
            AssembleOptions {
                workdir,
                extra_roots: vec![],
                // TUI 一直忽略 --session：只有 headless 才续会话
                session: options.session.clone().filter(|_| options.exec.is_some()),
                plan: options.plan,
                background_jobs: true,
            },
            false,
        )
        .await?;
    let session = assembled.session.with_model_revision(revision);

    // ---- headless 一次性执行 ----
    if let Some(input) = options.exec.clone() {
        // Ctrl-C：第一次优雅取消（杀掉正在跑的命令、落盘已完成的轮次），第二次强退
        let cancel = tokio_util::sync::CancellationToken::new();
        let on_signal = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                on_signal.cancel();
                if tokio::signal::ctrl_c().await.is_ok() {
                    std::process::exit(130);
                }
            }
        });

        let outcome = if options.continue_until_done {
            info!(
                "headless auto-continue enabled (cap {} turns)",
                app_config.policy.auto_continue_max_turns
            );
            headless::run_auto(
                &session,
                &input,
                false,
                cancel,
                app_config.policy.auto_continue_max_turns,
            )
            .await?
        } else {
            headless::run_once(&session, &input, false, cancel).await?
        };
        info!("headless run completed (exit code {})", outcome.exit_code());
        // 返回退出码，保证工具注册表、后台任务和日志守卫都按正常作用域析构。
        return Ok(ExitCode::from(outcome.exit_code() as u8));
    }

    // ---- TUI ----
    let theme = baiji_tui::Theme::parse(
        &app_config
            .ui
            .as_ref()
            .map(|u| u.theme.clone())
            .unwrap_or_else(|| "dark".to_string()),
    );
    let ui_lang = app_config
        .ui
        .as_ref()
        .map(|u| u.language.clone())
        .and_then(|l| baiji_tui::Lang::parse(&l))
        .unwrap_or_default();
    let config_path = AppConfig::default_path()?;

    let settings_summary = app_config.startup_summary();
    let auto_continue = baiji_tui::AutoContinueConfig {
        enabled: app_config.policy.auto_continue,
        max_turns: app_config.policy.auto_continue_max_turns,
    };
    if app_config.policy.auto_continue {
        info!(
            "auto-continue enabled (cap {} turns; Esc stops the chain)",
            app_config.policy.auto_continue_max_turns
        );
    }
    if let Err(e) = baiji_tui::run_session(
        session,
        theme,
        confirm_rx,
        config_path,
        assembled.settings,
        settings_summary,
        auto_continue,
        Some(assembled.jobs),
        ui_lang,
    )
    .await
    {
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
