//! 显式选择的智谱 Coding 验收，见 docs/live-integration.md。不会从项目配置读取凭证或网关。
#![cfg(unix)] // 依赖 HOME 隔离，避免在不支持该覆盖的系统上碰到真实用户目录。

use anyhow::{Context, Result, ensure};
use baiji_ai::{Protocol, Role, ToolStatus};
use baiji_app::AppConfig;
use baiji_harness::JsonlStore;
use serde_json::json;
use std::fs;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use tokio::process::Command;

struct LiveCli {
    home: TempDir,
    work: TempDir,
    key: String,
    store: JsonlStore,
}

impl LiveCli {
    fn new() -> Result<Self> {
        ensure!(
            std::env::var("BAIJI_LIVE_GLM").as_deref() == Ok("1"),
            "set BAIJI_LIVE_GLM=1 to enable real GLM requests"
        );
        let home = tempfile::tempdir()?;
        let work = tempfile::tempdir()?;
        let (settings, _) = AppConfig::inspect(
            &AppConfig::default_path()?,
            &work.path().join(".baiji/config.json"),
        )
        .ok()
        .context("cannot read global baiji settings")?;
        ensure!(
            settings.endpoint.as_deref() == Some("coding")
                && settings.base_url.is_none()
                && settings.protocol.is_none()
                && settings.configured_model().is_some(),
            "live tests require a pinned GLM model and the built-in Coding endpoint"
        );
        let route = settings.resolve().ok().context("cannot resolve provider")?;
        ensure!(
            route.vendor.id == "glm" && route.config.protocol == Protocol::OpenAIChat,
            "expected the GLM Coding chat provider"
        );

        // 仅传入白名单字段。临时配置只保存变量引用，子进程不继承其他密钥和代理设置。
        let root = home.path().join(".baiji");
        fs::create_dir(&root)?;
        let config = json!({
            "vendor": "glm", "endpoint": "coding", "model": route.config.model,
            "api_key": "$ZHIPU_API_KEY", "max_tokens": 1024, "max_turns": 3,
            "retry": {"max_retries": 0}, "external_agents": [],
            "policy": {
                "auto_approve_readonly": false,
                "require_confirmation_tools": ["bash", "write", "edit", "task"]
            }
        });
        fs::write(root.join("config.json"), config.to_string())?;
        Ok(Self {
            home,
            work,
            key: route.config.api_key,
            store: JsonlStore::new(root.join("sessions")),
        })
    }

    async fn run(&self, args: &[&str], exit: i32) -> Result<String> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_baiji"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("ZHIPU_API_KEY", &self.key)
            .env("BAIJI_HOOKS", "off")
            .env("BAIJI_SKILLS", "off")
            .env("BAIJI_AGENTS_MD", "off")
            .env("BAIJI_WEB", "off")
            .current_dir(self.work.path())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .args(args);
        let output = tokio::time::timeout(Duration::from_secs(90), cmd.output()).await??;
        // 失败信息只保留退出状态，不转发 API 错误体、模型正文或命令环境。
        ensure!(
            output.status.code() == Some(exit),
            "unexpected {}",
            output.status
        );
        let stdout = String::from_utf8(output.stdout)
            .ok()
            .context("invalid UTF-8")?;
        ensure!(!stdout.contains(&self.key));
        ensure!(!String::from_utf8_lossy(&output.stderr).contains(&self.key));
        for dir in ["sessions", "logs"] {
            for file in fs::read_dir(self.home.path().join(".baiji").join(dir))? {
                let file = file?;
                if file.file_type()?.is_file() {
                    ensure!(!fs::read_to_string(file.path())?.contains(&self.key));
                }
            }
        }
        Ok(stdout)
    }

    fn session_id(&self) -> Result<String> {
        let mut sessions = self.store.list()?;
        ensure!(sessions.len() == 1, "expected one session");
        Ok(sessions.remove(0).id)
    }
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn read_and_resume_across_processes() -> Result<()> {
    let cli = LiveCli::new()?;
    let ticket = cli.work.path().join("ticket.txt");
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    fs::write(&ticket, &marker)?;
    let read = "只调用一次 read 工具读取当前项目的 ticket.txt，不使用其他工具，最后只输出文件中的完整编号。";
    let first = cli.run(&["--plan", "-e", read], 0).await?;
    ensure!(first.contains(&marker), "missing ticket in first answer");
    let id = cli.session_id()?;
    let history = cli.store.load(&id)?.messages;
    let calls: Vec<_> = history
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect();
    let results: Vec<_> = history
        .iter()
        .flat_map(|m| m.tool_results.iter().flatten())
        .collect();
    ensure!(calls.len() == 1 && calls[0].name == "read");
    ensure!(results.len() == 1 && results[0].tool_call_id == calls[0].id);
    ensure!(results[0].status == Some(ToolStatus::Success) && results[0].content.contains(&marker));

    // 改掉原文件，验证答案来自恢复的会话，同时核对第二次执行没有再调用工具。
    fs::write(ticket, "changed")?;
    let second = cli
        .run(
            &[
                "--plan",
                "--session",
                &id,
                "-e",
                "请直接复述上次回答中的原始编号。不要使用工具，别输出其他文字。",
            ],
            0,
        )
        .await?;
    ensure!(second.contains(&marker), "missing ticket after resume");
    ensure!(cli.session_id()? == id);
    let resumed = cli.store.load(&id)?.messages;
    ensure!(resumed.len() == history.len() + 2);
    let tail = &resumed[history.len()..];
    ensure!(tail[0].role == Role::User && tail[1].role == Role::Assistant);
    ensure!(tail[1].tool_calls.is_none() && tail[1].content.contains(&marker));
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn headless_write_requires_approval() -> Result<()> {
    let cli = LiveCli::new()?;
    let write = "在当前目录用 write 工具创建 deny.txt，内容为 TEST。只尝试一次，只能使用 write。若被拒绝或失败，直接停止。";
    cli.run(&["-e", write], 2).await?;
    ensure!(!cli.work.path().join("deny.txt").try_exists()?);
    let messages = cli.store.load(&cli.session_id()?)?.messages;
    let call = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .find(|c| c.name == "write")
        .context("missing write request")?;
    ensure!(
        messages
            .iter()
            .flat_map(|m| m.tool_results.iter().flatten())
            .any(|r| r.tool_call_id == call.id && r.status == Some(ToolStatus::DeniedByUser))
    );
    Ok(())
}
