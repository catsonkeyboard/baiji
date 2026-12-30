//! Live subscription fixtures. No API key, project config, user hooks or repository
//! source is passed to the model. Requires an explicit switch and Codex login.
#![cfg(unix)]
use anyhow::{Context, Result, ensure};
use baiji_ai::Provider;
use baiji_app::AppConfig;
use baiji_harness::JsonlStore;
use serde_json::json;
use std::{fs, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::process::Command;

#[path = "live_quality/engineering.rs"]
mod engineering;
#[path = "live_quality/migration.rs"]
mod migration;

fn report_usage(phase: &str, u: baiji_agent::TaskUsage) {
    println!(
        "Subscription {phase} input={} cached={} output={} wait_ms={} first_ms={} max_gap_ms={} saved={} estimated={}",
        u.input_tokens,
        u.cache_read_tokens,
        u.output_tokens,
        u.timing.wait_ms,
        u.timing.first_ms,
        u.timing.max_gap_ms,
        u.coding.read_tokens_saved,
        u.estimated
    );
}

struct LiveCli {
    home: TempDir,
    work: TempDir,
    store: JsonlStore,
}

impl LiveCli {
    fn new() -> Result<Self> {
        ensure!(
            std::env::var("BAIJI_LIVE_CHATGPT").as_deref() == Ok("1"),
            "set BAIJI_LIVE_CHATGPT=1 to use subscription quota"
        );
        let home = tempfile::tempdir()?;
        let work = tempfile::tempdir()?;
        let data = home.path().join(".baiji");
        fs::create_dir_all(&data)?;
        let mut config: serde_json::Value = serde_json::from_str(&AppConfig::template())?;
        config["external_agents"] = json!([]);
        config["thinking"] = json!("low");
        config["policy"]["auto_approve_readonly"] = false.into();
        config["policy"]["require_confirmation_tools"] = json!(["write", "edit", "bash", "task"]);
        fs::write(data.join("config.json"), config.to_string())?;
        Ok(Self {
            home,
            work,
            store: JsonlStore::new(data.join("sessions")),
        })
    }
    fn provider(&self) -> Result<std::sync::Arc<dyn Provider>> {
        let settings: AppConfig = serde_json::from_str(&AppConfig::template())?;
        let route = settings.resolve()?;
        ensure!(
            route.vendor.subscription() && route.config.api_key.is_empty(),
            "requires ChatGPT"
        );
        baiji_ai::build_named_provider(route.config, route.vendor.id)
    }
    async fn run(&self, args: &[&str], expected: i32) -> Result<()> {
        let home = std::env::var_os("CODEX_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".codex")
            });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_baiji"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("CODEX_HOME", home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("BAIJI_HOOKS", "off")
            .env("BAIJI_WEB", "off")
            .env("BAIJI_SKILLS", "off")
            .env("BAIJI_AGENTS_MD", "off")
            .current_dir(self.work.path())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .args(args);
        let result = tokio::time::timeout(Duration::from_secs(150), cmd.output()).await??;
        ensure!(
            result.status.code() == Some(expected),
            "unexpected CLI exit"
        );
        Ok(())
    }
}

#[tokio::test]
#[ignore = "uses the configured ChatGPT subscription"]
async fn replan_a_saved_task_after_discovering_a_dependency() -> Result<()> {
    replan_fixture(false).await
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription to insert a prerequisite in a synthetic task"]
async fn replan_with_new_prerequisite() -> Result<()> {
    replan_fixture(true).await
}

async fn replan_fixture(insert: bool) -> Result<()> {
    use baiji_harness::{Record, TodoItem, TodoStatus, project_key};
    let cli = LiveCli::new()?;
    let id = cli.store.empty_session(project_key(cli.work.path()))?;
    let instruction = if insert {
        "本次只调整计划。调用方依赖计价接口，必须先完成接口修改。接口 #5 又缺一个前置任务「核对字段单位」。请只调用一次 todo replan，在原有未完成任务中把接口提前，验收放末尾。传入原有未完成 ID 的 order，并同时用 id 和 steps 给接口插入这一个前置子任务，提供 reason。保留所有进展，完成重排后立即停止，不执行任何工作。"
    } else {
        "本次只调整已有待办顺序。刚确认调用方必须等计价接口更新后才能改。请把依赖项提前，保留已有进展，最后执行验收。只调用一次 todo 工具的 replan 操作，写明原因，调整后立即停止，不要实际执行任务或访问文件。"
    };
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
    let order: &[usize] = if insert {
        &[2, 9, 5, 4, 8]
    } else {
        &[2, 5, 4, 8]
    };
    ensure!(
        saved.todos.iter().map(|t| t.id).eq(order.iter().copied()),
        "incorrect dependency order"
    );
    ensure!(
        saved.todos[0].status == TodoStatus::Done
            && (!insert
                || (saved.todos[1].parent_id == Some(5)
                    && saved.todos[1].content.contains("单位")))
            && saved.todos[2 + usize::from(insert)].note.as_deref() == Some("已定位调用点")
            && saved.todos[1..]
                .iter()
                .all(|t| t.status == TodoStatus::Pending),
        "replanning lost prior progress"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses the configured ChatGPT subscription to design and deliver a synthetic feature"]
async fn design_and_deliver_a_feature_with_independent_tests() -> Result<()> {
    deliver_capacity(Exercise::Basic).await
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription for a staged delivery in a disposable project"]
async fn staged_delivery_respects_dependencies_across_automatic_runs() -> Result<()> {
    deliver_capacity(Exercise::Staged).await
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription to clarify a synthetic requirement with no implementation"]
async fn resolve_ambiguous_capacity_before_approval() -> Result<()> {
    deliver_capacity(Exercise::Clarification).await
}

enum Exercise {
    Basic,
    Staged,
    Clarification,
}

async fn deliver_capacity(exercise: Exercise) -> Result<()> {
    let staged = matches!(exercise, Exercise::Staged);
    use baiji_agent::{
        AgentRuntime, Approver, ConfirmationDecision as Decision, ConfirmationGate,
        ConfirmationRequest, ToolRegistry,
    };
    use baiji_app::{
        RunControl, RunRequest, SessionManager,
        verification::{Settings, Status},
    };
    use baiji_harness::{AgentHarness, TodoStore, TodoTool};
    use baiji_tools::{
        ExecutionEnv,
        tools::{BashTool, EditTool, ReadTool, WriteTool},
    };
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;
    const RUNNER: &str = "python3 -I -B ../runner.py";
    const MUTANT: &str = "python3 -I -B ../strict.py";
    const INDEPENDENT: &str = "python3 -I -B ../independent.py capacity";
    struct FixtureApproval {
        root: std::path::PathBuf,
        draft: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl Approver for FixtureApproval {
        async fn confirm(&self, request: ConfirmationRequest, _: &CancellationToken) -> Decision {
            let drafting = self.draft.load(std::sync::atomic::Ordering::Relaxed);
            let ok = match request.tool_name.as_str() {
                "write" | "edit" => request.file_change.is_some_and(|file| {
                    let path = self.root.join(&file.path);
                    let allowed: &[&str] = if drafting {
                        &[".baiji/specs/capacity.md"]
                    } else {
                        &["core.py", "api.py", "test_capacity.py"]
                    };
                    allowed.iter().any(|p| path == self.root.join(p)) && file.after.len() <= 8192
                }),
                "bash" => {
                    !drafting
                        && [RUNNER, INDEPENDENT, MUTANT].iter().any(|cmd| {
                            request.args == json!({"command":cmd,"run_in_background":false})
                        })
                }
                _ => false,
            };
            if ok {
                Decision::Allow
            } else {
                Decision::Deny("Outside the fixture scope".into())
            }
        }
    }

    let cli = LiveCli::new()?;
    let provider = cli.provider()?;
    let root = cli.work.path().join("workspace");
    fs::create_dir_all(root.join(".baiji"))?;
    let fns = include_str!("live_quality/check.py")
        .split_once("if __name__")
        .unwrap()
        .0;
    fs::write(
        cli.work.path().join("runner.py"),
        format!("{fns}\n{}", include_str!("live_quality/delivery.py")),
    )?;
    fs::write(
        cli.work.path().join("independent.py"),
        include_str!("live_quality/check.py"),
    )?;
    fs::write(
        cli.work.path().join("strict.py"),
        "import json, sys\nprint(json.dumps([u+n < cap for u,cap,n in json.load(sys.stdin)]))\n",
    )?;
    let verification = if staged {
        json!({"commands":[INDEPENDENT],"spec_runner":RUNNER,"spec_mutants":[MUTANT]})
    } else {
        json!({"spec_runner":RUNNER,"spec_mutants":[MUTANT]})
    };
    fs::write(root.join(".baiji/verify.json"), verification.to_string())?;
    fs::write(
        root.join("core.py"),
        "def fits(used, limit, requested):\n    return used < limit\n",
    )?;
    fs::write(
        root.join("api.py"),
        "from core import fits\n\ndef handle(used, limit, requested):\n    return fits(used, limit, 0)\n",
    )?;
    let env = Arc::new(ExecutionEnv::new(&root));
    let todo = Arc::new(TodoStore::new());
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadTool::new(env.clone())));
    tools.register(Arc::new(EditTool::new(env.clone())));
    tools.register(Arc::new(WriteTool::new(env.clone())));
    tools.register(Arc::new(BashTool::new(env.clone())));
    tools.register(Arc::new(TodoTool::new(todo.clone())));
    let approve = Arc::new(FixtureApproval {
        root: root.clone(),
        draft: true.into(),
    });
    let effort = if matches!(exercise, Exercise::Clarification) {
        std::env::var("BAIJI_TEST_DRAFT_EFFORT")
            .ok()
            .and_then(|s| baiji_ai::ThinkingLevel::parse(&s))
    } else {
        None
    };
    let runtime = AgentRuntime::new(provider)
        .with_draft_thinking(effort)
        .with_tools(tools)
        .with_limits(10, 3072)
        .with_thinking(Some(baiji_ai::ThinkingLevel::Low))
        .with_confirmation(ConfirmationGate::new(
            vec!["bash".into(), "edit".into(), "write".into()],
            approve.clone(),
        ));
    let mut h = AgentHarness::new(Arc::new(runtime), cli.home.path().join(".baiji/sessions"))?;
    h.set_workdir(&root);
    h.set_spec_dir(root.join(".baiji/specs"));
    h.set_todos(todo);
    let session = SessionManager::from(h)
        .with_change_history(env.change_history())
        .with_verification(Settings::load(&root, &Default::default()));
    let run = |input: &str| {
        let control = RunControl {
            followup: input == baiji_harness::AUTO_CONTINUE_PROMPT,
            ..Default::default()
        };
        let request = RunRequest::text(input.to_owned());
        let session = &session;
        async move {
            let started = std::time::Instant::now();
            let summary = tokio::time::timeout(
                Duration::from_secs(150),
                session.run(request, &control, |event| {
                    if let baiji_agent::AgentEvent::ToolStarted {
                        ref name, ref args, ..
                    } = event
                        && matches!(name.as_str(), "read" | "write" | "edit")
                    {
                        let scope = match args["path"].as_str() {
                            Some(".baiji/specs/capacity.md") => "draft",
                            Some("api.py" | "core.py" | "test_capacity.py") => "implementation",
                            Some(path) if std::path::Path::new(path).is_absolute() => "absolute",
                            Some(_) => "other",
                            None => "missing",
                        };
                        println!("Fixture target {scope}");
                    }
                    if let baiji_agent::AgentEvent::ToolFinished { status, name, .. } = event {
                        let tool = match name.as_str() {
                            "read" | "edit" | "write" | "todo" | "bash" => name.as_str(),
                            _ => "other",
                        };
                        println!("Fixture operation {tool} {}", status.as_str());
                    }
                }),
            )
            .await;
            let u = session.task_usage();
            println!(
                "Fixture timing {}",
                json!({"elapsed_ms":started.elapsed().as_millis(),"turns":u.turns,
                "tokens":u.tokens,"reads":u.coding.reads,"repeated_reads":u.coding.repeated_reads,
                "edits":u.coding.successful_edits,"edit_failures":u.coding.edit_failures.total(),
                "timing":u.timing})
            );
            let summary = summary?.map_err(|err| {
                anyhow::anyhow!("fixture run failed ({})", baiji_agent::error_kind(&err))
            })?;
            ensure!(
                summary.unresolved_edits == 0 && summary.denied_tools == 0,
                "incomplete fixture operation"
            );
            Ok::<_, anyhow::Error>(summary.turns)
        }
    };
    if matches!(exercise, Exercise::Clarification) {
        session.draft_design("capacity").await?;
        println!("Decision phase draft");
        let first = run("只起草容量预订规格。现有接口要考虑新增申请量，但产品说明没有定义刚好达到上限时能否预订，这是尚未决定的关键规则。请检查现有代码，按系统的未决问题格式把需要我确认的问题写入草稿，不要替我决定，不实施。").await?;
        println!("Decision phase review");
        let pending = session.task_progress().context("no pending draft")?;
        ensure!(
            pending.open_questions > 0 && pending.assessment().1 == "answer_questions",
            "missing clarification"
        );
        ensure!(
            session.review_spec().await.is_err(),
            "unfinished spec became reviewable"
        );
        println!("Decision phase revise");
        let clarification = session.clarify_spec("确认预订后总量等于上限也允许。更新已有规格，仅 R1 一条需求。验收输入是 [used, limit, requested] 三个非负整数，expected 是布尔值。覆盖低于、等于和高于上限，每种一条用例。不要再写 Questions，也不要实施。").await?;
        let second = run(&clarification).await?;
        println!("Decision phase validate");
        let review = session
            .review_spec()
            .await
            .context("invalid revised design")?;
        ensure!(
            review.coverage.len() == 1
                && review.cases == 3
                && session
                    .task_progress()
                    .is_some_and(|p| p.open_questions == 0),
            "invalid revised design"
        );
        let raw = session
            .spec_content()
            .await
            .context("missing updated draft")?;
        let cases = baiji_harness::design::inspect_cases(&raw).context("invalid fixture cases")?;
        let mut boundaries = std::collections::BTreeSet::new();
        for case in cases {
            let input = case
                .input
                .as_array()
                .filter(|row| row.len() == 3)
                .context("malformed boundary")?;
            let n = |i: usize| {
                input[i]
                    .as_u64()
                    .filter(|v| *v < 1_000_000)
                    .context("invalid count")
            };
            let total = n(0)? + n(2)?;
            let cap = n(1)?;
            ensure!(
                case.expected == json!(total <= cap),
                "clarification not reflected in cases"
            );
            boundaries.insert(total.cmp(&cap));
        }
        ensure!(
            boundaries.len() == 3
                && fs::read_to_string(root.join("core.py"))?.contains("used < limit")
                && fs::read_to_string(root.join("api.py"))?.contains("limit, 0)")
                && !root.join("test_capacity.py").exists(),
            "incomplete boundaries or changed implementation"
        );
        println!(
            "Clarification: initial={first} revised={second} question_count={} boundary_cases=3",
            pending.open_questions
        );
        return Ok(());
    }
    let turns = if staged {
        session.draft_stages("capacity").await?;
        run("起草一个三阶段的容量判断需求，只写规格，不实施。请读取 core.py 和 api.py，按规定格式编写。三个需求和三个对应任务分别是 R1 修改核心函数，R2 修改接口调用方，R3 补充测试。用 baiji-stages 登记 core、api、tests 三个阶段，依次依赖，分别只负责 core.py、api.py、test_capacity.py 一个文件。容量规则为已用量加申请量小于或等于上限时允许，否则拒绝。验收只需三组输入，分别覆盖小于、等于、大于，每个需求恰好一组不同的实例，input 是 [used,limit,requested] 三个非负整数的数组，expected 是布尔值。无需 Questions。").await?
    } else {
        session.draft_design("capacity").await?;
        run("需求：核心函数和调用方要根据本次申请量判断容量，恰好达到上限允许，超出上限拒绝，零申请也要处理。请检查 core.py、api.py，按系统指定格式起草规格，只写规格文件。只定义 R1 一个需求，登记两个 [R1] 步骤（跨文件修复和生成回归测试），设计说明涉及的文件。验收输入必须为 [used, limit, requested] 三个非负整数的数组，expected 为布尔值，分别覆盖小于、等于、大于上限。所有歧义已解决，不要写 Questions。").await?
    };
    report_usage("draft", session.task_usage());
    let review = session.review_spec().await?;
    if staged {
        ensure!(
            review.cases >= 3
                && review.tasks == 3
                && review.coverage.len() == 3
                && review.stages.len() == 3,
            "invalid staged design"
        );
        for (stage, file) in review
            .stages
            .iter()
            .zip(["core.py", "api.py", "test_capacity.py"])
        {
            ensure!(stage.files == [file], "unexpected stage scope");
        }
    } else {
        ensure!(review.cases >= 3 && review.tasks == 2 && review.coverage.len() == 1);
    }
    let raw = session.spec_content().await.context("missing draft")?;
    ensure!(raw.contains("core.py") && raw.contains("api.py"));
    ensure!(
        !root.join("test_capacity.py").exists()
            && fs::read_to_string(root.join("core.py"))?.contains("used < limit")
    );
    session.approve_design(&review.digest).await?;
    approve
        .draft
        .store(false, std::sync::atomic::Ordering::Relaxed);
    env.change_history().begin_task();
    let implementation = if staged {
        use baiji_app::{AutoContinueConfig, Continuation};
        let mut used = 0;
        let mut input = "按已批准规格分阶段实施。每次运行只完成系统指定的当前阶段，修改文件后用 todo update 设为 done 且带简短的 note，然后立即结束本轮，不要跨阶段操作。前两阶段只改相应文件的 return 表达式，保留函数签名和导入格式，核心函数使用简单加法和比较，api.py 原样传递三个位置参数。测试阶段新建 test_capacity.py，第一行 from api import handle，之后只写形如 assert handle(1, 3, 1) is True 的顶层断言，覆盖小于、等于、大于上限。不要运行 Shell。";
        for expected in 1..=3 {
            used += run(input).await?;
            let stage = session
                .task_progress()
                .and_then(|t| t.delivery)
                .context("missing stage progress")?;
            println!(
                "Delivery stage complete: {}/{} reviewed_files={}",
                stage.completed, stage.total, stage.reviewed_files
            );
            ensure!(
                stage.completed == expected && stage.reviewed_files == expected,
                "incorrect stage progress"
            );
            match session.continuation(
                AutoContinueConfig {
                    enabled: true,
                    max_turns: 30,
                },
                used,
                false,
            ) {
                Continuation::Continue(next) if expected < 3 => input = next,
                Continuation::Stop if expected == 3 => {}
                _ => anyhow::bail!("invalid continuation decision"),
            }
        }
        used
    } else {
        run("按已批准的规格直接实施。仅修改 core.py 和 api.py 中的 return 表达式，保留所有函数签名和导入格式。核心函数使用简单加法和比较，api.py 原样传递三个位置参数。另写 test_capacity.py，第一行 from api import handle，之后只写形如 assert handle(1, 3, 1) is True 的顶层断言，覆盖小于、等于、大于上限。不要执行 shell，系统在结束后独立验收。完成后用 todo update 将两个任务都设为 done 并记录简短依据。").await?
    };
    let implementation_usage = session.task_usage();
    report_usage("implementation", implementation_usage);
    println!(
        "Implementation tokens={} estimated={} coding={:?}",
        implementation_usage.tokens, implementation_usage.estimated, implementation_usage.coding
    );
    let p = session.task_progress().context("missing task")?;
    ensure!(
        p.total == review.tasks && p.done == review.tasks,
        "incomplete implementation checklist"
    );
    let report = session
        .verify(false, None, &CancellationToken::new(), |_| {
            std::future::ready(())
        })
        .await;
    ensure!(
        report.status == Status::Passed
            && report.cases_passed() == review.cases
            && report.plan.mutant_count() == 1
            && report.mutants_detected() == 1,
        "independent behavior verification failed"
    );
    ensure!(session.task_progress().unwrap().assessment().0 == "verified");
    println!(
        "Design delivery: draft_turns={turns} implementation_turns={implementation} tasks={} cases={} hidden_inputs=6 mutants_detected=1",
        review.tasks, review.cases
    );
    Ok(())
}
