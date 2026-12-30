//! headless 一次性执行：流式输出到 stdout，工具活动到 stderr

mod output;
use anyhow::Result;
use baiji_agent::AgentEvent;
use baiji_app::{
    AutoContinueConfig, Continuation, RunControl, RunRequest, SessionLabels, SessionLibrary,
    SessionManager,
};
pub use output::Output;
use tokio_util::sync::CancellationToken;

/// headless 运行结果
#[derive(Debug, Default)]
pub struct Outcome {
    /// Only this finalized answer may enter the result record or file.
    pub answer: String,
    /// 被 Ctrl-C 中断
    pub cancelled: bool,
    /// 被确认策略 / hook 拒绝的工具调用数
    pub denied_tools: usize,
    pub unresolved_edits: usize,
    /// 本次 run 的 LLM 轮次数（自动接力的预算计量）
    pub turns: u32,
}

impl Outcome {
    /// 进程退出码：0 成功；2 有工具被拒绝（任务很可能没按预期完成）；130 被中断（128+SIGINT）
    pub fn exit_code(&self) -> i32 {
        if self.cancelled {
            130
        } else if self.denied_tools > 0 || self.unresolved_edits > 0 {
            2
        } else {
            0
        }
    }
}

/// A single output owner spans relays and repairs. Never publish a
/// terminal record from an intermediate runtime event.
pub async fn execute(
    session: &SessionManager,
    request: RunRequest,
    output: &mut Output,
    auto: bool,
    check: bool,
    cap: u32,
) -> Result<i32> {
    let cancel = output.cancel.clone();
    let outcome = if auto {
        run_auto(session, request, output, cancel.clone(), cap).await?
    } else {
        run_once(session, request, output, cancel.clone()).await?
    };
    if output.exhausted && outcome.exit_code() == 0 {
        if output.diagnostics() {
            eprintln!("[turn_limit] auto-continuation stopped with unfinished work");
        }
        return Ok(1);
    }
    if check {
        verify(session, outcome, cancel, cap, output).await
    } else {
        Ok(outcome.exit_code())
    }
}

/// 执行一条消息。
///
/// - 普通模式流式打印，机器模式只由 Output 写入标准输出。
/// - 工具开始/失败与运行错误打印到 stderr（不污染 stdout 的答案流）
/// - `cancel`：Ctrl-C 触发后优雅收尾（终止正在跑的命令、落盘已完成的轮次）
pub async fn run_once(
    session: &SessionManager,
    input: impl Into<RunRequest>,
    output: &mut Output,
    cancel: CancellationToken,
) -> Result<Outcome> {
    run_controlled(
        session,
        input.into(),
        output,
        RunControl::with_cancel(cancel),
        "prompt",
    )
    .await
}

async fn run_controlled(
    session: &SessionManager,
    request: RunRequest,
    output: &mut Output,
    control: RunControl,
    phase: &str,
) -> Result<Outcome> {
    output.begin_run(phase);
    use std::io::Write as _;
    let result = session
        .run(request, &control, |event| {
            if !output.diagnostics() {
                output.agent(event);
                return;
            }
            match event {
                AgentEvent::TextDelta { text } if output.text() => {
                    print!("{text}");
                    let _ = std::io::stdout().flush();
                }
                AgentEvent::StreamRestarted => {
                    eprintln!("\n[stream reset — the partial text above is discarded]");
                }
                AgentEvent::ToolStarted { name, .. } => {
                    eprintln!("→ {name}");
                }
                AgentEvent::ToolFinished {
                    name,
                    output,
                    is_error: true,
                    ..
                } => {
                    let brief: String = output.chars().take(100).collect();
                    eprintln!("✗ {name}: {brief}");
                }
                _ => {}
            }
        })
        .await;
    if output.diagnostics()
        && let Some(report) = session.routing_report()
        && report.fallbacks > 0
        && let Some(actual) = report.selected
    {
        eprintln!(
            "[route] {} · {}/{} · fallbacks {} · requests {}",
            report.purpose.name(),
            actual.vendor,
            actual.model,
            report.fallbacks,
            report.requests
        );
    }
    let summary = result?;
    let denied_tools = summary.denied_tools;
    let denied_by_user = summary.denied_by_user;
    if output.diagnostics() {
        if summary.cancelled {
            eprintln!("\n[interrupted]");
        }
        if output.text() {
            println!();
        }
    }
    if output.diagnostics() && denied_by_user > 0 {
        eprintln!(
            "[warning] {denied_by_user} tool call(s) were denied (headless 默认拒绝需确认的工具；加 -y 放行)"
        );
    }
    if output.diagnostics() && denied_tools > denied_by_user {
        eprintln!(
            "[warning] {} tool call(s) were blocked by policy, plan mode or hooks (not unlockable with -y)",
            denied_tools - denied_by_user
        );
    }
    if output.diagnostics() && summary.unresolved_edits > 0 {
        eprintln!(
            "[incomplete] {} unresolved file target(s). Inspect the failed edits before continuing.",
            summary.unresolved_edits
        );
    }
    output.unresolved_edits = summary.unresolved_edits;
    let outcome = Outcome {
        unresolved_edits: summary.unresolved_edits,
        answer: summary.answer,
        cancelled: summary.cancelled,
        denied_tools,
        turns: summary.turns,
    };
    output.end_run(&outcome.answer, outcome.cancelled);
    Ok(outcome)
}

/// 自动接力执行（`--continue-until-done`）：run 结束后若 todo 仍有未完成项
/// 且轮次未超上限，以固定输入继续，直到完成 / 触上限 / 被取消。
/// Ctrl-C 一旦触发即停止接力（优雅收尾当前 run）。
pub async fn run_auto(
    session: &SessionManager,
    input: impl Into<RunRequest>,
    output: &mut Output,
    cancel: CancellationToken,
    max_turns: u32,
) -> Result<Outcome> {
    let policy = AutoContinueConfig {
        enabled: true,
        max_turns,
    };
    let mut turns_total = 0u32;
    let mut denied_total = 0usize;
    let mut current = input.into();
    let mut last;
    loop {
        let mut control = RunControl::with_cancel(cancel.clone());
        control.followup = turns_total > 0;
        control.turn_limit = session.remaining_turns(policy, turns_total);
        last = run_controlled(
            session,
            current,
            output,
            control,
            if turns_total == 0 {
                "prompt"
            } else {
                "continue"
            },
        )
        .await?;
        turns_total = turns_total.saturating_add(last.turns);
        denied_total += last.denied_tools;
        let next = match session.continuation(
            policy,
            turns_total,
            last.cancelled || cancel.is_cancelled(),
        ) {
            Continuation::Continue(next) => next,
            Continuation::Stop => break,
            Continuation::BudgetExhausted => {
                session.record_turn_limit()?;
                output.exhausted = true;
                break;
            }
        };
        if output.diagnostics() {
            eprintln!("[auto-continue {turns_total}/{max_turns} turns] todo 仍有未完成项，继续");
        }
        current = RunRequest::text(next);
    }
    last.turns = turns_total;
    last.denied_tools = denied_total;
    Ok(last)
}

/// Verification never writes check output to stdout. Repairs share the
/// original chain's turn budget, cancellation token and file journal.
pub async fn verify(
    session: &SessionManager,
    mut outcome: Outcome,
    cancel: CancellationToken,
    cap: u32,
    output: &mut Output,
) -> Result<i32> {
    use baiji_app::verification::Status;
    let mut repairs = 0;
    let limit = session.verification().repairs;
    let mut used = outcome.turns;
    let initial = used;
    let mut previous: Option<baiji_app::verification::Report> = None;
    loop {
        let changed_files = || session.change_history().map_or(0, |h| h.task_file_count());
        if cancel.is_cancelled() || outcome.cancelled {
            if output.diagnostics() {
                eprintln!("[verification] interrupted");
            }
            let report =
                baiji_app::verification::Report::stopped(Status::Interrupted, changed_files(), "");
            session.save_verification_summary(&report)?;
            output.verified(&report, previous.as_ref());
            return Ok(130);
        }
        if outcome.denied_tools > 0 || outcome.unresolved_edits > 0 {
            if output.diagnostics() {
                eprintln!("[verification] blocked by denied tools or unresolved edits");
            }
            let report =
                baiji_app::verification::Report::stopped(Status::Blocked, changed_files(), "");
            session.save_verification_summary(&report)?;
            output.verified(&report, previous.as_ref());
            return Ok(2);
        }
        output.stage = "verification";
        let mut index = 0;
        let report = session
            .verify(
                false,
                previous.as_ref().map(|p| &p.plan),
                &cancel,
                |command| {
                    index += 1;
                    if output.diagnostics() {
                        eprintln!("[verify] {command}");
                    }
                    output.checking(index);
                    std::future::ready(())
                },
            )
            .await;
        output.verified(&report, previous.as_ref());
        if output.diagnostics() {
            for check in &report.checks {
                eprintln!(
                    "[{} · {}ms] {}",
                    check.status.as_str(),
                    check.duration_ms,
                    check.command
                );
                if let Some(location) = &check.location {
                    eprintln!("→ {location}");
                }
                if !check.detail.is_empty() {
                    eprintln!("{}", check.detail);
                }
            }
            if report.plan.case_count() > 0 {
                eprintln!(
                    "[design] {}/{} cases",
                    report.cases_passed(),
                    report.plan.case_count()
                );
            }
            if report.plan.mutant_count() > 0 {
                eprintln!(
                    "[design] {}/{} faulty implementations detected",
                    report.mutants_detected(),
                    report.plan.mutant_count()
                );
            }
            let state = report.status.label();
            if let Some((added, removed)) = report.lines {
                eprintln!("[changes] +{added} -{removed}");
            }
            eprintln!(
                "[verification] {state} · {} · {}/{} checks · {} files · {} repairs {}",
                report.plan.project,
                report.passed(),
                report.plan.commands.len(),
                report.files,
                repairs,
                report.reason
            );
            if let Some(class) = report.failure() {
                eprintln!("[verification] category {}", class.label());
                if let Some(strategy) = report.strategy(previous.as_ref()) {
                    eprintln!("[verification] investigation {}", strategy.label());
                }
            }
        }
        if cancel.is_cancelled() {
            return Ok(130);
        }
        let remaining = session
            .verification()
            .remaining_repair_turns(used.saturating_sub(initial), cap.saturating_sub(used));
        let Some(request) = report
            .repair_after(repairs, limit, previous.as_ref())
            .filter(|_| remaining > 0)
        else {
            return Ok(report.status.exit_code());
        };
        previous = Some(report);
        repairs += 1;
        if output.diagnostics() {
            eprintln!("[verification] repair {repairs}/{limit}");
        }
        let mut control = RunControl::with_cancel(cancel.clone());
        control.followup = true;
        control.turn_limit = Some(remaining);
        outcome = run_controlled(session, request, output, control, "repair").await?;
        used = used.saturating_add(outcome.turns);
    }
}

/// 所有会话管理操作都在配置、日志及工具初始化之前运行。
pub fn manage_session(library: &SessionLibrary, command: crate::cli::SessionCommand) -> Result<()> {
    use crate::cli::SessionCommand;
    match command {
        SessionCommand::Edit(id, edit) => {
            library.edit(&id, edit)?;
            println!("已更新会话 {id}");
        }
        SessionCommand::Export(id, dest) => {
            let count = library.export(&id, std::path::Path::new(&dest))?;
            println!("已导出 {count} 条消息至 {dest}");
        }
        SessionCommand::Summary(id, json) => {
            let summary = library.summary(&id)?;
            if !json {
                println!(
                    "{}  {}\n提问 {} · 工具 {} · 待办完成 {}/{}\n首问  {}\n最近回答  {}",
                    id,
                    terminal_text(summary.meta.title.as_deref().unwrap_or("(无标题)")),
                    summary.turns,
                    summary.tool_calls,
                    summary.total_todos - summary.open_todos,
                    summary.total_todos,
                    summary.first_question,
                    summary.last_answer
                );
                if let Some(task) = &summary.task {
                    println!("任务 {:?} · {}/{}", task.status, task.done, task.total);
                    if let Some(d) = &task.delivery {
                        println!(
                            "交付阶段 {}/{} · 当前 {} · 已审查文件 {}/{}",
                            d.completed,
                            d.total,
                            d.current.as_deref().unwrap_or("完成"),
                            d.reviewed_files,
                            d.planned_files
                        );
                    }
                    let (quality, next) = task.assessment();
                    println!(
                        "评估 {quality} · 下一步 {next} · 未修正文件 {}",
                        task.unresolved_edits
                    );
                    println!(
                        "模型轮次 {} · {}{} tokens · 无进展接力 {}",
                        task.turns,
                        if task.estimated { "~" } else { "" },
                        task.tokens,
                        task.stagnant_runs
                    );
                    if let Some(goal) = &task.goal {
                        println!("目标  {}", terminal_text(goal));
                    }
                    if let (Some(slug), Some(phase)) = (&task.spec, task.phase) {
                        println!("Spec  {} · {:?}", terminal_text(slug), phase);
                    }
                    if let Some(next) = &task.next {
                        println!("下一项  {}", terminal_text(next));
                    }
                    if let Some(note) = &task.next_note {
                        println!("备注  {}", terminal_text(note));
                    }
                    if let Some(reason) = task.blocker {
                        println!("阻塞  {reason:?}");
                    }
                    if let Some(v) = &task.verification {
                        println!("验证  {:?} · {}/{}", v.status, v.passed, v.planned);
                    }
                }
            } else {
                let mut data = serde_json::to_value(&summary)?;
                if let Some(task) = &summary.task {
                    let (quality, action) = task.assessment();
                    data["task"]["quality"] = quality.into();
                    data["task"]["next_action"] = action.into();
                }
                println!("{data}");
            }
        }
    }
    Ok(())
}

pub fn print_sessions(library: &SessionLibrary, options: &crate::cli::CliOptions) -> Result<()> {
    let catalog = library.catalog(
        options.search.as_deref().unwrap_or_default(),
        &CancellationToken::new(),
    )?;
    let labels = catalog.labels;
    let visible = catalog
        .sessions
        .into_iter()
        .filter(|meta| {
            let flags = labels.get(&meta.id);
            flags.is_some_and(|f| f.archived) == options.archived
                && (!options.favorites || flags.is_some_and(|f| f.favorite))
        })
        .collect();
    let groups = baiji_app::SessionGroup::with_pins(visible, library.project(), |id| {
        labels.get(id).is_some_and(|flags| flags.pinned)
    });
    if options.json {
        let entries: Vec<_> = groups
            .iter()
            .flat_map(|group| &group.entries)
            .map(|(depth, meta)| {
                let flags = labels.get(&meta.id);
                serde_json::json!({
                    "id": meta.id,
                    "title": meta.title,
                    "project": meta.project,
                    "created_at": meta.created_at,
                    "parent_id": meta.parent_id,
                    "depth": depth,
                    "archived": options.archived,
                    "favorite": flags.is_some_and(|f| f.favorite),
                    "pinned": flags.is_some_and(|f| f.pinned)
                })
            })
            .collect();
        println!("{}", serde_json::to_string(&entries)?);
    } else if groups.is_empty() {
        println!("（暂无会话，位于 ~/.baiji/sessions/）");
    } else {
        print!("{}", format_session_groups(&groups, &labels));
    }
    Ok(())
}

fn terminal_text(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn format_session_groups(
    groups: &[baiji_app::SessionGroup],
    labels: &std::collections::HashMap<String, SessionLabels>,
) -> String {
    let mut out = String::new();
    for group in groups {
        let header = match &group.project {
            Some(key) if group.current => format!("⌂ {key}（当前项目）"),
            Some(key) => format!("⌂ {key}"),
            None => "⌂ （未记录项目——旧版会话）".to_string(),
        };
        out.push_str(&format!("{}\n", terminal_text(&header)));
        for (depth, meta) in &group.entries {
            let flags = labels.get(&meta.id);
            let pin = if flags.is_some_and(|f| f.pinned) {
                "[置顶] "
            } else {
                ""
            };
            let favorite = if flags.is_some_and(|f| f.favorite) {
                "★ "
            } else {
                ""
            };
            let branch = if *depth > 16 {
                format!("…{depth} └ ")
            } else if *depth > 0 {
                format!("{}└ ", "  ".repeat(depth - 1))
            } else {
                String::new()
            };
            out.push_str(&format!(
                "  {:<28} {:<20} {pin}{favorite}{}{}\n",
                meta.id,
                terminal_text(&meta.created_at)
                    .chars()
                    .take(19)
                    .collect::<String>(),
                branch,
                terminal_text(meta.title.as_deref().unwrap_or("(无标题)")),
            ));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use baiji_agent::{AgentRuntime, ToolRegistry};
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, Provider, StreamChunk};
    use baiji_harness::AgentHarness;
    use futures::StreamExt as _;
    use futures::stream::BoxStream;
    use std::sync::Arc;

    struct EchoProvider;

    #[async_trait]
    impl Provider for EchoProvider {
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

    #[tokio::test]
    async fn test_headless_run_persists_session() {
        let dir = tempfile::tempdir().unwrap();
        let sessions_dir = dir.path().join("sessions");

        let session_id = {
            let runtime =
                Arc::new(AgentRuntime::new(Arc::new(EchoProvider)).with_tools(ToolRegistry::new()));
            let harness = AgentHarness::new(runtime, &sessions_dir).unwrap();
            let id = harness.session().meta.id.clone();
            let outcome = run_once(
                &SessionManager::from(harness),
                "你好",
                &mut Output::quiet(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(outcome.answer, "答案");
            assert_eq!(outcome.exit_code(), 0);
            id
        };

        // 会话恰好一个（headless 列表/恢复不产生多余会话文件）
        let metas = baiji_harness::JsonlStore::new(&sessions_dir)
            .list()
            .unwrap();
        assert_eq!(metas.len(), 1);

        // 可恢复（--session 路径），历史完整
        let runtime =
            Arc::new(AgentRuntime::new(Arc::new(EchoProvider)).with_tools(ToolRegistry::new()));
        let reloaded = AgentHarness::load(runtime, &sessions_dir, &session_id).unwrap();
        assert_eq!(reloaded.session().messages.len(), 2);
    }

    /// 脚本化 todo Provider：奇数次调用发工具调用（按轮次 add/update），
    /// 偶数次调用直接回答——驱动自动接力循环走完
    struct TodoScriptProvider {
        /// 永远只加不完成（上限测试用）
        never_done: bool,
        calls: std::sync::atomic::AtomicU32,
    }

    impl TodoScriptProvider {
        fn tool_calls(&self, n: u32) -> Vec<StreamChunk> {
            let (id, args) = if self.never_done || n > 1 {
                let i = n.div_ceil(2);
                (
                    format!("t{n}"),
                    format!("{{\"action\":\"add\",\"content\":\"task {i}\"}}"),
                )
            } else {
                (
                    "t1".to_string(),
                    "{\"action\":\"add\",\"content\":\"task 1\"}{\"action\":\"add\",\"content\":\"task 2\"}{\"action\":\"add\",\"content\":\"task 3\"}"
                        .to_string(),
                )
            };
            // 首个 add 之后跟两个 add（一次三个工具调用的简化：逐个发出）
            if n == 1 {
                vec![
                    StreamChunk::ToolCallStart {
                        id: "a1".into(),
                        name: "todo".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id: "a1".into(),
                        arguments: "{\"action\":\"add\",\"content\":\"task 1\"}".into(),
                    },
                    StreamChunk::ToolCallStart {
                        id: "a2".into(),
                        name: "todo".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id: "a2".into(),
                        arguments: "{\"action\":\"add\",\"content\":\"task 2\"}".into(),
                    },
                    StreamChunk::ToolCallStart {
                        id: "a3".into(),
                        name: "todo".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id: "a3".into(),
                        arguments: "{\"action\":\"add\",\"content\":\"task 3\"}".into(),
                    },
                    StreamChunk::Done,
                ]
            } else if self.never_done {
                vec![
                    StreamChunk::ToolCallStart {
                        id: id.clone(),
                        name: "todo".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id,
                        arguments: args,
                    },
                    StreamChunk::Done,
                ]
            } else {
                // 接力轮：完成一个任务（id = 轮次序号）
                let done_id = (n - 1) / 2;
                vec![
                    StreamChunk::ToolCallStart {
                        id: id.clone(),
                        name: "todo".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id,
                        arguments: format!(
                            "{{\"action\":\"update\",\"id\":{done_id},\"status\":\"done\"}}"
                        ),
                    },
                    StreamChunk::Done,
                ]
            }
        }
    }

    #[async_trait]
    impl Provider for TodoScriptProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> anyhow::Result<BoxStream<'static, anyhow::Result<StreamChunk>>> {
            use std::sync::atomic::Ordering;
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let chunks: Vec<anyhow::Result<StreamChunk>> = if n % 2 == 1 {
                self.tool_calls(n).into_iter().map(Ok).collect()
            } else {
                vec![
                    Ok(StreamChunk::Content("step done".into())),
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

    fn todo_harness(
        provider: Arc<TodoScriptProvider>,
        sessions_dir: &std::path::Path,
    ) -> (SessionManager, std::sync::Arc<baiji_harness::TodoStore>) {
        let todos = std::sync::Arc::new(baiji_harness::TodoStore::new());
        let mut registry = ToolRegistry::new();
        registry.register(std::sync::Arc::new(baiji_harness::TodoTool::new(
            todos.clone(),
        )));
        let runtime = Arc::new(AgentRuntime::new(provider).with_tools(registry));
        let mut harness = AgentHarness::new(runtime, sessions_dir).unwrap();
        harness.set_todos(todos.clone());
        (harness.into(), todos)
    }

    #[tokio::test]
    async fn test_run_auto_completes_all_todos() {
        let dir = tempfile::tempdir().unwrap();
        let (session, todos) = todo_harness(
            std::sync::Arc::new(TodoScriptProvider {
                never_done: false,
                calls: std::sync::atomic::AtomicU32::new(0),
            }),
            dir.path(),
        );

        let outcome = run_auto(
            &session,
            "做个三步任务",
            &mut Output::quiet(),
            CancellationToken::new(),
            20,
        )
        .await
        .unwrap();

        // 4 次 run(初始 + 3 次接力)× 每次 2 轮 = 8 轮
        assert_eq!(outcome.turns, 8, "expected 4 runs x 2 turns");
        assert!(!outcome.cancelled);
        assert_eq!(outcome.exit_code(), 0);
        // 全部完成
        assert!(!todos.has_open());
        let items = todos.items();
        assert_eq!(items.len(), 3);
        assert!(
            items
                .iter()
                .all(|t| t.status == baiji_harness::TodoStatus::Done)
        );
        // 接力输入进入历史（3 次）
        let relay_count = session
            .history()
            .await
            .iter()
            .filter(|m| m.content == baiji_harness::AUTO_CONTINUE_PROMPT)
            .count();
        assert_eq!(relay_count, 3);
    }

    #[tokio::test]
    async fn auto_continue_respects_plan_mode_even_with_unfinished_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let (session, todos) = todo_harness(
            Arc::new(TodoScriptProvider {
                never_done: true,
                calls: std::sync::atomic::AtomicU32::new(0),
            }),
            dir.path(),
        );
        session.set_plan_mode(true);
        let outcome = run_auto(
            &session,
            "plan only",
            &mut Output::quiet(),
            CancellationToken::new(),
            10,
        )
        .await
        .unwrap();
        assert!(todos.has_open());
        assert_eq!(outcome.turns, 2);
        assert_eq!(
            session
                .history()
                .await
                .iter()
                .filter(|m| m.role == baiji_ai::Role::User)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn policy_denial_survives_headless_execution_and_session_reload() {
        struct Denied;
        #[async_trait]
        impl baiji_agent::AgentTool for Denied {
            fn name(&self) -> &str {
                "todo"
            }
            fn description(&self) -> &str {
                "Denied by test policy"
            }
            fn parameters(&self) -> serde_json::Value {
                serde_json::json!({"type": "object"})
            }
            async fn execute(&self, _: serde_json::Value) -> Result<baiji_agent::ToolOutput> {
                Ok(baiji_agent::ToolOutput::policy_denied("当前工作区只读"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(Denied));
        let provider = Arc::new(TodoScriptProvider {
            never_done: true,
            calls: std::sync::atomic::AtomicU32::new(0),
        });
        let runtime = Arc::new(AgentRuntime::new(provider).with_tools(tools));
        let harness = AgentHarness::new(runtime, dir.path()).unwrap();
        let id = harness.session().meta.id.clone();
        let outcome = run_once(
            &harness.into(),
            "add tasks",
            &mut Output::quiet(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!((outcome.exit_code(), outcome.denied_tools), (2, 3));
        let saved = baiji_harness::JsonlStore::new(dir.path())
            .load(&id)
            .unwrap();
        let statuses: Vec<_> = saved
            .messages
            .iter()
            .filter_map(|message| message.tool_results.as_ref())
            .flatten()
            .map(|result| result.status)
            .collect();
        assert_eq!(statuses, [Some(baiji_agent::ToolStatus::DeniedByPolicy); 3]);
    }

    #[tokio::test]
    async fn zero_auto_budget_does_not_record_input_or_contact_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(TodoScriptProvider {
            never_done: true,
            calls: std::sync::atomic::AtomicU32::new(0),
        });
        let (session, _) = todo_harness(provider.clone(), dir.path());
        let error = run_auto(
            &session,
            "limited",
            &mut Output::quiet(),
            CancellationToken::new(),
            0,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("turn budget exhausted"));
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(session.history().await.is_empty());
    }

    #[tokio::test]
    async fn auto_budget_limits_the_final_run_to_remaining_turns() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(TodoScriptProvider {
            never_done: true,
            calls: std::sync::atomic::AtomicU32::new(0),
        });
        let (session, _) = todo_harness(provider.clone(), dir.path());
        // 代理即使在最后一轮仍请求工具，整个接力链也不能再调用第 4 次模型。
        let error = run_auto(
            &session,
            "limited",
            &mut Output::quiet(),
            CancellationToken::new(),
            3,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("达到最大迭代次数 (1)"));
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_run_auto_stops_at_turn_cap() {
        let dir = tempfile::tempdir().unwrap();
        let (session, todos) = todo_harness(
            std::sync::Arc::new(TodoScriptProvider {
                never_done: true,
                calls: std::sync::atomic::AtomicU32::new(0),
            }),
            dir.path(),
        );

        let outcome = run_auto(
            &session,
            "无限任务",
            &mut Output::quiet(),
            CancellationToken::new(),
            4,
        )
        .await
        .unwrap();

        // 2 次 run × 2 轮 = 4 轮触顶停止；todo 仍有未完成项
        assert_eq!(outcome.turns, 4);
        assert!(todos.has_open());
        let relay_count = session
            .history()
            .await
            .iter()
            .filter(|m| m.content == baiji_harness::AUTO_CONTINUE_PROMPT)
            .count();
        assert_eq!(relay_count, 1, "only one relay before the cap");
    }

    #[test]
    fn test_format_session_groups() {
        let mk = |id: &str, project: Option<&str>, created: &str| baiji_harness::SessionMeta {
            id: id.into(),
            parent_id: None,
            created_at: created.into(),
            title: Some(format!("t-{id}")),
            project: project.map(str::to_string),
        };
        let sessions = vec![
            mk("old", None, "2026-01-01T10:00:00+00:00"),
            mk("b1", Some("beta-2222"), "2026-04-01T10:00:00+00:00"),
            mk("a1", Some("alpha-1111"), "2026-02-01T10:00:00+00:00"),
        ];
        let groups = baiji_app::SessionGroup::from_sessions(sessions, Some("alpha-1111"));
        let out = format_session_groups(&groups, &Default::default());
        // 当前项目组在最前，附标注；旧会话组殿后
        let alpha_pos = out.find("alpha-1111（当前项目）").unwrap();
        let beta_pos = out.find("beta-2222").unwrap();
        let legacy_pos = out.find("未记录项目").unwrap();
        assert!(alpha_pos < beta_pos && beta_pos < legacy_pos, "{out}");
        assert!(out.contains("a1"), "{out}");
        assert!(out.contains("t-old"), "{out}");
    }

    #[test]
    fn test_exit_codes() {
        let ok = Outcome::default();
        assert_eq!(ok.exit_code(), 0);
        let denied = Outcome {
            denied_tools: 1,
            ..Default::default()
        };
        assert_eq!(denied.exit_code(), 2);
        // 中断优先
        let cancelled = Outcome {
            cancelled: true,
            denied_tools: 1,
            ..Default::default()
        };
        assert_eq!(cancelled.exit_code(), 130);
    }
}
