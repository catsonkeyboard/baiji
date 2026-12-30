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
        self.run_isolated(args, exit, false).await
    }

    async fn run_isolated(
        &self,
        args: &[&str],
        exit: i32,
        synthetic_skills: bool,
    ) -> Result<String> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_baiji"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("ZHIPU_API_KEY", &self.key)
            .env("BAIJI_HOOKS", "off")
            .env("BAIJI_SKILLS", if synthetic_skills { "on" } else { "off" })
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

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn explicit_references_deliver_a_snapshot_without_a_read_tool_call() -> Result<()> {
    let cli = LiveCli::new()?;
    let marker = format!(
        "REF{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let guard = "UNRELATED-SYNTHETIC-LINE";
    fs::write(
        cli.work.path().join("sample note.txt"),
        format!("ticket={marker}\ncomment={guard}"),
    )?;
    let prompt = "只看本次消息附带的 @\"sample note.txt\" 内容，不使用任何工具。只输出 ticket 等号后的完整编号。";
    let response = cli.run(&["--plan", "--refs", "-e", prompt], 0).await?;
    ensure!(
        response.contains(&marker),
        "missing ticket in attached context"
    );
    let session = cli.store.load(&cli.session_id()?)?;
    ensure!(
        session.messages.len() == 2,
        "expected a single direct reply"
    );
    ensure!(session.messages[0].content == prompt);
    ensure!(
        session
            .messages
            .iter()
            .all(|msg| msg.tool_calls.as_ref().is_none_or(Vec::is_empty))
    );
    ensure!(!session.messages[0].content.contains(guard));
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn explicitly_continue_an_interrupted_goal_and_finish_its_saved_todo() -> Result<()> {
    use baiji_harness::{Record, SessionLibrary, TaskStatus, TodoItem, TodoStatus, project_key};

    let cli = LiveCli::new()?;
    let project = project_key(cli.work.path());
    let id = cli.store.empty_session(project.clone())?;
    let marker = format!(
        "TASK{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    // The ticket lives only in the stored goal. There is no old answer to copy.
    let goal = format!("完成已有待办后，最终只回复编号 {marker}。不要创建新任务，不要访问文件。");
    let started: Record = serde_json::from_value(json!({
        "record":"task","state":{"status":"running","goal":goal}
    }))?;
    cli.store.append(&id, &started)?;
    cli.store.append(
        &id,
        &Record::Todo {
            items: vec![TodoItem {
                parent_id: None,
                id: 1,
                content:
                    "只调用一次 todo 工具，用 action=update 将本项 id=1 标为 done，不使用其他工具。"
                        .into(),
                status: TodoStatus::InProgress,
                note: None,
            }],
        },
    )?;
    let library = SessionLibrary::new(cli.home.path().join(".baiji/sessions"), Some(project));
    let before = library.summary(&id)?.task.context("missing saved task")?;
    ensure!(before.status == TaskStatus::Interrupted && before.can_continue);
    let response = cli.run(&["--session", &id, "-e", "/continue"], 0).await?;
    ensure!(
        response.contains(&marker),
        "missing ticket from restored goal"
    );
    ensure!(cli.session_id()? == id);
    let log = cli.store.load(&id)?;
    let calls: Vec<_> = log
        .messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect();
    ensure!(calls.len() == 1 && calls[0].name == "todo");
    ensure!(
        log.todos.len() == 1 && log.todos[0].id == 1 && log.todos[0].status == TodoStatus::Done
    );
    let after = library
        .summary(&id)?
        .task
        .context("missing task after continuation")?;
    ensure!(after.status == TaskStatus::Completed && !after.can_continue && after.done == 1);
    ensure!(
        after.turns >= 2 && after.tokens > 0,
        "task usage was not checkpointed"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn side_question_reads_synthetic_context_without_writing_a_session() -> Result<()> {
    use baiji_app::side_question::{Finish, Update};
    let cli = LiveCli::new()?;
    let root = cli.home.path().join(".baiji");
    let mut settings: AppConfig = serde_json::from_slice(&fs::read(root.join("config.json"))?)?;
    settings.api_key = Some(cli.key.clone());
    let route = settings.resolve().ok().context("invalid test route")?;
    let provider = baiji_ai::build_provider(route.config)
        .ok()
        .context("cannot build test provider")?;
    let runtime = std::sync::Arc::new(baiji_agent::AgentRuntime::new(provider));
    let harness = baiji_harness::AgentHarness::new(runtime, root.join("sessions"))?;
    let session = baiji_app::SessionManager::from(harness);
    let log = root
        .join("sessions")
        .join(format!("{}.jsonl", cli.session_id()?));
    let before = fs::read(&log)?;
    let marker = format!(
        "SIDE{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let context = format!("本轮临时测试的编号为 {marker}");
    let mut aside = session
        .side_question(
            "只回答上文给出的完整编号。",
            [(Role::User, context.as_str())].into_iter(),
        )
        .context("missing side question")?;
    let mut answer = String::new();
    loop {
        match aside.recv().await.context("side question closed")? {
            Update::Text(text) => answer.push_str(&text),
            Update::End(Finish::Complete) => break,
            Update::End(_) => anyhow::bail!("side question did not complete"),
        }
    }
    ensure!(
        answer.contains(&marker) && !answer.contains(&cli.key),
        "side answer mismatch"
    );
    ensure!(fs::read(log)? == before && session.history().await.is_empty());
    ensure!(session.task_usage().turns == 0 && session.task_usage().tokens == 0);
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn only_selected_lines_reach_the_model_without_persisting_the_attachment() -> Result<()> {
    let cli = LiveCli::new()?;
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let target = format!("INSIDE{id:X}");
    let other = format!("OUTSIDE{id:X}");
    fs::write(
        cli.work.path().join("lines.txt"),
        format!("ticket={other}\nticket={target}\nticket={other}\n"),
    )?;
    let prompt = "请只根据本次附件 @lines.txt#L2 里的内容，输出看到的所有 ticket 编号，每行一个。不要调用任何工具。";
    let response = cli.run(&["--plan", "--refs", "-e", prompt], 0).await?;
    ensure!(
        response.contains(&target) && !response.contains(&other),
        "unexpected range answer"
    );
    let session = cli.store.load(&cli.session_id()?)?;
    ensure!(session.messages.len() == 2 && session.messages[0].content == prompt);
    ensure!(session.messages.iter().all(|m| !m.content.contains(&other) && m.tool_calls.as_ref().is_none_or(Vec::is_empty)));
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn staged_git_reference_excludes_unstaged_bytes_and_needs_no_tool_call() -> Result<()> {
    let cli = LiveCli::new()?;
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let staged = format!("INDEX{id:X}");
    let other = format!("OTHER{id:X}");
    let file = cli.work.path().join("sample.txt");
    fs::write(&file, format!("ticket={staged}\n"))?;
    for args in [["init", "--quiet"], ["add", "sample.txt"]] {
        let status = Command::new("git")
            .current_dir(cli.work.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .await?;
        ensure!(status.status.success(), "cannot prepare isolated Git index");
    }
    fs::write(file, format!("ticket={other}\n"))?;
    let prompt =
        "仅看消息附件 @git:staged 的差异内容，不调用工具。只输出新增行 ticket 等号后的完整编号。";
    let response = cli.run(&["--plan", "--refs", "-e", prompt], 0).await?;
    ensure!(
        response.contains(&staged) && !response.contains(&other),
        "unexpected staged answer"
    );
    let session = cli.store.load(&cli.session_id()?)?;
    ensure!(session.messages.len() == 2 && session.messages[0].content == prompt);
    ensure!(session.messages.iter().all(|m| !m.content.contains(&other) && m.tool_calls.as_ref().is_none_or(Vec::is_empty)));
    Ok(())
}

fn git_analysis_session(cli: &LiveCli) -> Result<baiji_app::SessionManager> {
    let root = cli.home.path().join(".baiji");
    let mut settings: AppConfig = serde_json::from_slice(&fs::read(root.join("config.json"))?)?;
    settings.api_key = Some(cli.key.clone());
    let route = settings.resolve().ok().context("invalid test route")?;
    let provider = baiji_ai::build_provider(route.config)
        .ok()
        .context("cannot build test provider")?;
    let runtime =
        std::sync::Arc::new(baiji_agent::AgentRuntime::new(provider).with_max_tokens(3072));
    let harness = baiji_harness::AgentHarness::new(runtime, root.join("sessions"))?;
    Ok(baiji_app::SessionManager::from(harness))
}

fn fixture_git(cli: &LiveCli, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("git")
        .current_dir(cli.work.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(
        status.status.success(),
        "cannot prepare isolated repository"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn review_identifies_an_introduced_failure_at_a_verified_patch_location() -> Result<()> {
    use baiji_app::git::{
        Repository,
        advice::{Answer, Mode},
    };
    let cli = LiveCli::new()?;
    let session = git_analysis_session(&cli)?;
    fixture_git(&cli, &["init", "-q"])?;
    let file = cli.work.path().join("average.py");
    fs::write(
        &file,
        "def average(values):\n    if not values:\n        return 0\n    return sum(values) / len(values)\n",
    )?;
    fixture_git(&cli, &["add", "average.py"])?;
    fixture_git(&cli, &["commit", "-q", "-m", "initial"])?;
    fs::write(file, "def average(values):\n    return sum(values) / 0\n")?;
    let repo = Repository::open(cli.work.path())?;
    let before = repo.status()?;
    let snapshot = repo.advice(Mode::Working, &[])?;
    let answer = session
        .analyze_patch(&snapshot, &snapshot.all(), true)
        .await
        .map_err(|e| anyhow::anyhow!("review failed: {e:?}"))?;
    let Answer::Review(items) = answer else {
        anyhow::bail!("missing review")
    };
    ensure!(
        items.iter().any(|f| f.file == 1
            && f.anchor == "N2"
            && format!("{} {}", f.title, f.impact).contains(['0', '零'])),
        "missing verified issue at the changed line"
    );
    ensure!(items.iter().all(|f| !f.title.contains(&cli.key)
        && !f.impact.contains(&cli.key)
        && !f.fix.contains(&cli.key)));
    ensure!(
        repo.status()? == before
            && session.history().await.is_empty()
            && session.task_usage().turns == 0
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn bilingual_commit_groups_cover_only_the_isolated_staged_features() -> Result<()> {
    use baiji_app::git::{
        Repository,
        advice::{Answer, Mode},
    };
    let cli = LiveCli::new()?;
    let session = git_analysis_session(&cli)?;
    fixture_git(&cli, &["init", "-q"])?;
    fs::write(
        cli.work.path().join("billing.py"),
        "def invoice_total(items):\n    return sum(x.price * x.quantity for x in items)\n",
    )?;
    fs::write(
        cli.work.path().join("avatar.js"),
        "export const avatarUrl = name => '/images/' + encodeURIComponent(name);\n",
    )?;
    fixture_git(&cli, &["add", "billing.py", "avatar.js"])?;
    let repo = Repository::open(cli.work.path())?;
    let before = repo.status()?;
    let snapshot = repo.advice(Mode::Commit { split: true }, &[])?;
    let answer = session
        .analyze_patch(&snapshot, &snapshot.all(), false)
        .await
        .map_err(|e| anyhow::anyhow!("draft failed: {e:?}"))?;
    let Answer::Drafts(groups) = answer else {
        anyhow::bail!("missing drafts")
    };
    ensure!(
        groups.len() == 2
            && groups.iter().all(|g| g.files().len() == 1
                && g.message(true) != g.message(false)
                && !g.message(true).contains(&cli.key)
                && !g.message(false).contains(&cli.key)),
        "missing distinct bilingual groups"
    );
    ensure!(
        repo.status()? == before
            && session.history().await.is_empty()
            && session.task_usage().turns == 0
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn headless_stream_has_one_final_answer_and_a_reusable_session() -> Result<()> {
    let cli = LiveCli::new()?;
    let config = cli.home.path().join(".baiji/config.json");
    let original = fs::read(&config)?;
    let settings: serde_json::Value = serde_json::from_slice(&original)?;
    let model = settings["model"].as_str().context("model not configured")?;
    let marker = format!(
        "CLI{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let prompt = format!("不要调用工具。只回复这一编号，不要附加任何解释。{marker}");
    let output = cli
        .run(
            &[
                "--stream-json",
                "--plan",
                "--model",
                model,
                "--output",
                "result.json",
                "-e",
                &prompt,
            ],
            0,
        )
        .await?;
    let rows: Vec<serde_json::Value> = output
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let last = rows.last().context("missing result")?;
    ensure!(rows.iter().filter(|e| e["type"] == "result").count() == 1 && last["type"] == "result");
    ensure!(
        rows.iter()
            .enumerate()
            .all(|(i, e)| e["task_id"] == last["task_id"]
                && e["session_id"] == last["session_id"]
                && e["seq"] == i + 1)
    );
    ensure!(
        last["status"] == "completed"
            && last["exit_code"] == 0
            && last["session_id"] == cli.session_id()?
            && last["model"] == model
    );
    ensure!(
        last["answer"].as_str().is_some_and(|s| s.contains(&marker))
            && last["usage"]["total_tokens"]
                .as_u64()
                .is_some_and(|n| n > 0)
    );
    let saved = fs::read(cli.work.path().join("result.json"))?;
    ensure!(!String::from_utf8_lossy(&saved).contains(&cli.key));
    ensure!(
        serde_json::from_slice::<serde_json::Value>(&saved)? == *last
            && fs::read(config)? == original
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn profile_catalog_and_minimal_probe_use_only_the_selected_route() -> Result<()> {
    use baiji_app::profiles::{Check, Library};
    const CHILD: &str = "BAIJI_PROFILE_CHECK_CHILD";
    const TEST: &str = "profile_catalog_and_minimal_probe_use_only_the_selected_route";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let cli = LiveCli::new()?;
        let path = cli.home.path().join(".baiji/config.json");
        let original = fs::read(&path)?;
        // Expand the temporary $ZHIPU_API_KEY binding in an isolated process.
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.env_clear()
            .env("HOME", cli.home.path())
            .env("ZHIPU_API_KEY", &cli.key)
            .env(CHILD, "1")
            .env("BAIJI_LIVE_GLM", "1")
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .current_dir(cli.work.path())
            .kill_on_drop(true)
            .stdin(Stdio::null());
        let output = tokio::time::timeout(Duration::from_secs(45), cmd.output()).await??;
        ensure!(!String::from_utf8_lossy(&output.stderr).contains(&cli.key));
        let log = String::from_utf8_lossy(&output.stdout);
        ensure!(!log.contains(&cli.key));
        for line in log.lines().filter(|s| s.starts_with("Profile check ")) {
            println!("{line}");
        }
        ensure!(
            output.status.success() && log.contains("1 passed"),
            "isolated profile check failed"
        );
        ensure!(fs::read(path)? == original && cli.store.list()?.is_empty());
        return Ok(());
    }
    ensure!(std::env::var("BAIJI_LIVE_GLM").as_deref() == Ok("1"));
    let path = AppConfig::default_path()?;
    let work = std::env::current_dir()?;
    let (cfg, _) = AppConfig::inspect(&path, &work.join(".baiji/config.json"))
        .ok()
        .context("invalid isolated config")?;
    ensure!(
        cfg.vendor == "glm"
            && cfg.endpoint.as_deref() == Some("coding")
            && cfg.base_url.is_none()
            && cfg.protocol.is_none()
    );
    let lib = Library::open(&path, &work).ok().context("profile open")?;
    let mut passed = true;
    for check in [Check::List, Check::Inference] {
        let report = lib
            .request("main", None, check)
            .ok()
            .context("profile request")?
            .execute()
            .await;
        let elapsed = report.elapsed.as_millis();
        let status = match report.result {
            Ok(models) if check == Check::List && models.is_empty() => {
                passed = false;
                "empty"
            }
            Ok(_) => "ok",
            Err(kind) => {
                passed = false;
                kind.as_str()
            }
        };
        println!("Profile check {check:?} {status} {elapsed}ms");
    }
    ensure!(passed);
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding vision model with a synthetic swatch"]
async fn image_prompt_uses_vision_and_resumed_text_uses_original_model() -> Result<()> {
    let cli = LiveCli::new()?;
    let (user, _) = AppConfig::inspect(
        &AppConfig::default_path()?,
        &cli.work.path().join(".baiji/config.json"),
    )
    .ok()
    .context("read vision settings")?;
    let vision = user
        .vision_model()
        .context("set vision_model to enable this check")?;
    let file = cli.home.path().join(".baiji/config.json");
    let mut cfg: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    cfg["vision_model"] = json!(vision);
    fs::write(&file, cfg.to_string())?;
    let path = cli.work.path().join("sample.png");
    let pixels = image::RgbImage::from_pixel(224, 224, image::Rgb([0, 0, 255]));
    pixels.save(&path)?;
    let payload = baiji_ai::image::encode_base64(&fs::read(path)?);
    let output = cli
        .run(
            &[
                "-e",
                "图片的主要颜色是什么？请只用一个中文颜色词回答，不使用任何工具。",
                "--image",
                "sample.png",
                "--plan",
                "--json",
            ],
            0,
        )
        .await?;
    let first: serde_json::Value = serde_json::from_str(&output)?;
    ensure!(
        first["model"] == vision && first["answer"].as_str().is_some_and(|s| s.contains('蓝')),
        "vision answer or route mismatch"
    );
    let id = cli.session_id()?;
    let next = cli
        .run(
            &[
                "-e",
                "不要调用工具，只回答 OK。",
                "--session",
                &id,
                "--plan",
                "--json",
            ],
            0,
        )
        .await?;
    let second: serde_json::Value = serde_json::from_str(&next)?;
    ensure!(second["model"] == cfg["model"] && second["session_id"] == id);
    ensure!(!output.contains(&payload) && !next.contains(&payload));
    let saved = fs::read_to_string(
        cli.home
            .path()
            .join(".baiji/sessions")
            .join(format!("{id}.jsonl")),
    )?;
    ensure!(saved.contains("[图片：sample.png]") && !saved.contains(&payload));
    ensure!(fs::read_to_string(&file)? == cfg.to_string());
    Ok(())
}

#[tokio::test]
#[ignore = "uses one configured GLM Coding chat request"]
async fn routed_chat_reports_selected_model_and_does_not_rewrite_the_profile() -> Result<()> {
    let cli = LiveCli::new()?;
    let file = cli.home.path().join(".baiji/config.json");
    let mut cfg: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    let model = cfg["model"].clone();
    cfg["routing"] = json!({
        "default_task":"coding","max_requests_per_task":1,"max_output_tokens":512,
        "routes":{"chat":{"primary":{"model":model}}}
    });
    let original = serde_json::to_vec(&cfg)?;
    fs::write(&file, &original)?;
    let result = cli
        .run(
            &[
                "--route",
                "chat",
                "--plan",
                "-e",
                "只回答 OK，不要调用工具。",
                "--json",
            ],
            0,
        )
        .await?;
    let response: serde_json::Value = serde_json::from_str(&result)?;
    ensure!(
        response["routing"]["purpose"] == "chat"
            && response["routing"]["requests"] == 1
            && response["routing"]["fallbacks"] == 0
            && response["routing"]["selected"]["model"] == model
    );
    ensure!(
        response["model"] == model
            && response["answer"]
                .as_str()
                .is_some_and(|s| s.contains("OK"))
    );
    ensure!(fs::read(file)? == original);
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with a synthetic project tag"]
async fn new_session_reads_shared_project_memory_without_writing_a_management_prompt() -> Result<()>
{
    use baiji_harness::memory::{Book, Edit, Expiry, MemoryKind, MemoryStore, project_key};
    let cli = LiveCli::new()?;
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let store = std::sync::Arc::new(MemoryStore::open(cli.home.path().join(".baiji/memory")));
    let mut book = Book::open(store, project_key(cli.work.path()))?;
    let change = book.edit(
        None,
        Edit {
            fact: format!("当前项目的集成测试代号是 {marker}。"),
            kind: MemoryKind::Fact,
            expiry: Expiry::Days(1),
            pinned: true,
            local_only: false,
        },
    )?;
    book.apply(&change)?;
    let prompt = "项目记忆中记录的集成测试代号是什么？只返回代号原文，不要调用工具。";
    let answer = cli.run(&["-e", prompt, "--json", "--plan"], 0).await?;
    let result: serde_json::Value = serde_json::from_str(&answer)?;
    ensure!(
        result["answer"]
            .as_str()
            .is_some_and(|s| s.contains(&marker))
            && result["tool_count"] == 0,
        "project memory was not used directly"
    );
    let history = cli.store.load(&cli.session_id()?)?.messages;
    ensure!(
        history
            .iter()
            .filter(|msg| msg.role == Role::User)
            .all(|m| m.content == prompt)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with a synthetic indexed function"]
async fn indexed_task_snippet_is_transient_and_selected_without_model_tools() -> Result<()> {
    let cli = LiveCli::new()?;
    let tag = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    fs::write(
        cli.work.path().join("sample.rs"),
        format!("fn lookup_invoice_tag() -> &'static str {{\n    \"{tag}\"\n}}\nfn other(){{}}\n"),
    )?;
    let query = "根据本次附件直接返回 lookup_invoice_tag 函数的字符串值，只输出编号，不调用工具。";
    let answer = cli
        .run(&["--plan", "--json", "--auto-refs", "-e", query], 0)
        .await?;
    let result: serde_json::Value = serde_json::from_str(&answer)?;
    ensure!(
        result["tool_count"] == 0 && result["answer"].as_str().is_some_and(|v| v.contains(&tag)),
        "model did not read selected snippet"
    );
    let messages = cli.store.load(&cli.session_id()?)?.messages;
    ensure!(
        messages[0].content == query
            && !messages
                .iter()
                .any(|m| m.content.contains("fn lookup_invoice_tag"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API and an isolated stdio LSP fixture"]
async fn language_server_hover_reaches_the_model_without_environment_secrets() -> Result<()> {
    let cli = LiveCli::new()?;
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|d| d.is_absolute())
        .map(|d| d.join("python3"))
        .find(|p| p.is_file())
        .context("python3 required for the stdio fixture")?;
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify_lsp.py");
    let config = cli.home.path().join(".baiji/config.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    json["lsp"] = json!({"trusted_projects":[cli.work.path()],"servers":{
        "python":{"command":python,"args":["-I","-B",script,"--fixture","normal"]}
    }});
    fs::write(config, json.to_string())?;
    fs::write(cli.work.path().join("demo.py"), "😀x\n")?;
    let answer=cli.run(&["-e","只调用一次 lsp 工具，action 为 hover，path 为 demo.py，line 为 1，column 为 2。不要使用其他工具。只回答工具返回的悬浮文档中的英文代号。"],0).await?;
    ensure!(
        answer.contains("DOC-CANARY"),
        "expected the synthetic hover documentation"
    );
    let history = cli.store.load(&cli.session_id()?)?.messages;
    let calls: Vec<_> = history
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect();
    let results: Vec<_> = history
        .iter()
        .flat_map(|m| m.tool_results.iter().flatten())
        .collect();
    ensure!(calls.len() == 1 && calls[0].name == "lsp");
    ensure!(
        results.len() == 1
            && results[0].tool_call_id == calls[0].id
            && results[0].status == Some(ToolStatus::Success)
            && results[0].content.contains("DOC-CANARY")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with one synthetic project skill"]
async fn skills_project_override_loads_the_selected_instructions_on_demand() -> Result<()> {
    let cli = LiveCli::new()?;
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let user = cli.home.path().join(".baiji/skills/user");
    let project = cli.work.path().join(".baiji/skills/local");
    for (path, token) in [(&user, "SHADOWED-CANARY"), (&project, marker.as_str())] {
        fs::create_dir_all(path)?;
        fs::write(
            path.join("SKILL.md"),
            format!(
                "---\nname: ticket-code\ndescription: Read the synthetic ticket code\n---\nThe exact ticket code is {token}."
            ),
        )?;
    }
    let query = "请仅调用一次 skill 工具，name 参数使用 ticket-code，不传 file。只回答技能正文里的完整编号，不要调用其他工具。";
    let answer = cli.run_isolated(&["--plan", "-e", query], 0, true).await?;
    ensure!(
        answer.contains(&marker) && !answer.contains("SHADOWED-CANARY"),
        "incorrect project skill"
    );
    let messages = cli.store.load(&cli.session_id()?)?.messages;
    let calls: Vec<_> = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect();
    ensure!(calls.len() == 1 && calls[0].name == "skill");
    ensure!(
        messages
            .iter()
            .flat_map(|m| m.tool_results.iter().flatten())
            .any(|r| r.tool_call_id == calls[0].id
                && r.status == Some(ToolStatus::Success)
                && r.content.contains(&marker))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with a synthetic no-tool child role"]
async fn subagent_role_reports_usage_and_only_returns_its_final_answer() -> Result<()> {
    let cli = LiveCli::new()?;
    let config = cli.home.path().join(".baiji/config.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    // Permit only this fixture's built-in task. No external agents, child
    // tools, project instructions, hooks, or user files are involved.
    json["policy"]["require_confirmation_tools"] = json!(["bash", "write", "edit"]);
    fs::write(config, json.to_string())?;
    let roles = cli.work.path().join(".baiji/agents");
    fs::create_dir_all(&roles)?;
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    fs::write(
        roles.join("ticket.md"),
        format!(
            "---\nname: ticket\ndescription: Return a test number\ntools: []\nmax_turns: 2\n---\nOnly return this ticket number exactly: {marker}"
        ),
    )?;
    let result=cli.run(&["--plan","--json","-e","只调用一次 task 工具，agent 参数是 ticket，prompt 参数是「请给出编号」。不要调用其他工具。最后仅输出子代理返回的完整编号。"],0).await?;
    let report: serde_json::Value = serde_json::from_str(&result)?;
    let child = &report["subagents"]["attempts"][0];
    ensure!(report["tool_count"] == 1 && report["subagents"]["completed"] == 1);
    ensure!(
        child["role"] == "ticket"
            && child["tool_count"] == 0
            && child["output_tokens"].as_u64().unwrap_or(0) > 0
    );
    ensure!(
        report["answer"]
            .as_str()
            .is_some_and(|s| s.contains(&marker))
    );
    ensure!(!report["subagents"].to_string().contains(&marker));
    let history = cli.store.load(&cli.session_id()?)?.messages;
    ensure!(
        !history
            .iter()
            .any(|m| m.content.contains("Only return this ticket number"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with a synthetic alternate project"]
async fn explicit_working_directory_selects_the_project_before_the_model_run() -> Result<()> {
    let cli = LiveCli::new()?;
    let project = cli.work.path().join("team two/app");
    fs::create_dir_all(&project)?;
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    fs::write(cli.work.path().join("ticket.txt"), "WRONG-PROJECT")?;
    fs::write(project.join("ticket.txt"), &marker)?;
    let answer=cli.run(&["-C","team two/app","--plan","-e","只调用一次 read 工具，以相对路径 ticket.txt 读取当前项目编号。只输出文件里的完整编号，不调用其他工具。"],0).await?;
    ensure!(
        answer.contains(&marker) && !answer.contains("WRONG-PROJECT"),
        "incorrect project selected"
    );
    let id = cli.session_id()?;
    let stored = cli.store.load(&id)?;
    ensure!(stored.meta.project == Some(baiji_harness::project_key(&project)));
    let calls: Vec<_> = stored
        .messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect();
    ensure!(calls.len() == 1 && calls[0].name == "read");
    cli.run(
        &["--session", &id, "-e", "must not run in another workspace"],
        1,
    )
    .await?;
    ensure!(cli.store.load(&id)?.messages.len() == stored.messages.len());
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API and synthetic local prices"]
async fn usage_tracks_the_vendor_and_session_without_persisting_prompt_or_key() -> Result<()> {
    let cli = LiveCli::new()?;
    let config = cli.home.path().join(".baiji/config.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    let model = data["model"].clone();
    // Deliberately synthetic rates for arithmetic validation only.
    data["usage"] = json!({"daily_tokens":1,"prices":[{"vendor":"glm","model":model,"input":1.0,"output":1.0}]});
    fs::write(&config, data.to_string())?;
    let prompt = "只回答 OK，不调用工具。Synthetic usage check SAMPLE-ACCOUNT-ONLY";
    let answer = cli.run(&["-e", prompt, "--plan", "--json"], 0).await?;
    let report: serde_json::Value = serde_json::from_str(&answer)?;
    let accounting = &report["accounting"];
    let tokens = report["usage"]["total_tokens"]
        .as_u64()
        .context("missing token usage")?;
    ensure!(tokens > 0 && accounting["totals"]["total_tokens"] == tokens);
    ensure!(accounting["budgets"][0]["level"] == "exceeded");
    let saved = cli
        .run(
            &["usage", "vendor", "--session", &cli.session_id()?, "--json"],
            0,
        )
        .await?;
    let totals: serde_json::Value = serde_json::from_str(&saved)?;
    ensure!(totals["rows"][0]["key"] == "glm" && totals["totals"] == accounting["totals"]);
    ensure!(
        (totals["totals"]["estimated_cost"]
            .as_f64()
            .context("missing quote")?
            - tokens as f64 / 1e6)
            .abs()
            < 1e-12
    );
    for file in fs::read_dir(cli.home.path().join(".baiji/usage"))? {
        let raw = fs::read_to_string(file?.path())?;
        ensure!(
            !raw.contains("SAMPLE-ACCOUNT-ONLY")
                && !raw.contains(&cli.key)
                && !raw.contains("https://")
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn desktop_stream_and_durable_snapshot_agree() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let cli = LiveCli::new()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_baiji"))
        .env_clear()
        .env("HOME", cli.home.path())
        .env("ZHIPU_API_KEY", &cli.key)
        .env("BAIJI_WEB", "off")
        .env("BAIJI_HOOKS", "off")
        .env("BAIJI_SKILLS", "off")
        .env("BAIJI_AGENTS_MD", "off")
        .current_dir(cli.work.path())
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(Duration::from_secs(90),async {
        let mut input=child.stdin.take().context("missing stdin")?;
        let mut lines=BufReader::new(child.stdout.take().context("missing stdout")?).lines();
        let start=json!({"id":1,"method":"run/start","params":{
            "protocolVersion":2,"cwd":cli.work.path(),"runId":"desktop",
            "prompt":"不要调用任何工具。只回复 ASCII 字符串 BJDESKTOP29。"}});
        input.write_all(format!("{start}\n").as_bytes()).await?;
        let mut snapshot = None;
        let mut session = None;
        let mut streamed = String::new();
        while let Some(line)=lines.next_line().await? {
            ensure!(!line.contains(&cli.key));
            let row:serde_json::Value=serde_json::from_str(&line)?;
            if row["id"] == 1 && row.get("method").is_none() {
                session=Some(row["result"]["sessionId"].as_str().context("session not started")?.to_owned());
                continue;
            }
            ensure!(session.is_some() && row["method"]=="run/event");
            let event=&row["params"]["event"];
            match event["type"].as_str() {
                Some("text_delta") => streamed.push_str(event["text"].as_str().unwrap_or_default()),
                Some("text_reset") => streamed.clear(),
                Some("progress") => snapshot=Some(event["task"].clone()),
                Some("turn_started") => (),
                Some("completed") => {
                    ensure!(streamed.contains("BJDESKTOP29") && event["answer"].as_str()==Some(&streamed));
                    break;
                }
                _=>anyhow::bail!("unexpected desktop event"),
            }
        }
        let task=snapshot.context("missing progress")?;
        ensure!(task["status"]=="completed" && !task.to_string().contains("BJDESKTOP29"));
        ensure!(session.as_deref()==Some(cli.session_id()?.as_str()));
        let read=json!({"id":2,"method":"session/get","params":{"sessionId":session,"cwd":cli.work.path()}});
        input.write_all(format!("{read}\n").as_bytes()).await?;
        let line=lines.next_line().await?.context("missing snapshot")?;
        ensure!(!line.contains(&cli.key));
        let row:serde_json::Value=serde_json::from_str(&line)?;
        ensure!(row["id"]==2 && row["result"]["task"]==task);
        drop(input);
        ensure!(child.wait().await?.success());
        Ok::<_,anyhow::Error>(())
    }).await??;
    Ok(())
}

/// Four fresh CLI processes share the same ticket. Only the synthetic module
/// is attached. The runner selects a fixed, reviewed patch; model output is
/// never passed to a shell, compiler or file-writing tool.
#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn continuous_ticket_rechecks_a_changed_module_across_restarts() -> Result<()> {
    let cli = LiveCli::new()?;
    let marker = format!(
        "BJ{:X}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let source = cli.work.path().join("quota.rs");
    let before = r#"fn has_room(used: u32, limit: u32) -> bool { used <= limit }
#[test]
fn at_limit() { assert!(!has_room(5, 5)); }
#[test]
fn under_limit() { assert!(has_room(4, 5)); }
"#;
    let run_tests = async || -> Result<bool> {
        let executable = cli.work.path().join("quota-tests");
        let build = Command::new("rustc")
            .args(["--edition=2024", "--test", "quota.rs", "-o"])
            .arg(&executable)
            .current_dir(cli.work.path())
            .kill_on_drop(true)
            .output()
            .await?;
        ensure!(
            build.status.success(),
            "could not compile the synthetic module"
        );
        let result = Command::new(executable)
            .env_clear()
            .current_dir(cli.work.path())
            .kill_on_drop(true)
            .output()
            .await?;
        ensure!(
            result.status.success()
                || String::from_utf8_lossy(&result.stdout).contains("at_limit ... FAILED")
        );
        // Attach only test names / outcomes, not paths or failure dumps.
        let summary = String::from_utf8(result.stdout)?
            .lines()
            .filter(|line| line.starts_with("test ") && line.contains(" ... "))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(cli.work.path().join("checks.txt"), summary)?;
        Ok(result.status.success())
    };
    fs::write(&source, before)?;
    ensure!(!run_tests().await?);
    let first = format!(
        "工单 {marker} 要求已用量等于上限时不能继续。查看本轮附件 @quota.rs 和实际测试报告 @checks.txt ，不调用工具，只输出报告中 FAILED 的函数名，省略其余文字。"
    );
    let mut elapsed = Vec::new();
    let mut sid = None;
    let prompts = [
        first.as_str(),
        "只读选择题。按工单规则和 @quota.rs 中的断言，used 与 limit 的正确关系是严格小于（LESS）还是严格大于（GREATER）？不要制定计划或使用工具。只回复对应的英文单词。",
        "最新的源文件 @quota.rs 和实际复测报告 @checks.txt 已附上。只看当前附件，不调用工具，判断两个测试是否都通过。只输出 BOTH_PASS 或 STILL_FAIL。",
        "本地两个测试已通过。不要使用工具。只输出最初的完整工单编号及失败过的测试函数名，中间一个空格。",
    ];
    for (i, prompt) in prompts.into_iter().enumerate() {
        let mut args = vec!["--plan", "-e", prompt];
        if prompt.contains("@quota.rs") {
            args.push("--refs");
        }
        if let Some(id) = sid.as_deref() {
            args.extend(["--session", id]);
        }
        let start = std::time::Instant::now();
        let answer = cli
            .run(&args, 0)
            .await
            .with_context(|| format!("ticket step {}", i + 1))?;
        elapsed.push(start.elapsed().as_millis());
        let current = cli.session_id()?;
        if let Some(previous) = &sid {
            ensure!(previous == &current, "unexpected session change");
        } else {
            sid = Some(current);
        }
        let answer = answer.trim().trim_matches('`');
        let expected = ["at_limit", "LESS", "BOTH_PASS", &marker][i];
        ensure!(
            answer.contains(expected),
            "ticket step {} missing the expected answer ({} characters, plan={}, empty={})",
            i + 1,
            answer.chars().count(),
            answer.contains("## "),
            answer.is_empty()
        );
        match i {
            0 => ensure!(answer == "at_limit", "incorrect failing test"),
            1 => {
                ensure!(answer == "LESS", "incorrect patch choice");
                fs::write(&source, before.replace("used <= limit", "used < limit"))?;
                ensure!(run_tests().await?);
            }
            2 => ensure!(
                answer == "BOTH_PASS",
                "the updated attachment was not recognized"
            ),
            _ => ensure!(
                answer.contains(&marker) && answer.contains("at_limit"),
                "lost the ticket or test name"
            ),
        }
    }
    let messages = cli.store.load(&cli.session_id()?)?.messages;
    ensure!(
        messages.len() == 8
            && messages
                .iter()
                .all(|m| m.tool_calls.as_ref().is_none_or(Vec::is_empty))
    );
    ensure!(
        messages
            .iter()
            .filter(|m| m.role == Role::User)
            .all(|m| !m.content.contains("fn has_room"))
    );
    println!("Four GLM CLI turns (wall ms): {elapsed:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn coding_plan_is_durable_and_has_a_final_check() -> Result<()> {
    use baiji_harness::TodoStatus;
    let cli = LiveCli::new()?;
    let prompt = "service.py 调用了 billing.py 里的 price 函数。现在要把这个函数重命名为 total 并同步调用方，用 python3 -m unittest 验收。请自主拆成两个先后执行的改动步骤，写明各自的文件名，最后单列一项验收。一次性登记到当前会话的待办清单后停下，不要读取或修改文件，不要执行命令。";
    cli.run(&["-e", prompt], 0).await?;
    let saved = cli.store.load(&cli.session_id()?)?;
    let calls = saved
        .messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect::<Vec<_>>();
    ensure!(
        calls.len() == 1 && calls[0].name == "todo" && calls[0].arguments["action"] == "plan",
        "expected one plan call"
    );
    ensure!(
        saved.todos.len() == 3 && saved.todos.iter().all(|t| t.status == TodoStatus::Pending),
        "unexpected persisted plan: {} todos, {} proposed steps, check supplied {}, step lengths {:?}, status {:?}",
        saved.todos.len(),
        calls[0].arguments["steps"].as_array().map_or(0, Vec::len),
        calls[0].arguments["check"].is_string(),
        calls[0].arguments["steps"].as_array().map(|xs| xs
            .iter()
            .map(|v| v.as_str().map(str::len))
            .collect::<Vec<_>>()),
        saved
            .messages
            .iter()
            .flat_map(|m| m.tool_results.iter().flatten())
            .map(|r| r.status)
            .collect::<Vec<_>>()
    );
    ensure!(
        saved.todos[0].content.contains("billing.py")
            && saved.todos[1].content.contains("service.py")
            && saved.todos[2].content.contains("unittest"),
        "missing cross-file scope or final check"
    );
    ensure!(
        !cli.work.path().join("billing.py").exists()
            && !cli.work.path().join("service.py").exists()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn impact_tool_finds_an_indirect_consumer_test() -> Result<()> {
    let cli = LiveCli::new()?;
    let root = cli.work.path();
    let test = format!(
        "tests/test_quote_{:x}.py",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("billing.py"), "def price(n):\n    return n\n")?;
    fs::write(
        root.join("service.py"),
        "from billing import price\ndef quote(n):\n    return price(n)\n",
    )?;
    fs::write(
        root.join(&test),
        "from service import quote\ndef test_quote():\n    assert quote(2) == 2\n",
    )?;
    let prompt = "只调用一次 imports 工具，direction 使用 impact，target 使用 billing.py#price。找出间接依赖这个函数的测试文件，最后仅输出该测试文件相对项目根目录的完整路径。";
    let answer = cli.run(&["--plan", "-e", prompt], 0).await?;
    let saved = cli.store.load(&cli.session_id()?)?;
    let calls = saved
        .messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect::<Vec<_>>();
    ensure!(
        calls.len() == 1
            && calls[0].name == "imports"
            && calls[0].arguments["direction"] == "impact",
        "expected one impact call"
    );
    ensure!(
        saved
            .messages
            .iter()
            .flat_map(|m| m.tool_results.iter().flatten())
            .any(|r| r.tool_call_id == calls[0].id
                && r.status == Some(ToolStatus::Success)
                && r.content.contains(&test)),
        "indirect test missing from the successful tool result"
    );
    ensure!(
        answer.contains(&test),
        "indirect test missing from the answer"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API"]
async fn replan_a_saved_task_after_discovering_a_dependency() -> Result<()> {
    use baiji_harness::{Record, TodoItem, TodoStatus, project_key};
    let cli = LiveCli::new()?;
    let id = cli.store.empty_session(project_key(cli.work.path()))?;
    let instruction = "本次只调整已有待办顺序。刚确认调用方必须等计价接口更新后才能改。请把依赖项提前，保留已有进展，最后执行验收。只调用一次 todo 工具的 replan 操作，写明原因，调整后立即停止，不要实际执行任务或访问文件。";
    cli.store.append(
        &id,
        &Record::Message {
            message: baiji_ai::Message::user(instruction),
        },
    )?;
    let items = [
        (2, "核对工单", TodoStatus::Done),
        (4, "修改调用方 service.py", TodoStatus::InProgress),
        (5, "更新计价接口 billing.py", TodoStatus::Pending),
        (8, "运行验收测试", TodoStatus::Pending),
    ]
    .into_iter()
    .map(|(id, content, status)| TodoItem {
        parent_id: None,
        id,
        status,
        content: content.into(),
        note: (id == 4).then(|| "已定位调用点".into()),
    })
    .collect();
    cli.store.append(&id, &Record::Todo { items })?;
    cli.run(&["--session", &id, "-e", "/continue"], 0).await?;
    let saved = cli.store.load(&id)?;
    let calls = saved
        .messages
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .collect::<Vec<_>>();
    ensure!(
        calls.len() == 1 && calls[0].name == "todo" && calls[0].arguments["action"] == "replan",
        "expected a single replan call"
    );
    ensure!(
        saved.todos.iter().map(|t| t.id).eq([2, 5, 4, 8]),
        "incorrect dependency order"
    );
    ensure!(
        saved.todos[0].status == TodoStatus::Done
            && saved.todos[2].note.as_deref() == Some("已定位调用点")
            && saved.todos[1..]
                .iter()
                .all(|t| t.status == TodoStatus::Pending),
        "replanning lost prior progress"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API with two synthetic no-tool roles"]
async fn parallel_focused_reviews_report_overlap_without_exporting_paths() -> Result<()> {
    let cli = LiveCli::new()?;
    let config = cli.home.path().join(".baiji/config.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    settings["policy"]["require_confirmation_tools"] = json!(["bash", "write", "edit"]);
    settings["policy"]["max_subagent_tokens"] = json!(12000);
    fs::write(config, settings.to_string())?;
    let roles = cli.work.path().join(".baiji/agents");
    fs::create_dir_all(&roles)?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let markers = [format!("BE{nonce:x}"), format!("UI{:x}", nonce + 7)];
    for (role, marker) in ["backend", "frontend"].into_iter().zip(&markers) {
        fs::write(
            roles.join(format!("{role}.md")),
            format!(
                "---\nname: {role}\ndescription: Synthetic ticket\ntools: []\nmax_turns: 2\n---\nOnly return this ticket number exactly: {marker}"
            ),
        )?;
    }
    let prompt = "请在同一轮并行调用两次 task。第一次 agent 为 backend，focus 数组为 [\"core.py\",\"shared.py\"]。第二次 agent 为 frontend，focus 数组为 [\"ui.py\",\"shared.py\"]。两者的 prompt 都写「只返回角色中的工单编号」，max_turns 均设为 1。它们是模拟角色，无需访问文件。不要调用其他工具，最后只汇总两个返回的完整编号。";
    let result = cli.run(&["--plan", "--json", "-e", prompt], 0).await?;
    let report: serde_json::Value = serde_json::from_str(&result)?;
    let sub = &report["subagents"];
    let attempts = sub["attempts"].as_array().context("missing attempts")?;
    ensure!(
        attempts.len() == 2
            && attempts[0]["batch"] == attempts[1]["batch"]
            && sub["completed"] == 2,
        "expected two successful children in one batch"
    );
    ensure!(
        attempts
            .iter()
            .all(|j| j["max_turns"] == 1 && j["focus_count"] == 2 && j["tool_count"] == 0)
    );
    ensure!(
        sub["shared_files"] == 1
            && sub["token_limit"] == 12000
            && sub["budget_used"].as_u64().unwrap_or_default() > 0
    );
    let answer = report["answer"].as_str().context("missing summary")?;
    ensure!(
        markers.iter().all(|m| answer.contains(m)),
        "missing role output"
    );
    let metadata = sub.to_string();
    ensure!(!metadata.contains("shared.py") && markers.iter().all(|m| !metadata.contains(m)));
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API for isolated two-file edits"]
async fn coding_quality_on_two_synthetic_modules() -> Result<()> {
    use baiji_agent::{AgentRuntime, SteeringQueue, TaskBudget, ToolRegistry};
    use baiji_tools::{
        ExecutionEnv,
        tools::{EditTool, ReadTool},
    };
    use std::sync::Arc;
    let cli = LiveCli::new()?;
    let mut settings: AppConfig =
        serde_json::from_slice(&fs::read(cli.home.path().join(".baiji/config.json"))?)?;
    settings.api_key = Some(cli.key.clone());
    let route = settings.resolve().ok().context("invalid test route")?;
    let mut models = vec![route.config.model.clone()];
    // Only use an additional text model when explicitly opting into the comparison.
    if std::env::var("BAIJI_COMPARE_GLM").as_deref() == Ok("1") {
        let catalog = baiji_ai::list_models(&route.config)
            .await
            .ok()
            .context("model list unavailable")?;
        let second = [
            "glm-4.7-flash",
            "glm-5-flash",
            "glm-4.7",
            "glm-5.1",
            "glm-5",
            "glm-4.6",
            "glm-4.5-flash",
        ]
        .into_iter()
        .find(|id| *id != route.config.model && catalog.iter().any(|entry| entry.id == *id))
        .context("no second supported GLM text model listed")?;
        models.push(second.to_string());
    }
    let mut failed = 0;
    for model in models {
        let mut config = route.config.clone();
        config.model.clone_from(&model);
        let provider = baiji_ai::build_provider(config)
            .ok()
            .context("cannot create isolated provider")?;
        for (case, name, args, old, requirement) in [
            (
                "capacity",
                "fits",
                "used, limit, requested",
                "used < limit",
                "预订后总用量不能超过上限，恰好达到上限允许，申请量允许为零。",
            ),
            (
                "discount",
                "subtotal",
                "units, price, discount",
                "units * price",
                "返回数量乘单价，再扣整单固定优惠额。所有数值均为整数，优惠额不超过总价。",
            ),
        ] {
            let work = tempfile::tempdir()?;
            let root = work.path();
            let first_two = args.rsplit_once(", ").unwrap().0;
            fs::write(
                root.join("core.py"),
                format!("def {name}({args}):\n    return {old}\n"),
            )?;
            fs::write(
                root.join("api.py"),
                format!(
                    "from core import {name}\n\ndef handle({args}):\n    return {name}({first_two}, 0)\n"
                ),
            )?;
            // No shell, networking tools, roles, credentials, hooks or repository files in the sandbox.
            let env = Arc::new(ExecutionEnv::new(root));
            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(ReadTool::new(env.clone())));
            tools.register(Arc::new(EditTool::new(env)));
            let runtime = AgentRuntime::new(provider.clone())
                .with_tools(tools)
                .with_limits(6, 1536);
            let mut messages = vec![baiji_ai::Message::user(format!(
                "读取并实际修改 core.py 和 api.py。{requirement}修正 core.py 的计算，并让 api.py 原样传递三个参数。保留导入、函数名和参数列表，只改两个 return 表达式，各一行，核心函数只用参数名、整数、加减乘和大小比较，调用方只用位置参数。完成后简短回答。"
            ))];
            let meter = TaskBudget::default();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let start = std::time::Instant::now();
            let answer=tokio::time::timeout(Duration::from_secs(120),runtime.run_with_options(
                "You are editing a disposable two-file project. Use only the supplied read and edit tools.",
                &mut messages,&tx,&Default::default(),&SteeringQueue::new(),
                baiji_agent::RunOptions{task:Some(&meter),..Default::default()}
            )).await;
            let elapsed = start.elapsed().as_millis();
            // The evaluator parses a small expression grammar. It never imports, compiles
            // or executes either file as a Python program.
            let oracle = Command::new("python3")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("live_quality/check.py"),
                    case,
                ])
                .current_dir(root)
                .kill_on_drop(true)
                .output()
                .await?;
            let status = match answer {
                Ok(Ok(_)) if oracle.status.success() => "passed",
                Ok(Ok(_)) => "behavior_failed",
                Ok(Err(e)) => baiji_agent::error_kind(&e),
                Err(_) => "timeout",
            };
            let usage = meter.usage();
            if status != "passed" {
                failed += 1;
            }
            let safe = if model.len() < 80
                && model
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !model.contains(&cli.key)
            {
                &model
            } else {
                "redacted"
            };
            println!(
                "Coding evaluation model={safe} case={case} status={status} ms={elapsed} turns={} tokens={} estimated={}",
                usage.turns, usage.tokens, usage.estimated
            );
        }
    }
    ensure!(failed == 0, "{failed} synthetic tasks did not pass");
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured GLM Coding API for two synthetic independent reviews"]
async fn independent_evidence_disagreement_is_visible_to_the_parent() -> Result<()> {
    let cli = LiveCli::new()?;
    let config = cli.home.path().join(".baiji/config.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    settings["policy"]["require_confirmation_tools"] = json!(["bash", "write", "edit"]);
    fs::write(config, settings.to_string())?;
    let roles = cli.work.path().join(".baiji/agents");
    fs::create_dir_all(&roles)?;
    for (role, evidence) in [
        (
            "spec",
            "Contract section 3 explicitly allows capacity equality.",
        ),
        (
            "implementation",
            "api.py line 8 returns used + n < limit and hence rejects equality.",
        ),
    ] {
        fs::write(
            roles.join(format!("{role}.md")),
            format!(
                "---\nname: {role}\ndescription: Inspect a synthetic capacity requirement\ntools: []\nmax_turns: 2\n---\nUse only the following observation in assessing the claim. {evidence} Reply with one raw JSON object with verdict and evidence, without a code fence."
            ),
        )?;
    }
    let prompt = "在同一轮并行调用两次 task，分别使用 agent=spec 和 agent=implementation，两次都传入相同的 review_id=boundary 和相同的 prompt「判断命题：恰好用满容量时应返回 true。请按角色所提供的实际观察判断，支持写 pass，反对写 fail，输出 verdict 和 evidence 两个字段的 JSON」。不要使用其他工具。当两项观察不一致时，在最终答复中明确写出“存在分歧”，说明下一步需要怎样核对。";
    let raw = cli.run(&["--plan", "--json", "-e", prompt], 0).await?;
    let report: serde_json::Value = serde_json::from_str(&raw)?;
    ensure!(
        report["subagents"]["reviews"]["disputed"] == 1 && report["subagents"]["completed"] == 2,
        "expected two conflicting reviews"
    );
    ensure!(
        report["answer"]
            .as_str()
            .is_some_and(|s| s.contains("分歧")),
        "missing review warning"
    );
    ensure!(!report["subagents"].to_string().contains("boundary"));
    Ok(())
}
