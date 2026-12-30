//! 离线诊断。入口在日志初始化之前，不创建模板、会话、跟踪文件或信任记录。
//! 输出只使用固定说明和枚举值，即使配置损坏也不序列化用户的原文和异常链。
use baiji_app::project::{McpStatus, mcp_status};
use baiji_app::{AppConfig, config::SetupIssue};
use serde_json::json;
use std::{path::Path, process::ExitCode};

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Ok,
    Warn,
    Error,
}
impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warning",
            Self::Error => "error",
        }
    }
}
struct Check {
    name: &'static str,
    level: Level,
    code: &'static str,
    message: &'static str,
}

#[derive(Default)]
struct Report(Vec<Check>);

impl Report {
    fn add(&mut self, name: &'static str, level: Level, code: &'static str, message: &'static str) {
        self.0.push(Check {
            name,
            level,
            code,
            message,
        });
    }
    fn ready(&self) -> bool {
        self.0.iter().all(|item| item.level != Level::Error)
    }
    fn config(&mut self, home: &Path, work: &Path) {
        let path = home.join("config.json");
        let project = work.join(".baiji/config.json");
        if matches!(path.try_exists(), Ok(false)) {
            self.add(
                "config",
                Level::Error,
                "config_missing",
                "缺少全局配置，请在终端运行 baiji init 或配置 ~/.baiji/config.json",
            );
            return;
        }
        let Ok((mut config, warnings)) = AppConfig::inspect(&path, &project) else {
            self.add(
                "config",
                Level::Error,
                "config_invalid",
                "无法读取或解析配置，请检查全局和项目配置的权限、JSON 和字段类型",
            );
            return;
        };
        if warnings > 0 {
            self.add(
                "config",
                Level::Warn,
                "fields_ignored",
                "存在未知字段或项目级不允许覆盖的设置，已忽略",
            );
        } else {
            self.add("config", Level::Ok, "config_loaded", "配置解析成功");
        }
        if config.project_config_applied {
            self.add(
                "project",
                Level::Ok,
                "project_loaded",
                "已读取项目配置并应用允许覆盖的字段",
            );
        } else {
            self.add("project", Level::Ok, "global_only", "使用全局配置");
        }
        let (level, code, message) = match config.check_provider(&|name| std::env::var(name).ok()) {
            Err(SetupIssue::UnresolvedKey) => (
                Level::Error,
                "key_unresolved",
                "API Key 环境变量未展开，请检查当前进程的环境或运行 baiji init",
            ),
            Err(SetupIssue::MissingKey(_)) => (
                Level::Error,
                "key_missing",
                "未找到 API Key，请检查厂商环境变量或运行 baiji init",
            ),
            Err(SetupIssue::InvalidProvider(_)) => (
                Level::Error,
                "provider_invalid",
                "请检查厂商、协议、端点或凭证配置",
            ),
            Err(SetupIssue::ModelRequired) => (
                Level::Error,
                "model_required",
                "该厂商不支持自动发现，请设置 model",
            ),
            Err(SetupIssue::InvalidBaseUrl) => (
                Level::Error,
                "base_url_invalid",
                "模型服务地址应为有效的 HTTP 或 HTTPS 地址",
            ),
            Ok(route) if route.vendor.subscription() => match baiji_ai::chatgpt::check_login() {
                Ok(()) => (
                    Level::Ok,
                    "chatgpt_login",
                    "已检测到 Codex 的 ChatGPT 登录，未请求模型",
                ),
                Err(_) => (
                    Level::Error,
                    "chatgpt_login_required",
                    "请安装 Codex CLI，执行 codex login 并选择 ChatGPT",
                ),
            },
            Ok(_) if config.configured_model().is_none() => (
                Level::Ok,
                "model_auto",
                "已找到凭证，启动时需要联网发现模型",
            ),
            Ok(_) => (Level::Ok, "model_configured", "已找到凭证和模型配置"),
        };
        self.add("provider", level, code, message);
        if config.max_turns == 0 {
            self.add(
                "budget",
                Level::Error,
                "turn_budget_zero",
                "max_turns 为零，模型无法开始第一轮",
            );
        } else if config.policy.auto_continue && config.policy.auto_continue_max_turns == 0 {
            self.add(
                "budget",
                Level::Warn,
                "continuation_budget_zero",
                "已开启自动接力，但接力预算为零",
            );
        } else {
            self.add("budget", Level::Ok, "budget_available", "有可用的对话轮次");
        }
    }

    fn inspect(home: &Path, work: &Path) -> Self {
        let mut report = Self::default();
        report.config(home, work);
        let (level, code, message) = match mcp_status(home, work) {
            Ok(McpStatus::Absent) => (Level::Ok, "mcp_absent", "项目未配置 MCP"),
            Ok(McpStatus::Trusted) => (Level::Ok, "mcp_trusted", "MCP 配置与本地信任记录匹配"),
            Ok(McpStatus::Untrusted) => (
                Level::Warn,
                "mcp_untrusted",
                "当前 MCP 配置未经信任，启动时会跳过",
            ),
            Err(_) => (
                Level::Warn,
                "mcp_invalid",
                "无法读取 MCP 配置或信任记录，或配置格式无效",
            ),
        };
        report.add("mcp", level, code, message);
        let sessions = home.join("sessions");
        match sessions.try_exists() {
            Ok(false) => report.add(
                "sessions",
                Level::Ok,
                "sessions_absent",
                "尚无会话目录，首次运行时创建",
            ),
            Ok(true) if std::fs::read_dir(sessions).is_ok() => {
                report.add("sessions", Level::Ok, "sessions_readable", "会话目录可读取")
            }
            _ => report.add(
                "sessions",
                Level::Error,
                "sessions_unavailable",
                "会话目录不可用，请检查目录类型和访问权限",
            ),
        }
        let logs = home.join("logs");
        if logs.exists() && !logs.is_dir() {
            report.add(
                "logs",
                Level::Warn,
                "logs_unavailable",
                "日志目录位置已被文件占用，本次运行将跳过文件日志",
            );
        }
        let (level, code, message) = match std::env::var("BAIJI_TELEMETRY").as_deref() {
            Ok("file" | "jsonl")
                if home.join("traces").exists() && !home.join("traces").is_dir() =>
            {
                (Level::Warn, "trace_unavailable", "追踪目录位置已被文件占用")
            }
            Ok("file" | "jsonl") => (Level::Ok, "trace_enabled", "已配置 JSONL 追踪"),
            _ => (Level::Ok, "trace_disabled", "文件追踪未启用"),
        };
        report.add("telemetry", level, code, message);
        report
    }

    fn json(&self) -> serde_json::Value {
        let checks:Vec<_>=self.0.iter().map(|item|json!({
            "name":item.name,"status":item.level.label(),"code":item.code,"message":item.message
        })).collect();
        json!({"version":env!("CARGO_PKG_VERSION"),"ready":self.ready(),"checks":checks})
    }
}

pub fn run(home: &Path, work: &Path, as_json: bool) -> ExitCode {
    let report = Report::inspect(home, work);
    if as_json {
        println!("{}", report.json());
    } else {
        println!(
            "baiji {} 本地诊断（不联网，不验证凭证有效性和目录写权限）",
            env!("CARGO_PKG_VERSION")
        );
        for item in &report.0 {
            println!("[{}] {}  {}", item.level.label(), item.name, item.message);
        }
    }
    if report.ready() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
