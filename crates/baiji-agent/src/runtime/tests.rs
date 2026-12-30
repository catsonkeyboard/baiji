use super::*;
use crate::runtime::helpers::{
    CANCELLED_BY_USER, ELIDED_NOTE, SKIPPED_BY_STEERING, STEER_SUFFIX, elide_old_tool_results,
    retry_delay, steer_last_user,
};
use crate::tool::{AgentTool, ToolOutput};
use async_trait::async_trait;
use baiji_ai::{ChatResponse, Protocol, StreamChunk, ToolResult};
use futures::StreamExt;

// ===== verbosity steer =====

/// 记录每次请求消息与工具定义的捕获型 Provider
struct CapturingProvider {
    requests: std::sync::Mutex<Vec<Vec<Message>>>,
    tool_names: std::sync::Mutex<Vec<Vec<String>>>,
    /// true = 每轮都发工具调用（跑满预算），用于收尾提醒类测试
    always_tool: bool,
}

#[async_trait]
impl Provider for CapturingProvider {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
        self.requests.lock().unwrap().push(request.messages.clone());
        self.tool_names.lock().unwrap().push(
            request
                .tools
                .iter()
                .flatten()
                .map(|t| t.name.clone())
                .collect(),
        );
        let chunks: Vec<Result<StreamChunk>> = if self.always_tool {
            vec![
                Ok(StreamChunk::ToolCallStart {
                    id: "t1".into(),
                    name: "unknown".into(),
                }),
                Ok(StreamChunk::ToolCallArguments {
                    id: "t1".into(),
                    arguments: "{}".into(),
                }),
                Ok(StreamChunk::Done),
            ]
        } else {
            vec![Ok(StreamChunk::Content("ok".into())), Ok(StreamChunk::Done)]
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

#[test]
fn test_retry_delay_exponential_with_cap() {
    let base = Duration::from_millis(500);
    let cap = Duration::from_millis(30_000);
    // 指数退避：500ms → 1s → 2s → 4s
    assert_eq!(retry_delay(base, 0, cap, None), Duration::from_millis(500));
    assert_eq!(
        retry_delay(base, 1, cap, None),
        Duration::from_millis(1_000)
    );
    assert_eq!(
        retry_delay(base, 2, cap, None),
        Duration::from_millis(2_000)
    );
    assert_eq!(
        retry_delay(base, 3, cap, None),
        Duration::from_millis(4_000)
    );
    // 封顶：2^6×500 = 32s > 30s cap
    assert_eq!(retry_delay(base, 6, cap, None), cap);
    // 服务端 Retry-After 优先，但同样受上限约束
    assert_eq!(
        retry_delay(base, 0, cap, Some(Duration::from_secs(2))),
        Duration::from_secs(2)
    );
    assert_eq!(
        retry_delay(base, 0, cap, Some(Duration::from_secs(120))),
        cap
    );
}

#[test]
fn test_steer_last_user_targets_last_user_only() {
    let mut msgs = vec![
        Message::user("q1"),
        Message::assistant("a1"),
        Message::user("q2"),
        Message::assistant("a2"),
    ];
    steer_last_user(&mut msgs);
    assert_eq!(msgs[0].content, "q1");
    assert_eq!(msgs[2].content.strip_suffix(STEER_SUFFIX), Some("q2"));

    // 无 user 消息：不注入
    let mut none = vec![Message::system("s"), Message::assistant("a")];
    steer_last_user(&mut none);
    assert_eq!(none[0].content, "s");
}

#[tokio::test]
async fn test_verbosity_steer_injects_into_request_copy_only() {
    let provider = Arc::new(CapturingProvider {
        requests: std::sync::Mutex::new(Vec::new()),
        tool_names: std::sync::Mutex::new(Vec::new()),
        always_tool: false,
    });
    let runtime = AgentRuntime::new(provider.clone()).with_verbosity_steer(true);
    let mut history = vec![Message::user("原始问题")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

    runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await
        .unwrap();

    // 请求副本：最后一条 user 消息带恒定后缀
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let last_user = requests[0]
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .unwrap();
        assert_eq!(
            last_user.content.strip_suffix(STEER_SUFFIX),
            Some("原始问题")
        );
    }
    // 会话历史未被污染（注入不持久化、不进上下文）
    assert_eq!(history[0].content, "原始问题");

    // 第二轮：后缀落在新的最后一条 user 消息上，旧 user 消息保持干净
    history.push(Message::user("第二个问题"));
    runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await
        .unwrap();
    {
        let requests = provider.requests.lock().unwrap();
        let users: Vec<&Message> = requests[1]
            .iter()
            .filter(|m| m.role == Role::User)
            .collect();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].content, "原始问题");
        assert_eq!(
            users[1].content.strip_suffix(STEER_SUFFIX),
            Some("第二个问题")
        );
    }
    assert_eq!(history[0].content, "原始问题");
    assert_eq!(history[2].content, "第二个问题");
}

#[tokio::test]
async fn test_verbosity_steer_disabled_by_default() {
    let provider = Arc::new(CapturingProvider {
        requests: std::sync::Mutex::new(Vec::new()),
        tool_names: std::sync::Mutex::new(Vec::new()),
        always_tool: false,
    });
    let runtime = AgentRuntime::new(provider.clone());
    let mut history = vec![Message::user("q")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert!(!requests[0].iter().any(|m| m.content.contains(STEER_SUFFIX)));
}
use baiji_telemetry::RecordingTelemetry;
use std::sync::atomic::{AtomicUsize, Ordering};

// ===== Mock Provider：按预设脚本吐流式块 =====

#[derive(Clone)]
enum Script {
    ToolThenAnswer {
        tool_id: &'static str,
        tool_name: &'static str,
        args: &'static str,
        answer: &'static str,
    },
    AnswerOnly(&'static str),
    /// 第一轮一次返回三个工具调用，之后直接回答
    ThreeToolsThenAnswer,
    /// 每一轮都返回工具调用（用于触发 max_turns）
    AlwaysTool,
    /// 第一轮：工具参数在 max_tokens 处被截断；之后直接回答
    TruncatedToolThenAnswer,
    /// 最终答案在 max_tokens 处被截断（无工具调用）
    TruncatedAnswer(&'static str),
}

fn tool_call_chunks(id: &str) -> Vec<Result<StreamChunk>> {
    vec![
        Ok(StreamChunk::ToolCallStart {
            id: id.to_string(),
            name: "append".to_string(),
        }),
        Ok(StreamChunk::ToolCallArguments {
            id: id.to_string(),
            arguments: r#"{"text":"x"}"#.to_string(),
        }),
    ]
}

struct MockProvider {
    script: Script,
    calls: AtomicUsize,
}

impl MockProvider {
    fn new(script: Script) -> Self {
        Self {
            script,
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl Provider for MockProvider {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let n = self.calls.load(Ordering::SeqCst);
        let chunks: Vec<Result<StreamChunk>> = match &self.script {
            Script::ToolThenAnswer {
                tool_id,
                tool_name,
                args,
                answer,
            } => {
                if n == 1 {
                    vec![
                        Ok(StreamChunk::Content("Let me check.".into())),
                        Ok(StreamChunk::ToolCallStart {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                        }),
                        Ok(StreamChunk::ToolCallArguments {
                            id: tool_id.to_string(),
                            arguments: args.to_string(),
                        }),
                        Ok(StreamChunk::Done),
                    ]
                } else {
                    vec![
                        Ok(StreamChunk::Content(answer.to_string())),
                        Ok(StreamChunk::Done),
                    ]
                }
            }
            Script::AnswerOnly(text) => vec![
                Ok(StreamChunk::Content(text.to_string())),
                Ok(StreamChunk::Done),
            ],
            Script::TruncatedAnswer(text) => vec![
                Ok(StreamChunk::Content(text.to_string())),
                Ok(StreamChunk::Stop(StopReason::MaxTokens)),
                Ok(StreamChunk::Done),
            ],
            Script::ThreeToolsThenAnswer => {
                if n == 1 {
                    let mut chunks = Vec::new();
                    for id in ["a", "b", "c"] {
                        chunks.extend(tool_call_chunks(id));
                    }
                    chunks.push(Ok(StreamChunk::Done));
                    chunks
                } else {
                    vec![
                        Ok(StreamChunk::Content("done".to_string())),
                        Ok(StreamChunk::Done),
                    ]
                }
            }
            Script::TruncatedToolThenAnswer => {
                if n == 1 {
                    vec![
                        Ok(StreamChunk::ToolCallStart {
                            id: "t1".to_string(),
                            name: "append".to_string(),
                        }),
                        Ok(StreamChunk::ToolCallArguments {
                            id: "t1".to_string(),
                            arguments: r#"{"text":"cut of"#.to_string(),
                        }),
                        Ok(StreamChunk::Stop(StopReason::MaxTokens)),
                        Ok(StreamChunk::Done),
                    ]
                } else {
                    vec![
                        Ok(StreamChunk::Content("done".to_string())),
                        Ok(StreamChunk::Done),
                    ]
                }
            }
            Script::AlwaysTool => {
                let mut chunks = tool_call_chunks(&format!("t{n}"));
                chunks.push(Ok(StreamChunk::Done));
                chunks
            }
        };
        Ok(futures::stream::iter(chunks).boxed())
    }

    fn protocol(&self) -> Protocol {
        Protocol::Anthropic
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        "mock"
    }
}

// ===== 测试工具 =====

struct AppendTool;

#[async_trait]
impl AgentTool for AppendTool {
    fn name(&self) -> &str {
        "append"
    }
    fn description(&self) -> &str {
        "append text"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        Ok(ToolOutput::ok(format!(
            "appended:{}",
            args["text"].as_str().unwrap_or("")
        )))
    }
}

fn runtime_with(provider: MockProvider) -> AgentRuntime {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(AppendTool));
    AgentRuntime::new(Arc::new(provider)).with_tools(tools)
}

#[test]
fn test_thinking_level_builder_and_hot_swap() {
    use baiji_ai::ThinkingLevel;
    let runtime = runtime_with(MockProvider::new(Script::AnswerOnly("ok")));
    assert_eq!(runtime.thinking(), None, "default off");
    let runtime = runtime.with_thinking(Some(ThinkingLevel::High));
    assert_eq!(runtime.thinking(), Some(ThinkingLevel::High));
    // 热切换（TUI /thinking 路径）：&self 即可修改，下一次请求生效
    runtime.set_thinking(Some(ThinkingLevel::Minimal));
    assert_eq!(runtime.thinking(), Some(ThinkingLevel::Minimal));
    runtime.set_thinking(None);
    assert_eq!(runtime.thinking(), None);
}

#[test]
fn test_context_budget_getter_matches_setter() {
    let runtime = runtime_with(MockProvider::new(Script::AnswerOnly("ok")));
    assert_eq!(runtime.context_budget(), 0, "默认 0 = 不限");
    runtime.set_context_budget(48_000);
    assert_eq!(runtime.context_budget(), 48_000);
}

#[tokio::test]
async fn test_wrapup_notice_on_last_two_turns_request_copy_only() {
    // 每轮都调工具 → 跑满预算；捕获每次请求断言倒计时提醒
    let provider = Arc::new(CapturingProvider {
        requests: std::sync::Mutex::new(Vec::new()),
        tool_names: std::sync::Mutex::new(Vec::new()),
        always_tool: true,
    });
    let runtime = AgentRuntime::new(provider.clone()).with_limits(3, 8192);

    let mut messages = vec![Message::user("hi")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await;
    assert!(
        result.is_err(),
        "always-tool script must exhaust the budget"
    );

    let requests = provider.requests.lock().unwrap();
    assert!(requests.len() >= 3, "{}", requests.len());
    // 倒计时 1 轮：提醒收尾
    assert!(
        requests[requests.len() - 2]
            .iter()
            .any(|m| m.content.contains("ONE turn left")),
        "penultimate turn carries the wrap-up warning"
    );
    // 最后一轮：只作答不调工具
    assert!(
        requests
            .last()
            .unwrap()
            .iter()
            .any(|m| m.content.contains("FINAL TURN")),
        "final turn carries the answer-now notice"
    );
    // 非告急轮不注入
    assert!(
        !requests[0]
            .iter()
            .any(|m| m.content.contains("system notice"))
    );
    // 仅请求副本：会话历史不含提醒（也不落盘）
    assert!(!messages.iter().any(|m| m.content.contains("system notice")));
}

// ===== 计划模式 =====

#[tokio::test]
async fn test_plan_mode_denies_non_readonly_tool() {
    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "planned",
    });
    let runtime = runtime_with(provider).with_plan_mode(true);

    let mut messages = vec![Message::user("hi")];
    let events = drive(&runtime, &mut messages).await;

    // 工具被计划模式门控拒绝（is_error 结果回传，循环继续到最终答案）
    let result = &messages[2].tool_results.as_ref().unwrap()[0];
    assert_eq!(result.status, Some(crate::ToolStatus::DeniedByPolicy));
    assert!(result.content.contains("[Plan mode]"), "{}", result.content);
    assert_eq!(messages.last().unwrap().content, "planned");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolFinished { is_error: true, .. }))
    );
}

#[tokio::test]
async fn test_plan_mode_filters_tool_definitions_and_hot_toggles() {
    struct NamedTool(&'static str);
    #[async_trait]
    impl AgentTool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    let provider = Arc::new(CapturingProvider {
        requests: std::sync::Mutex::new(Vec::new()),
        tool_names: std::sync::Mutex::new(Vec::new()),
        always_tool: false,
    });
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(NamedTool("append"))); // 白名单外
    tools.register(Arc::new(NamedTool("read"))); // 白名单内
    let runtime = AgentRuntime::new(provider.clone())
        .with_tools(tools)
        .with_plan_mode(true);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let steering = SteeringQueue::new();
    let mut messages = vec![Message::user("plan this")];
    runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &steering,
        )
        .await
        .unwrap();
    {
        let names = provider.tool_names.lock().unwrap();
        assert_eq!(names[0], vec!["read"], "plan mode hides non-readonly tools");
    }

    // 热切换关闭（TUI Enter 执行计划路径）：下一次请求恢复全量定义
    runtime.set_plan_mode(false);
    messages.push(Message::user("execute"));
    runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &steering,
        )
        .await
        .unwrap();
    let names = provider.tool_names.lock().unwrap();
    assert_eq!(
        names[1],
        vec!["append", "read"],
        "registration order restored"
    );
}

#[tokio::test]
async fn test_plan_mode_denies_before_hook_gate() {
    // 门控顺序回归：计划模式拒绝必须发生在 hook 门控之前
    //（不该为注定被拒的调用咨询 hook / 弹 HITL 确认）
    struct RecordingHook(std::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl crate::hooks::Hook for RecordingHook {
        fn name(&self) -> &str {
            "recording"
        }
        async fn on_tool_call(
            &self,
            name: &str,
            _args: &serde_json::Value,
        ) -> anyhow::Result<crate::HookDecision> {
            self.0.lock().unwrap().push(name.to_string());
            Ok(crate::HookDecision::Proceed)
        }
    }

    let seen = Arc::new(RecordingHook(std::sync::Mutex::new(Vec::new())));
    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "planned",
    });
    let mut hooks = HookRegistry::new();
    hooks.register(seen.clone());
    let runtime = runtime_with(provider)
        .with_hooks(hooks)
        .with_plan_mode(true);

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    assert!(
        seen.0.lock().unwrap().is_empty(),
        "plan-mode denial must short-circuit before the hook gate"
    );
    let result = &messages[2].tool_results.as_ref().unwrap()[0];
    assert!(result.content.contains("[Plan mode]"));
}

// ===== 并行工具编排 =====

/// 第一轮发两个指定名字的工具调用，第二轮给最终答案
struct TwoCallsProvider {
    names: [&'static str; 2],
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for TwoCallsProvider {
    async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }
    async fn chat_stream(
        &self,
        _: ChatRequest,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let chunks: Vec<anyhow::Result<StreamChunk>> = if n == 1 {
            let mut v = Vec::new();
            for (i, name) in self.names.iter().enumerate() {
                v.push(Ok(StreamChunk::ToolCallStart {
                    id: format!("t{i}"),
                    name: name.to_string(),
                }));
                v.push(Ok(StreamChunk::ToolCallArguments {
                    id: format!("t{i}"),
                    arguments: "{}".to_string(),
                }));
            }
            v.push(Ok(StreamChunk::Done));
            v
        } else {
            vec![
                Ok(StreamChunk::Content("done".into())),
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

/// 探针工具：并发时两个探针在 barrier 相遇；串行时各自超时（overlap 恒 false）
struct BarrierProbe {
    name: &'static str,
    barrier: Arc<tokio::sync::Barrier>,
    overlap: Arc<std::sync::atomic::AtomicBool>,
    parallel: bool,
    /// 单独等待 barrier 的超时（并行相遇在毫秒级；串行路径靠超时放行）
    wait_ms: u64,
}

#[async_trait]
impl AgentTool for BarrierProbe {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "probe"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    fn parallel(&self) -> bool {
        self.parallel
    }
    async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
        let met = tokio::time::timeout(
            std::time::Duration::from_millis(self.wait_ms),
            self.barrier.wait(),
        )
        .await
        .is_ok();
        if met {
            self.overlap.store(true, Ordering::Relaxed);
        }
        Ok(ToolOutput::ok(format!("{} met={met}", self.name)))
    }
}

#[tokio::test]
async fn test_parallel_tools_run_concurrently() {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let overlap = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(BarrierProbe {
        name: "probe_a",
        barrier: barrier.clone(),
        overlap: overlap.clone(),
        parallel: true,
        wait_ms: 2000,
    }));
    tools.register(Arc::new(BarrierProbe {
        name: "probe_b",
        barrier,
        overlap: overlap.clone(),
        parallel: true,
        wait_ms: 2000,
    }));
    let runtime = AgentRuntime::new(Arc::new(TwoCallsProvider {
        names: ["probe_a", "probe_b"],
        calls: AtomicUsize::new(0),
    }))
    .with_tools(tools);

    let mut history = vec![Message::user("go")];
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
    assert_eq!(answer, "done");

    assert!(
        overlap.load(Ordering::Relaxed),
        "two parallel-capable tools in one turn must run concurrently"
    );
    // 结果按原 id 顺序配对（tool_use/tool_result 稳定）
    let results_msg = history.iter().find(|m| m.tool_results.is_some()).unwrap();
    let results = results_msg.tool_results.as_ref().unwrap();
    assert_eq!(results[0].tool_call_id, "t0");
    assert_eq!(results[1].tool_call_id, "t1");
    assert!(results[0].content.contains("probe_a"));
    assert!(results[1].content.contains("probe_b"));
}

#[tokio::test]
async fn serial_tool_never_overlaps_its_parallel_neighbor() {
    // 串行工具需要等相邻并发组完成后才能开始。
    use std::sync::atomic::{AtomicUsize as AU, Ordering as O};

    struct Tracker {
        name: &'static str,
        parallel: bool,
        active: Arc<AU>,
        max_active: Arc<AU>,
    }

    #[async_trait]
    impl AgentTool for Tracker {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "tracker"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn parallel(&self) -> bool {
            self.parallel
        }
        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            let n = self.active.fetch_add(1, O::SeqCst) + 1;
            self.max_active.fetch_max(n, O::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active.fetch_sub(1, O::SeqCst);
            Ok(ToolOutput::ok(self.name))
        }
    }

    let active = Arc::new(AU::new(0));
    let max_active = Arc::new(AU::new(0));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(Tracker {
        name: "para",
        parallel: true,
        active: active.clone(),
        max_active: max_active.clone(),
    }));
    tools.register(Arc::new(Tracker {
        name: "seq",
        parallel: false,
        active,
        max_active: max_active.clone(),
    }));
    let runtime = AgentRuntime::new(Arc::new(TwoCallsProvider {
        names: ["para", "seq"],
        calls: AtomicUsize::new(0),
    }))
    .with_tools(tools);

    let mut history = vec![Message::user("go")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        max_active.load(O::SeqCst),
        1,
        "mixed turn must fall back to sequential execution"
    );
    let results_msg = history.iter().find(|m| m.tool_results.is_some()).unwrap();
    assert_eq!(results_msg.tool_results.as_ref().unwrap().len(), 2);
}

async fn drive(runtime: &AgentRuntime, messages: &mut Vec<Message>) -> Vec<AgentEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let steering = SteeringQueue::new();
    let handle = tokio::spawn(async move {
        let mut collected = Vec::new();
        while let Some(event) = rx.recv().await {
            collected.push(event);
        }
        collected
    });
    runtime
        .run(
            "You are a test agent.",
            messages,
            &tx,
            &CancellationToken::new(),
            &steering,
        )
        .await
        .unwrap();
    drop(tx);
    handle.await.unwrap()
}

#[tokio::test]
async fn test_tool_loop_and_message_history() {
    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"hello"}"#,
        answer: "All done.",
    });
    let runtime = runtime_with(provider);

    let mut messages = vec![Message::user("run the tool")];
    let events = drive(&runtime, &mut messages).await;

    // 消息历史：user + assistant(tool_calls) + tool + assistant(final)
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].tool_calls.as_ref().unwrap()[0].name, "append");
    assert_eq!(messages[2].role, Role::Tool);
    assert_eq!(
        messages[2].tool_results.as_ref().unwrap()[0].content,
        "appended:hello"
    );
    assert_eq!(messages[3].content, "All done.");

    // 事件序列
    let kinds: Vec<_> = events.iter().map(|e| e.kind()).collect();
    assert!(kinds.contains(&"text_delta"));
    assert!(kinds.contains(&"tool_started"));
    assert!(kinds.contains(&"tool_finished"));
    assert!(kinds.contains(&"run_completed"));
}

#[tokio::test]
async fn test_answer_only_single_turn() {
    let provider = MockProvider::new(Script::AnswerOnly("直接回答"));
    let runtime = runtime_with(provider);

    let mut messages = vec![Message::user("hi")];
    let events = drive(&runtime, &mut messages).await;

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].content, "直接回答");
    assert_eq!(events.last().unwrap().kind(), "run_completed");
}

#[tokio::test]
async fn test_hook_denies_tool() {
    struct DenyHook;

    #[async_trait]
    impl crate::Hook for DenyHook {
        fn name(&self) -> &str {
            "deny-append"
        }
        async fn on_tool_call(
            &self,
            _name: &str,
            _args: &serde_json::Value,
        ) -> Result<crate::HookDecision> {
            Ok(crate::HookDecision::Deny("not allowed".to_string()))
        }
    }

    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "ok",
    });
    let mut hooks = HookRegistry::new();
    hooks.register(Arc::new(DenyHook));
    let runtime = runtime_with(provider).with_hooks(hooks);

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    assert_eq!(
        messages[2].tool_results.as_ref().unwrap()[0].status,
        Some(crate::ToolStatus::DeniedByHook)
    );
    // 工具结果被替换为 Deny 文案，但循环继续并给出最终答案
    assert!(
        messages[2].tool_results.as_ref().unwrap()[0]
            .content
            .contains("[Denied by hook]")
    );
    assert_eq!(messages[3].content, "ok");
}

#[tokio::test]
async fn test_cancel_interrupts() {
    struct PendingProvider {
        before_headers: bool,
    }

    #[async_trait]
    impl Provider for PendingProvider {
        async fn chat(&self, _: ChatRequest) -> Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
            if self.before_headers {
                std::future::pending::<()>().await;
            }
            // 永不结束的流，等待被取消
            Ok(futures::stream::pending().boxed())
        }
        fn protocol(&self) -> Protocol {
            Protocol::Anthropic
        }
        fn model(&self) -> &str {
            "mock"
        }
        fn provider_name(&self) -> &str {
            "mock"
        }
    }

    for before_headers in [true, false] {
        let runtime = AgentRuntime::new(Arc::new(PendingProvider { before_headers }));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let steering = SteeringQueue::new();

        let mut messages = vec![Message::user("hi")];
        tokio::spawn({
            let cancel = cancel.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                cancel.cancel();
            }
        });

        let answer = tokio::time::timeout(
            Duration::from_secs(2),
            runtime.run("sys", &mut messages, &tx, &cancel, &steering),
        )
        .await
        .expect("cancellation must interrupt opening the stream as well as reading it")
        .unwrap();
        assert_eq!(answer, "");
        // 取消只以 Interrupted 结束：再补一个 RunCompleted 会让 UI 把
        // 「Esc 后补发的新 run」误判为已结束
        assert_eq!(terminal_event_kinds(&mut rx), vec!["interrupted"]);
    }
}

#[tokio::test]
async fn test_completed_run_emits_a_single_run_completed() {
    let runtime = runtime_with(MockProvider::new(Script::AnswerOnly("ok")));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut messages = vec![Message::user("hi")];
    let answer = runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await
        .unwrap();
    assert_eq!(answer, "ok");
    assert_eq!(terminal_event_kinds(&mut rx), vec!["run_completed"]);
}

/// 一次 run 发出的结束事件（RunCompleted / RunFailed / Interrupted），按顺序
fn terminal_event_kinds(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if matches!(
            event,
            AgentEvent::RunCompleted { .. }
                | AgentEvent::RunFailed { .. }
                | AgentEvent::Interrupted
        ) {
            kinds.push(event.kind());
        }
    }
    kinds
}

#[tokio::test]
async fn lifecycle_hook_errors_emit_exactly_one_failure() {
    struct FailingHook {
        fail_start: bool,
    }
    #[async_trait]
    impl crate::Hook for FailingHook {
        fn name(&self) -> &str {
            "failing-hook"
        }
        async fn on_run_start(&self, _: &str) -> Result<()> {
            anyhow::ensure!(!self.fail_start, "start failed");
            Ok(())
        }
        async fn on_run_end(&self, _: &str) -> Result<()> {
            anyhow::bail!("end failed")
        }
    }

    for fail_start in [false, true] {
        let mut hooks = HookRegistry::new();
        hooks.register(Arc::new(FailingHook { fail_start }));
        let runtime = runtime_with(MockProvider::new(Script::AnswerOnly("ok"))).with_hooks(hooks);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut history = vec![Message::user("hi")];
        let error = runtime
            .run(
                "sys",
                &mut history,
                &tx,
                &CancellationToken::new(),
                &SteeringQueue::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            if fail_start {
                "start failed"
            } else {
                "end failed"
            }
        );
        assert_eq!(terminal_event_kinds(&mut rx), ["run_failed"]);
        assert_eq!(history.len(), if fail_start { 1 } else { 2 });
    }
}

#[tokio::test]
async fn test_steering_injected_between_turns() {
    // 第一轮带工具调用，第二轮直接回答
    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "steered answer",
    });
    let runtime = runtime_with(provider);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let steering = SteeringQueue::new();
    steering.push("stop and answer directly");

    let mut messages = vec![Message::user("hi")];
    runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &steering,
        )
        .await
        .unwrap();
    drop(tx);

    // steering 消息被注入到持久化历史（user 消息）
    let steered = messages
        .iter()
        .any(|m| m.role == Role::User && m.content == "stop and answer directly");
    assert!(steered, "steering message should be persisted");

    // 事件流以 run_completed 收尾
    let mut kinds = Vec::new();
    while let Some(event) = rx.recv().await {
        kinds.push(event.kind());
    }
    assert_eq!(kinds.last(), Some(&"run_completed"));
}

#[tokio::test]
async fn test_steering_skipped_tools_still_get_results() {
    /// 执行时模拟用户插话：向 steering 队列推入一条消息
    struct SteeringTool(Arc<SteeringQueue>);

    #[async_trait]
    impl AgentTool for SteeringTool {
        fn name(&self) -> &str {
            "append"
        }
        fn description(&self) -> &str {
            "append text"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            self.0.push("change of plan");
            Ok(ToolOutput::ok("appended:x"))
        }
    }

    let steering = Arc::new(SteeringQueue::new());
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(SteeringTool(steering.clone())));
    let runtime = AgentRuntime::new(Arc::new(MockProvider::new(Script::ThreeToolsThenAnswer)))
        .with_tools(tools);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

    let mut messages = vec![Message::user("hi")];
    runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &steering,
        )
        .await
        .unwrap();

    let call_ids: Vec<String> = messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|c| c.id.clone())
        .collect();
    let results: Vec<&ToolResult> = messages
        .iter()
        .filter_map(|m| m.tool_results.as_ref())
        .flatten()
        .collect();
    let result_ids: Vec<String> = results.iter().map(|r| r.tool_call_id.clone()).collect();

    assert_eq!(call_ids, vec!["a", "b", "c"]);
    assert_eq!(result_ids, call_ids, "every tool_call needs a tool_result");
    assert!(results[0].content.starts_with("appended:"));
    assert_eq!(results[1].status, Some(crate::ToolStatus::Skipped));
    assert_eq!(results[1].content, SKIPPED_BY_STEERING);
    assert_eq!(results[2].content, SKIPPED_BY_STEERING);
}

#[tokio::test]
async fn test_truncated_tool_args_are_not_executed() {
    static EXECUTED: AtomicUsize = AtomicUsize::new(0);
    struct CountingTool;

    #[async_trait]
    impl AgentTool for CountingTool {
        fn name(&self) -> &str {
            "append"
        }
        fn description(&self) -> &str {
            "append text"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            EXECUTED.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok("ran"))
        }
    }

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(CountingTool));
    let runtime = AgentRuntime::new(Arc::new(MockProvider::new(Script::TruncatedToolThenAnswer)))
        .with_tools(tools);

    let mut messages = vec![Message::user("hi")];
    let events = drive(&runtime, &mut messages).await;

    assert_eq!(
        EXECUTED.load(Ordering::SeqCst),
        0,
        "must not run with `{{}}`"
    );
    let result = &messages[2].tool_results.as_ref().unwrap()[0];
    assert_eq!(result.tool_call_id, "t1");
    assert!(result.content.contains("NOT executed"));
    assert!(result.content.contains("max_tokens"));
    // 历史中的参数仍是合法对象，UI 收到错误结果，运行继续到最终答案
    assert!(
        messages[1].tool_calls.as_ref().unwrap()[0]
            .arguments
            .is_object()
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolFinished { is_error: true, .. }))
    );
    assert_eq!(messages.last().unwrap().content, "done");
}

#[tokio::test]
async fn test_cancel_interrupts_running_tool() {
    struct SlowTool;

    #[async_trait]
    impl AgentTool for SlowTool {
        fn name(&self) -> &str {
            "append"
        }
        fn description(&self) -> &str {
            "slow"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(ToolOutput::ok("never"))
        }
    }

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(SlowTool));
    let runtime = AgentRuntime::new(Arc::new(MockProvider::new(Script::ThreeToolsThenAnswer)))
        .with_tools(tools);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });

    let mut messages = vec![Message::user("hi")];
    let started = std::time::Instant::now();
    let answer = runtime
        .run("sys", &mut messages, &tx, &cancel, &SteeringQueue::new())
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "tool was not interrupted"
    );
    assert_eq!(answer, "");

    // 三个调用都有结果：被中断的 + 两个未执行的
    let results = messages[2].tool_results.as_ref().unwrap();
    assert_eq!(results.len(), 3);
    assert!(
        results
            .iter()
            .all(|r| r.status == Some(crate::ToolStatus::Cancelled))
    );
    assert!(results.iter().all(|r| r.content == CANCELLED_BY_USER));
    assert_eq!(terminal_event_kinds(&mut rx), vec!["interrupted"]);
}

#[tokio::test]
async fn test_max_turns_does_not_duplicate_messages() {
    let runtime = runtime_with(MockProvider::new(Script::AlwaysTool)).with_limits(2, 4096);

    let mut messages = vec![Message::user("hi")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await;
    assert!(result.is_err());

    // user + 2 × (assistant + tool)；部分进度保留且不重复
    assert_eq!(messages.len(), 5);
    let mut ids: Vec<String> = messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|c| c.id.clone())
        .collect();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total, "tool_call ids must be unique");
}

#[tokio::test]
async fn test_telemetry_spans_emitted() {
    let provider = MockProvider::new(Script::AnswerOnly("ok"));
    let telemetry = RecordingTelemetry::new();
    let runtime = runtime_with(provider).with_telemetry(telemetry.shared());

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    let spans = telemetry.span_names();
    assert!(spans.contains(&"agent.run".to_string()));
    assert!(spans.contains(&"agent.turn".to_string()));
}

#[tokio::test]
async fn test_confirmation_gate_denies_tool() {
    struct StrictApprover;

    #[async_trait]
    impl crate::Approver for StrictApprover {
        async fn confirm(
            &self,
            _request: crate::ConfirmationRequest,
            _cancel: &CancellationToken,
        ) -> crate::ConfirmationDecision {
            crate::ConfirmationDecision::Deny("user said no".to_string())
        }
    }

    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "t1",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "ok",
    });
    let gate = crate::ConfirmationGate::new(vec!["append".to_string()], Arc::new(StrictApprover));
    let runtime = runtime_with(provider).with_confirmation(gate);

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    assert_eq!(
        messages[2].tool_results.as_ref().unwrap()[0].status,
        Some(crate::ToolStatus::DeniedByUser)
    );
    // 工具被用户拒绝，结果回传 Deny 文案，循环继续到最终答案
    assert!(
        messages[2].tool_results.as_ref().unwrap()[0]
            .content
            .contains("[Denied by user]")
    );
    assert_eq!(messages[3].content, "ok");
}

#[tokio::test]
async fn test_confirmation_allow_all_skips_reprompts() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct AllowAllApprover {
        prompts: AtomicUsize,
    }

    #[async_trait]
    impl crate::Approver for AllowAllApprover {
        async fn confirm(
            &self,
            _request: crate::ConfirmationRequest,
            _cancel: &CancellationToken,
        ) -> crate::ConfirmationDecision {
            self.prompts.fetch_add(1, Ordering::SeqCst);
            crate::ConfirmationDecision::AllowAll
        }
    }

    let provider = MockProvider::new(Script::ThreeToolsThenAnswer);
    let approver = Arc::new(AllowAllApprover {
        prompts: AtomicUsize::new(0),
    });
    let gate = crate::ConfirmationGate::new(vec!["append".to_string()], approver.clone());
    let runtime = runtime_with(provider).with_confirmation(gate);

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    // 工具正常执行（AllowAll 放行），且只询问一次
    assert_eq!(
        messages[2].tool_results.as_ref().unwrap()[0].content,
        "appended:x"
    );
    assert_eq!(approver.prompts.load(Ordering::SeqCst), 1);
    assert_eq!(messages[2].tool_results.as_ref().unwrap().len(), 3);

    // Same runtime and session, fresh run. Each batch should prompt exactly once.
    runtime.swap_provider(Arc::new(MockProvider::new(Script::ThreeToolsThenAnswer)));
    messages.push(Message::user("again"));
    drive(&runtime, &mut messages).await;
    assert_eq!(approver.prompts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_confirmation_request_carries_the_call_id() {
    struct RecordingApprover {
        requests: std::sync::Mutex<Vec<crate::ConfirmationRequest>>,
    }

    #[async_trait]
    impl crate::Approver for RecordingApprover {
        async fn confirm(
            &self,
            request: crate::ConfirmationRequest,
            _cancel: &CancellationToken,
        ) -> crate::ConfirmationDecision {
            self.requests.lock().unwrap().push(request);
            crate::ConfirmationDecision::Allow
        }
    }

    let provider = MockProvider::new(Script::ToolThenAnswer {
        tool_id: "call_42",
        tool_name: "append",
        args: r#"{"text":"x"}"#,
        answer: "ok",
    });
    let approver = Arc::new(RecordingApprover {
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let gate = crate::ConfirmationGate::new(vec!["append".to_string()], approver.clone());
    let runtime = runtime_with(provider).with_confirmation(gate);

    let mut messages = vec![Message::user("hi")];
    drive(&runtime, &mut messages).await;

    // 审批人拿到的是正在确认的那次调用的 id（serve 据此保证 tool_started 先于审批请求）
    let requests = approver.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].tool_name, "append");
    assert_eq!(requests[0].call_id.as_deref(), Some("call_42"));
}

/// 前 `failures` 次调用：先流出半截文本，再以给定 HTTP 状态失败；之后正常回答
struct FlakyProvider {
    status: u16,
    failures: usize,
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for FlakyProvider {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let chunks: Vec<Result<StreamChunk>> = if n < self.failures {
            vec![
                Ok(StreamChunk::Content("partial ".into())),
                Err(anyhow::Error::new(baiji_ai::ApiError {
                    provider: "mock",
                    status: self.status,
                    body: "{}".into(),
                    retry_after: Some(Duration::from_millis(1)),
                })),
            ]
        } else {
            vec![
                Ok(StreamChunk::Content("full answer".into())),
                Ok(StreamChunk::Done),
            ]
        };
        Ok(futures::stream::iter(chunks).boxed())
    }
    fn protocol(&self) -> Protocol {
        Protocol::Anthropic
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        "mock"
    }
}

#[tokio::test]
async fn test_retry_on_transient_status_resets_partial_stream() {
    let runtime = AgentRuntime::new(Arc::new(FlakyProvider {
        status: 503,
        failures: 1,
        calls: AtomicUsize::new(0),
    }));
    let mut messages = vec![Message::user("hi")];
    let events = drive(&runtime, &mut messages).await;

    assert_eq!(messages.last().unwrap().content, "full answer");
    // 半截文本作废的通知必须出现在重试的文本之前
    let restart = events
        .iter()
        .position(|e| matches!(e, AgentEvent::StreamRestarted))
        .expect("StreamRestarted emitted");
    let full = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "full answer"))
        .unwrap();
    assert!(restart < full);
}

#[tokio::test]
async fn test_no_retry_on_client_error() {
    let provider = Arc::new(FlakyProvider {
        status: 401,
        failures: 5,
        calls: AtomicUsize::new(0),
    });
    let runtime = AgentRuntime::new(provider.clone());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut messages = vec![Message::user("hi")];
    let result = runtime
        .run(
            "sys",
            &mut messages,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await;
    assert!(result.unwrap_err().to_string().contains("401"));
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "401 must not be retried"
    );
}

#[test]
fn test_elide_old_tool_results_keeps_recent_and_pairing() {
    let tool_msg = |id: &str, size: usize| Message {
        tool_results: Some(vec![ToolResult {
            status: None,
            tool_call_id: id.to_string(),
            content: "x".repeat(size),
        }]),
        ..Message::tool("")
    };
    let mut convo = vec![Message::system("sys"), Message::user("go")];
    for i in 0..5 {
        convo.push(Message::assistant(format!("step {i}")));
        convo.push(tool_msg(&format!("t{i}"), 5000));
    }
    convo.push(tool_msg("small", 10)); // 第 6 条工具消息，很小

    let before = convo.len();
    let freed = elide_old_tool_results(&mut convo, None);
    assert!(freed > 0);
    assert_eq!(convo.len(), before, "message count must not change");

    let contents: Vec<&str> = convo
        .iter()
        .filter_map(|m| m.tool_results.as_ref())
        .map(|r| r[0].content.as_str())
        .collect();
    // 6 条里最早 3 条被精简，最近 3 条原样
    assert!(contents[..3].iter().all(|c| *c == ELIDED_NOTE));
    assert!(contents[3..5].iter().all(|c| c.len() == 5000));
    assert_eq!(contents[5].len(), 10);
    // id 配对不变
    let ids: Vec<&str> = convo
        .iter()
        .filter_map(|m| m.tool_results.as_ref())
        .map(|r| r[0].tool_call_id.as_str())
        .collect();
    assert_eq!(ids, vec!["t0", "t1", "t2", "t3", "t4", "small"]);
    // 幂等
    assert_eq!(elide_old_tool_results(&mut convo, None), 0);
}

#[test]
fn test_elide_with_spill_is_reversible() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("ctx");
    // 生产同款 spill 实现（main.rs 注入的就是它）
    let spill: SpillFn =
        Arc::new(move |content: &str| baiji_context::spill_to_store(&store, content));
    let original = "meaningful old tool output\n".repeat(80); // 2.2KB
    let tool_msg = |id: &str, content: String| Message {
        tool_results: Some(vec![ToolResult {
            status: None,
            tool_call_id: id.to_string(),
            content,
        }]),
        ..Message::tool("")
    };
    let mut convo = vec![Message::system("sys"), Message::user("go")];
    convo.push(tool_msg("t0", original.clone()));
    // 凑满 KEEP_RECENT_TOOL_MESSAGES(3) 窗口，让 t0 落入精简区
    for id in ["t1", "t2", "t3"] {
        convo.push(tool_msg(id, "recent".into()));
    }

    let freed = elide_old_tool_results(&mut convo, Some(&spill));
    assert!(freed > 0);
    let stub = &convo[2].tool_results.as_ref().unwrap()[0].content;
    assert!(stub.starts_with("[ctx stub:"), "{stub}");
    assert!(stub.contains("ctx:"), "must carry recovery handle");
    // 原文可凭句柄逐字取回
    let handle = &stub[stub.find("ctx:").unwrap() + 4..][..16];
    let retrieved = std::fs::read_to_string(dir.path().join("ctx").join(handle)).unwrap();
    assert_eq!(retrieved, original);
    // 幂等：占位已小于阈值
    assert_eq!(elide_old_tool_results(&mut convo, Some(&spill)), 0);
}

#[tokio::test]
async fn test_truncated_final_answer_carries_marker() {
    let provider = Arc::new(MockProvider::new(Script::TruncatedAnswer(
        "这是一段被截断的回答",
    )));
    let runtime = AgentRuntime::new(provider).with_max_tokens(100);
    let mut history = vec![Message::user("问个长问题")];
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
    // 答案带明示标记（用户可见，模型下轮可续写）
    assert!(answer.contains("这是一段被截断的回答"), "{answer}");
    assert!(answer.contains("被截断"), "{answer}");
    assert!(answer.contains("max_tokens=100"), "{answer}");
    // 历史中的 assistant 消息同样携带标记
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].content, answer);

    // 正常完成的答案不带标记
    let provider = Arc::new(MockProvider::new(Script::AnswerOnly("正常回答")));
    let runtime = AgentRuntime::new(provider);
    let mut history = vec![Message::user("q")];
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
    assert_eq!(answer, "正常回答");
}

// ===== 健壮性：空响应 / 截断续写 / 文本信封 / 工具名纠错 / 参数纠正 / 收尾 steering =====

/// 按顺序返回预设响应、并记录每次请求的捕获型 Provider
struct SeqProvider {
    responses: std::sync::Mutex<std::collections::VecDeque<Vec<StreamChunk>>>,
    requests: std::sync::Mutex<Vec<Vec<Message>>>,
    /// 第一次被调用时向该队列推一条 steering（模拟用户在最终回答流式期间插话）
    steer_on_first: Option<(Arc<SteeringQueue>, &'static str)>,
}

impl SeqProvider {
    fn new(responses: Vec<Vec<StreamChunk>>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
            requests: std::sync::Mutex::new(Vec::new()),
            steer_on_first: None,
        }
    }
}

#[async_trait]
impl Provider for SeqProvider {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
        let first = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.messages.clone());
            requests.len() == 1
        };
        if first && let Some((queue, text)) = &self.steer_on_first {
            queue.push(*text);
        }
        let chunks = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| vec![StreamChunk::Done]);
        Ok(futures::stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
    fn protocol(&self) -> Protocol {
        Protocol::Anthropic
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        "mock"
    }
}

fn text(s: &str) -> Vec<StreamChunk> {
    vec![StreamChunk::Content(s.to_string()), StreamChunk::Done]
}

fn call(id: &str, name: &str, args: &str) -> Vec<StreamChunk> {
    vec![
        StreamChunk::ToolCallStart {
            id: id.to_string(),
            name: name.to_string(),
        },
        StreamChunk::ToolCallArguments {
            id: id.to_string(),
            arguments: args.to_string(),
        },
        StreamChunk::Done,
    ]
}

async fn run_seq(
    provider: Arc<SeqProvider>,
    tools: ToolRegistry,
    steering: &SteeringQueue,
) -> (Result<String>, Vec<Message>) {
    let runtime = AgentRuntime::new(provider).with_tools(tools);
    let mut history = vec![Message::user("q")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            steering,
        )
        .await;
    (result, history)
}

fn append_tools() -> ToolRegistry {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(AppendTool));
    tools
}

#[tokio::test]
async fn interleaved_call_fragments_are_joined_by_id_in_start_order() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::ToolCallStart {
                id: "a".into(),
                name: "append".into(),
            },
            StreamChunk::ToolCallArguments {
                id: "a".into(),
                arguments: r#"{"text":"#.into(),
            },
            StreamChunk::ToolCallStart {
                id: "b".into(),
                name: "append".into(),
            },
            StreamChunk::ToolCallArguments {
                id: "b".into(),
                arguments: r#"{"text":"second"}"#.into(),
            },
            StreamChunk::ToolCallArguments {
                id: "a".into(),
                arguments: r#""first"}"#.into(),
            },
            StreamChunk::Done,
        ],
        text("complete"),
    ]));
    let (answer, messages) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "complete");
    let results = messages[2].tool_results.as_ref().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| (r.tool_call_id.as_str(), r.content.as_str()))
            .collect::<Vec<_>>(),
        [("a", "appended:first"), ("b", "appended:second")]
    );
}

#[tokio::test]
async fn truncated_tool_header_is_not_a_parameterless_call() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::ToolCallStart {
                id: "call".into(),
                name: "append".into(),
            },
            StreamChunk::Stop(StopReason::MaxTokens),
            StreamChunk::Done,
        ],
        text("recovered"),
    ]));
    let (answer, history) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "recovered");
    let result = &history[2].tool_results.as_ref().unwrap()[0];
    assert!(result.content.contains("NOT executed"));
    assert_eq!(result.tool_call_id, "call");
}

#[tokio::test]
async fn invalid_stream_identity_never_reaches_the_scheduler() {
    let start = StreamChunk::ToolCallStart {
        id: "a".into(),
        name: "append".into(),
    };
    for invalid in [
        start.clone(),
        StreamChunk::ToolCallArguments {
            id: "unknown".into(),
            arguments: "{}".into(),
        },
    ] {
        let provider = Arc::new(SeqProvider::new(vec![
            vec![start.clone(), invalid, StreamChunk::Done],
            text("bad"),
        ]));
        let (answer, messages) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
        assert!(answer.is_err());
        assert_eq!(messages.len(), 1);
    }
}

#[tokio::test]
async fn retry_after_reasoning_discards_the_failed_attempt() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::Reasoning("obsolete".into()),
            StreamChunk::Error("overloaded_error".into()),
        ],
        text("success"),
    ]));
    let runtime = AgentRuntime::new(provider).with_retry(1, 1, 1);
    let mut messages = vec![Message::user("hi")];
    let events = drive(&runtime, &mut messages).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::StreamRestarted))
            .count(),
        1
    );
    assert_eq!(messages.last().unwrap().content, "success");
}

#[tokio::test]
async fn empty_continuation_is_retried_with_the_confirmed_prefix() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::Content("first".into()),
            StreamChunk::Stop(StopReason::MaxTokens),
            StreamChunk::Done,
        ],
        vec![StreamChunk::Done],
        text("second"),
    ]));
    let (answer, history) =
        run_seq(provider.clone(), ToolRegistry::new(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "firstsecond");
    assert_eq!(history.len(), 2);
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[2]
            .iter()
            .any(|message| message.role == Role::Assistant && message.content == "first")
    );
}

#[tokio::test]
async fn exhausted_continuation_stream_includes_the_persisted_marker() {
    let provider = Arc::new(SeqProvider::new(vec![vec![
        StreamChunk::Content("first".into()),
        StreamChunk::Stop(StopReason::MaxTokens),
        StreamChunk::Done,
    ]]));
    let runtime = AgentRuntime::new(provider).with_limits(1, 1024);
    let mut history = vec![Message::user("q")];
    let output = drive(&runtime, &mut history)
        .await
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text),
            _ => None,
        })
        .collect::<String>();
    assert!(output.contains("max_tokens=1024"));
    assert_eq!(output, history.last().unwrap().content);
}

#[tokio::test]
async fn cancellation_during_backoff_stops_before_the_next_request() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::Content("old".into()),
            StreamChunk::Error("overloaded_error".into()),
        ],
        text("must not run"),
    ]));
    let runtime = AgentRuntime::new(provider.clone()).with_retry(2, 30_000, 30_000);
    let mut history = vec![Message::user("q")];
    let cancel = CancellationToken::new();
    let steering = SteeringQueue::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    {
        let run = runtime.run("sys", &mut history, &tx, &cancel, &steering);
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|e| matches!(e, AgentEvent::StreamRestarted))
        );
        // Scheduling the backoff is observable before cancellation. It does
        // not mean the next provider request has started.
        assert!(matches!(
            rx.try_recv(),
            Ok(AgentEvent::RetryScheduled {
                attempt: 1,
                delay_ms: 30_000,
                kind: "server"
            })
        ));
        assert!(rx.try_recv().is_err());
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), run)
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(history.len(), 1);
    assert!(matches!(rx.try_recv(), Ok(AgentEvent::Interrupted)));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn retry_never_executes_tools_left_in_the_abandoned_attempt() {
    let mut failed = call("a", "append", r#"{"text":"wrong"}"#);
    failed.pop();
    failed.push(StreamChunk::Error("overloaded_error".into()));
    let provider = Arc::new(SeqProvider::new(vec![failed, text("done")]));
    let runtime = AgentRuntime::new(provider)
        .with_tools(append_tools())
        .with_retry(1, 1, 1);
    let mut history = vec![Message::user("q")];
    let events = drive(&runtime, &mut history).await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolStarted { .. }))
    );
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].content, "done");
}

#[tokio::test]
async fn retry_during_continuation_restores_the_confirmed_prefix() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::Content("begin".into()),
            StreamChunk::Stop(baiji_ai::StopReason::MaxTokens),
            StreamChunk::Done,
        ],
        vec![
            StreamChunk::Content("discard".into()),
            StreamChunk::Error("overloaded_error".into()),
        ],
        text("end"),
    ]));
    let runtime = AgentRuntime::new(provider).with_retry(1, 1, 1);
    let mut messages = vec![Message::user("question")];
    let mut shown = String::new();
    for event in drive(&runtime, &mut messages).await {
        match event {
            AgentEvent::StreamRestarted => shown.clear(),
            AgentEvent::TextDelta { text } => shown.push_str(&text),
            _ => {}
        }
    }
    assert_eq!(shown, "beginend");
    assert_eq!(messages.last().unwrap().content, shown);
}

#[tokio::test]
async fn test_empty_response_retries_with_request_copy_notice() {
    let provider = Arc::new(SeqProvider::new(vec![vec![StreamChunk::Done], text("ok")]));
    let (answer, history) =
        run_seq(provider.clone(), ToolRegistry::new(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "ok");
    // 历史干净：只有 user + 最终 assistant
    assert_eq!(history.len(), 2);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .last()
            .unwrap()
            .content
            .contains("previous response was empty")
    );
}

#[tokio::test]
async fn test_empty_response_gives_up_after_retry_budget() {
    let provider = Arc::new(SeqProvider::new(vec![vec![StreamChunk::Done]; 5]));
    let (answer, _) = run_seq(provider.clone(), ToolRegistry::new(), &SteeringQueue::new()).await;
    assert!(answer.is_err());
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        1 + MAX_EMPTY_RETRIES as usize
    );
}

#[tokio::test]
async fn test_truncated_final_answer_auto_continues_into_one_message() {
    let provider = Arc::new(SeqProvider::new(vec![
        vec![
            StreamChunk::Content("part one,".into()),
            StreamChunk::Stop(StopReason::MaxTokens),
            StreamChunk::Done,
        ],
        text(" part two."),
    ]));
    let (answer, history) =
        run_seq(provider.clone(), ToolRegistry::new(), &SteeringQueue::new()).await;
    let answer = answer.unwrap();
    assert_eq!(answer, "part one, part two.");
    assert!(!answer.contains("被截断"));
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].content, answer);
    let requests = provider.requests.lock().unwrap();
    let second = &requests[1];
    let n = second.len();
    assert_eq!(second[n - 2].role, Role::Assistant);
    assert_eq!(second[n - 2].content, "part one,");
    assert!(
        second[n - 1]
            .content
            .contains("cut off by the output token limit")
    );
}

#[tokio::test]
async fn test_text_markup_tool_call_is_recovered_and_executed() {
    let provider = Arc::new(SeqProvider::new(vec![
        text(
            "Appending.\n<invoke name=\"append\">\n<parameter name=\"text\">hi</parameter>\n</invoke>",
        ),
        text("done"),
    ]));
    let (answer, history) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "done");
    let assistant = &history[1];
    assert_eq!(assistant.content, "Appending.");
    assert_eq!(assistant.tool_calls.as_ref().unwrap()[0].name, "append");
    assert_eq!(
        history[2].tool_results.as_ref().unwrap()[0].content,
        "appended:hi"
    );
}

#[tokio::test]
async fn test_unparseable_markup_asks_to_reissue_without_polluting_history() {
    let garbled = "<parameter name=\"text\">hi</parameter>\n</invoke>";
    let provider = Arc::new(SeqProvider::new(vec![text(garbled), text("fixed answer")]));
    let (answer, history) = run_seq(provider.clone(), append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "fixed answer");
    assert_eq!(history.len(), 2, "garbled turn stays out of history");
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[1]
            .last()
            .unwrap()
            .content
            .contains("could not be parsed")
    );
}

#[tokio::test]
async fn test_tool_name_alias_resolved_and_unknown_gets_suggestion() {
    let provider = Arc::new(SeqProvider::new(vec![
        call("t1", "functions.append", r#"{"text":"a"}"#),
        call("t2", "apend", r#"{"text":"b"}"#),
        text("done"),
    ]));
    let (answer, history) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "done");
    let results: Vec<&str> = history
        .iter()
        .filter_map(|m| m.tool_results.as_ref())
        .flatten()
        .map(|r| r.content.as_str())
        .collect();
    assert_eq!(results[0], "appended:a");
    assert!(
        results[1].contains("Did you mean 'append'"),
        "{}",
        results[1]
    );
}

#[tokio::test]
async fn test_tool_args_coerced_by_schema() {
    struct FlagTool;
    #[async_trait]
    impl AgentTool for FlagTool {
        fn name(&self) -> &str {
            "flag"
        }
        fn description(&self) -> &str {
            ""
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {
                "on": {"type": "boolean"}, "n": {"type": "integer"}
            }})
        }
        async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
            Ok(ToolOutput::ok(format!(
                "{:?}/{:?}",
                args["on"].as_bool(),
                args["n"].as_i64()
            )))
        }
    }
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(FlagTool));
    let provider = Arc::new(SeqProvider::new(vec![
        call("t1", "flag", r#"{"on":"true","n":"7"}"#),
        text("done"),
    ]));
    let (_, history) = run_seq(provider, tools, &SteeringQueue::new()).await;
    assert_eq!(
        history[2].tool_results.as_ref().unwrap()[0].content,
        "Some(true)/Some(7)"
    );
}

#[tokio::test]
async fn test_steering_during_final_answer_is_left_for_the_caller() {
    // 最终回答期间到达的 steering 不在本 run 内续跑（会挤占收尾预算），留给 TUI 以新 run 提交
    let steering = Arc::new(SteeringQueue::new());
    let mut provider = SeqProvider::new(vec![text("first answer"), text("second answer")]);
    provider.steer_on_first = Some((steering.clone(), "also check the tests"));
    let provider = Arc::new(provider);
    let (answer, history) = run_seq(provider.clone(), ToolRegistry::new(), &steering).await;
    assert_eq!(answer.unwrap(), "first answer");
    assert!(!steering.is_empty(), "message stays queued");
    assert_eq!(history.len(), 2);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn test_partial_answer_survives_error_during_continuation() {
    struct FailSecond(AtomicUsize);
    #[async_trait]
    impl Provider for FailSecond {
        async fn chat(&self, _: ChatRequest) -> Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: ChatRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                let chunks = vec![
                    Ok(StreamChunk::Content("half an answer".into())),
                    Ok(StreamChunk::Stop(StopReason::MaxTokens)),
                    Ok(StreamChunk::Done),
                ];
                Ok(futures::stream::iter(chunks).boxed())
            } else {
                Err(anyhow::anyhow!("bad request"))
            }
        }
        fn protocol(&self) -> Protocol {
            Protocol::Anthropic
        }
        fn model(&self) -> &str {
            "mock"
        }
        fn provider_name(&self) -> &str {
            "mock"
        }
    }
    let runtime = AgentRuntime::new(Arc::new(FailSecond(AtomicUsize::new(0)))).with_max_tokens(64);
    let mut history = vec![Message::user("q")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = runtime
        .run(
            "sys",
            &mut history,
            &tx,
            &CancellationToken::new(),
            &SteeringQueue::new(),
        )
        .await;
    assert!(result.is_err());
    // 已流出的半截回答带截断标记保留在历史里
    assert_eq!(history.len(), 2);
    assert!(history[1].content.starts_with("half an answer"));
    assert!(history[1].content.contains("max_tokens=64"));
}

#[tokio::test]
async fn test_recovered_markup_replaces_streamed_text_for_the_ui() {
    let provider = Arc::new(SeqProvider::new(vec![
        text(
            "Appending.\n<invoke name=\"append\">\n<parameter name=\"text\">hi</parameter>\n</invoke>",
        ),
        text("done"),
    ]));
    let runtime = AgentRuntime::new(provider).with_tools(append_tools());
    let mut history = vec![Message::user("q")];
    let events = drive(&runtime, &mut history).await;
    // 信封原文流出后：StreamRestarted 清空，随即重发去掉信封的正文，再开始工具调用
    let restart = events
        .iter()
        .position(|e| matches!(e, AgentEvent::StreamRestarted))
        .expect("stream restarted");
    assert!(matches!(
        &events[restart + 1],
        AgentEvent::TextDelta { text } if text == "Appending."
    ));
    assert!(
        matches!(&events[restart + 2], AgentEvent::ToolStarted { name, .. } if name == "append")
    );
}

#[tokio::test]
async fn test_nested_fenced_markup_example_in_final_answer_is_not_executed() {
    let answer = "A leaked call looks like this:\n````markdown\nThe model printed:\n```xml\n<invoke name=\"append\">\n<parameter name=\"text\">hi</parameter>\n</invoke>\n```\n````\nNever print calls as text.";
    let provider = Arc::new(SeqProvider::new(vec![text(answer)]));
    let (result, history) = run_seq(provider.clone(), append_tools(), &SteeringQueue::new()).await;
    assert_eq!(result.unwrap(), answer);
    assert_eq!(history.len(), 2, "the example must not run as a tool call");
    assert!(history[1].tool_calls.as_ref().is_none_or(|c| c.is_empty()));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn test_recovered_markup_value_ending_in_inline_code_is_exact() {
    let provider = Arc::new(SeqProvider::new(vec![
        text(
            "<invoke name=\"append\">\n<parameter name=\"text\">run `cargo test`</parameter>\n<parameter name=\"mode\">x</parameter>\n</invoke>",
        ),
        text("done"),
    ]));
    let (answer, history) = run_seq(provider, append_tools(), &SteeringQueue::new()).await;
    assert_eq!(answer.unwrap(), "done");
    assert_eq!(
        history[1].tool_calls.as_ref().unwrap()[0].arguments,
        serde_json::json!({"text": "run `cargo test`", "mode": "x"})
    );
    assert_eq!(
        history[2].tool_results.as_ref().unwrap()[0].content,
        "appended:run `cargo test`"
    );
}

#[tokio::test]
async fn parallel_limit_preserves_pairing_and_does_not_start_cancelled_queue() {
    #[derive(Default)]
    struct Tracker {
        active: AtomicUsize,
        peak: AtomicUsize,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl AgentTool for Tracker {
        fn name(&self) -> &str {
            "probe"
        }
        fn description(&self) -> &str {
            "probe"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        fn parallel(&self) -> bool {
            true
        }
        async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            let id = args["id"].as_u64().unwrap();
            tokio::time::sleep(Duration::from_millis(if id == 0 { 25 } else { 1 })).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(id.to_string()))
        }
    }
    let tracker = Arc::new(Tracker::default());
    let mut tools = ToolRegistry::new();
    tools.register(tracker.clone());
    let runtime = AgentRuntime::new(Arc::new(MockProvider::new(Script::AnswerOnly("ok"))))
        .with_tools(tools)
        .with_parallel_limit(2);
    let calls: Vec<_> = (0..9)
        .map(|i| baiji_ai::ToolCall {
            id: i.to_string(),
            name: "probe".into(),
            arguments: serde_json::json!({"id":i}),
        })
        .collect();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 24,
    };
    let results = runtime
        .schedule_tools(&calls, &Default::default(), None, &run)
        .await;
    assert_eq!(tracker.peak.load(Ordering::SeqCst), 2);
    assert_eq!(results.len(), calls.len());
    for (i, result) in results.iter().enumerate() {
        assert_eq!(result.tool_call_id, i.to_string());
        assert_eq!(result.content, i.to_string());
    }
    run.cancel.cancel();
    let skipped = runtime
        .schedule_tools(&calls, &Default::default(), None, &run)
        .await;
    assert_eq!(tracker.calls.load(Ordering::SeqCst), calls.len());
    assert_eq!(skipped.len(), calls.len());
    assert!(
        skipped
            .iter()
            .all(|result| result.content == CANCELLED_BY_USER)
    );
}

fn batch_call(id: &str, name: &str) -> baiji_ai::ToolCall {
    baiji_ai::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: serde_json::json!({"prompt":"synthetic task"}),
    }
}

#[tokio::test]
async fn mixed_batches_parallelize_runs_without_crossing_serial_or_approval_steps() {
    #[derive(Default)]
    struct State {
        active: AtomicUsize,
        step: AtomicUsize,
        peaks: [AtomicUsize; 3],
    }
    struct Probe(&'static str, Arc<State>);
    #[async_trait]
    impl AgentTool for Probe {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "synthetic"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn parallel(&self) -> bool {
            self.0 != "serial"
        }
        async fn execute(&self, _: serde_json::Value) -> Result<ToolOutput> {
            let state = &self.1;
            if self.0 == "independent" {
                let step = state.step.load(Ordering::SeqCst);
                let active = state.active.fetch_add(1, Ordering::SeqCst) + 1;
                state.peaks[step].fetch_max(active, Ordering::SeqCst);
                tokio::task::yield_now().await;
                assert_eq!(state.step.load(Ordering::SeqCst), step);
                state.active.fetch_sub(1, Ordering::SeqCst);
            } else {
                assert_eq!(state.active.load(Ordering::SeqCst), 0);
                let step = state.step.fetch_add(1, Ordering::SeqCst);
                assert_eq!(self.0, ["serial", "manual"][step]);
                tokio::task::yield_now().await;
            }
            Ok(ToolOutput::ok(self.0))
        }
    }
    let state = Arc::new(State::default());
    let mut tools = ToolRegistry::new();
    for name in ["independent", "serial", "manual"] {
        tools.register(Arc::new(Probe(name, state.clone())));
    }
    let runtime = AgentRuntime::new(Arc::new(SeqProvider::new(vec![])))
        .with_tools(tools)
        .with_parallel_limit(2);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::new(vec!["manual".into()], Arc::new(crate::AutoApprover)),
        max_turns: 1,
    };
    let names = [
        "independent",
        "independent",
        "serial",
        "independent",
        "independent",
        "functions.manual",
        "independent",
        "independent",
    ];
    let calls: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, name)| batch_call(&i.to_string(), name))
        .collect();
    let output = runtime
        .schedule_tools(&calls, &Default::default(), None, &run)
        .await;
    assert_eq!(state.step.load(Ordering::SeqCst), 2);
    assert_eq!(
        state.peaks.each_ref().map(|n| n.load(Ordering::SeqCst)),
        [2, 2, 2]
    );
    assert!(
        output
            .iter()
            .zip(&calls)
            .all(|(out, call)| out.tool_call_id == call.id
                && out.status == Some(crate::ToolStatus::Success))
    );
}

#[tokio::test]
async fn saturated_subagents_do_not_block_independent_work_or_ignore_steering() {
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let held = slots.acquire().await.unwrap();
    let provider = Arc::new(SeqProvider::new(vec![text("unexpected")]));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(
        crate::SubagentTool::new(provider.clone(), vec![]).with_slots(slots.clone()),
    ));
    let overlap = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tools.register(Arc::new(BarrierProbe {
        name: "independent",
        barrier: Arc::new(tokio::sync::Barrier::new(1)),
        overlap: overlap.clone(),
        parallel: true,
        wait_ms: 200,
    }));
    let runtime = AgentRuntime::new(provider.clone())
        .with_tools(tools)
        .with_parallel_limit(2);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let calls = [
        batch_call("a", "task"),
        batch_call("b", "task"),
        batch_call("c", "independent"),
    ];
    let invalid = Default::default();
    let future = runtime.schedule_tools(&calls, &invalid, None, &run);
    tokio::pin!(future);
    assert!(futures::poll!(&mut future).is_pending());
    assert!(
        overlap.load(Ordering::SeqCst),
        "ready read starved behind waiting tasks"
    );
    run.steering.push("change direction");
    let results = tokio::time::timeout(Duration::from_secs(1), future)
        .await
        .expect("queued calls must wake up");
    assert_eq!(
        results
            .iter()
            .map(|r| r.tool_call_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert!(
        results[..2]
            .iter()
            .all(|r| r.status == Some(crate::ToolStatus::Skipped))
    );
    assert_eq!(results[2].status, Some(crate::ToolStatus::Success));
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .all(|e| !matches!(e,AgentEvent::ToolStarted{name,..} if name=="task"))
    );
    assert!(provider.requests.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn steering_before_the_first_serial_call_prevents_its_execution() {
    let runtime = AgentRuntime::new(Arc::new(SeqProvider::new(vec![]))).with_tools(append_tools());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    run.steering.push("reconsider");
    let out = runtime
        .schedule_tools(
            &[batch_call("a", "append")],
            &Default::default(),
            None,
            &run,
        )
        .await;
    assert_eq!(out[0].status, Some(crate::ToolStatus::Skipped));
    assert!(rx.try_recv().is_err());
}

fn task_runtime(
    provider: Arc<SeqProvider>,
    slots: Arc<tokio::sync::Semaphore>,
    retries: u32,
) -> AgentRuntime {
    let parent = AgentRuntime::new(provider).with_retry(retries, 30_000, 30_000);
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(
        crate::SubagentTool::from_runtime(&parent, vec![]).with_slots(slots),
    ));
    parent.with_tools(tools)
}

#[tokio::test]
async fn cancellation_releases_the_shared_slot_to_another_parent() {
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let first = Arc::new(SeqProvider::new(vec![vec![StreamChunk::Error(
        "overloaded_error".into(),
    )]]));
    let second = Arc::new(SeqProvider::new(vec![text("other session")]));
    let a = task_runtime(first.clone(), slots.clone(), 1);
    let b = task_runtime(second.clone(), slots.clone(), 0);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let run_a = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let run_b = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let calls_a = [batch_call("a1", "task"), batch_call("a2", "task")];
    let calls_b = [batch_call("b", "task")];
    let valid = Default::default();
    let pending_a = a.schedule_tools(&calls_a, &valid, None, &run_a);
    let pending_b = b.schedule_tools(&calls_b, &valid, None, &run_b);
    tokio::pin!(pending_a, pending_b);
    assert!(futures::poll!(&mut pending_a).is_pending());
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert_eq!(slots.available_permits(), 0);
    assert!(futures::poll!(&mut pending_b).is_pending());
    assert!(second.requests.lock().unwrap().is_empty());
    run_a.cancel.cancel();
    let (out_a, out_b) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(pending_a, pending_b)
    })
    .await
    .unwrap();
    assert_eq!(out_a.len(), 2);
    assert!(
        out_a
            .iter()
            .all(|r| r.status == Some(crate::ToolStatus::Cancelled))
    );
    assert_eq!(out_b[0].content, "other session");
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert_eq!(second.requests.lock().unwrap().len(), 1);
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn subagent_failure_respects_parent_retry_policy_and_releases_its_permit() {
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let provider = Arc::new(SeqProvider::new(vec![
        vec![StreamChunk::Error("overloaded_error".into())],
        text("second task"),
    ]));
    let runtime = task_runtime(provider.clone(), slots.clone(), 0);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let results = tokio::time::timeout(
        Duration::from_secs(2),
        runtime.schedule_tools(
            &[batch_call("one", "task"), batch_call("two", "task")],
            &Default::default(),
            None,
            &run,
        ),
    )
    .await
    .unwrap();
    assert_eq!(results[0].status, Some(crate::ToolStatus::Failed));
    assert_eq!(results[1].content, "second task");
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn single_slot_runtime_observes_steering_while_waiting_for_quota() {
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let held = slots.acquire().await.unwrap();
    let provider = Arc::new(SeqProvider::new(vec![text("not expected")]));
    let runtime = task_runtime(provider.clone(), slots.clone(), 0).with_parallel_limit(1);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let run = RunContext {
        task: None,
        constraint: None,
        events: &tx,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let mut bad = batch_call("invalid", "task");
    bad.arguments = serde_json::json!({});
    let calls = [bad, batch_call("waiting", "task")];
    let valid = Default::default();
    let work = runtime.schedule_tools(&calls, &valid, None, &run);
    tokio::pin!(work);
    assert!(futures::poll!(&mut work).is_pending());
    run.steering.push("new instruction");
    let results = tokio::time::timeout(Duration::from_secs(1), work)
        .await
        .unwrap();
    assert_eq!(results[0].status, Some(crate::ToolStatus::Failed));
    assert_eq!(results[1].status, Some(crate::ToolStatus::Skipped));
    assert!(provider.requests.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn traces_classify_retries_and_exclude_message_content() {
    let trace = RecordingTelemetry::new();
    let provider = Arc::new(FlakyProvider {
        status: 429,
        failures: 1,
        calls: AtomicUsize::new(0),
    });
    let runtime = AgentRuntime::new(provider).with_telemetry(trace.shared());
    let mut history = vec![Message::user("private prompt")];
    drive(&runtime, &mut history).await;
    let log = trace.log();
    assert!(log.spans.iter().all(|s| s.ended));
    let attempts: Vec<_> = log
        .spans
        .iter()
        .filter(|s| s.name == "model.request")
        .collect();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].error.as_deref(), Some("rate_limit"));
    assert!(
        attempts[0]
            .attributes
            .contains(&("http_status".into(), AttrValue::Uint(429)))
    );
    assert!(
        attempts[1]
            .attributes
            .iter()
            .any(|(key, _)| key == "first_text_ms")
    );
    assert_eq!(log.events.len(), 1);
    assert_eq!(log.events[0].name, "model.retry");
    assert!(
        log.events[0]
            .attributes
            .contains(&("delay_ms".into(), AttrValue::Uint(1)))
    );
    let debug = format!("{log:?}");
    assert!(!debug.contains("private prompt") && !debug.contains("full answer"));
}

#[tokio::test]
async fn error_and_empty_response_end_all_spans_without_recording_error_bodies() {
    for (frame, expected) in [
        (
            vec![StreamChunk::Error("synthetic-hidden-secret".into())],
            "provider",
        ),
        (vec![StreamChunk::Done], "empty_response"),
    ] {
        let trace = RecordingTelemetry::new();
        let runtime = AgentRuntime::new(Arc::new(SeqProvider::new(vec![frame])))
            .with_limits(1, 2048)
            .with_telemetry(trace.shared());
        let mut history = vec![Message::user("sensitive input")];
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let err = runtime
            .run(
                "system",
                &mut history,
                &tx,
                &CancellationToken::new(),
                &SteeringQueue::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_kind(&err), expected);
        let log = trace.log();
        assert!(log.spans.iter().all(|s| s.ended));
        assert!(
            log.spans
                .iter()
                .filter(|s| s.name.starts_with("agent."))
                .all(|s| s.error.as_deref() == Some(expected))
        );
        assert!(!format!("{log:?}").contains("synthetic-hidden-secret"));
    }
}

#[tokio::test]
async fn dropping_a_run_closes_active_spans_even_in_retry_backoff() {
    let trace = RecordingTelemetry::new();
    let provider = Arc::new(SeqProvider::new(vec![vec![StreamChunk::Error(
        "overloaded_error".into(),
    )]]));
    let runtime = AgentRuntime::new(provider)
        .with_retry(2, 30000, 30000)
        .with_telemetry(trace.shared());
    let mut history = vec![Message::user("q")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let steering = SteeringQueue::new();
    {
        let run = runtime.run("sys", &mut history, &tx, &cancel, &steering);
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
    }
    let log = trace.log();
    assert!(log.spans.iter().all(|s| s.ended));
    assert_eq!(
        log.spans
            .iter()
            .filter(|s| s
                .attributes
                .contains(&("status".into(), "abandoned".into())))
            .count(),
        2
    );
}

struct DirectAgent(Arc<AtomicUsize>);
#[async_trait]
impl AgentTool for DirectAgent {
    // 名称恰好与可选的只读工具相同。权限仍取决于实际注册的类型。
    fn name(&self) -> &str {
        "webfetch"
    }
    fn description(&self) -> &str {
        "synthetic external tool"
    }
    fn is_external_agent(&self) -> bool {
        true
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(&self, _: serde_json::Value) -> Result<ToolOutput> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::ok("direct result"))
    }
}

#[tokio::test]
async fn direct_agent_requires_registered_identity_and_obeys_hooks_and_plan() {
    struct Block;
    #[async_trait]
    impl crate::Hook for Block {
        fn name(&self) -> &str {
            "block"
        }
        async fn on_tool_call(
            &self,
            _: &str,
            _: &serde_json::Value,
        ) -> Result<crate::HookDecision> {
            Ok(crate::HookDecision::Deny("blocked".to_owned()))
        }
    }
    let invoked = Arc::new(AtomicUsize::new(0));
    let mut tools = append_tools();
    tools.register(Arc::new(DirectAgent(invoked.clone())));
    let mut hooks = HookRegistry::new();
    hooks.register(Arc::new(Block));
    let provider = Arc::new(SeqProvider::new(vec![]));
    let runtime = AgentRuntime::new(provider.clone())
        .with_tools(tools)
        .with_hooks(hooks);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    for name in ["append", "functions.webfetch", "missing"] {
        assert!(
            runtime
                .execute_external_agent(name, "task", &tx, &cancel)
                .await
                .is_err()
        );
    }
    assert_eq!(
        runtime
            .execute_external_agent("webfetch", "task", &tx, &cancel)
            .await
            .unwrap(),
        crate::ToolStatus::DeniedByHook
    );
    runtime.set_plan_mode(true);
    assert!(
        !runtime
            .request_tool_definitions()
            .iter()
            .any(|t| t.name == "webfetch")
    );
    assert_eq!(
        runtime
            .execute_external_agent("webfetch", "task", &tx, &cancel)
            .await
            .unwrap(),
        crate::ToolStatus::DeniedByPolicy
    );
    assert_eq!(invoked.load(Ordering::SeqCst), 0);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn switching_to_plan_during_confirmation_blocks_a_pending_tool() {
    struct Wait(tokio::sync::Notify);
    #[async_trait]
    impl crate::Approver for Wait {
        async fn confirm(
            &self,
            _: crate::ConfirmationRequest,
            _: &CancellationToken,
        ) -> crate::ConfirmationDecision {
            self.0.notified().await;
            crate::ConfirmationDecision::Allow
        }
    }
    let invoked = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(DirectAgent(invoked.clone())));
    let approver = Arc::new(Wait(Default::default()));
    let gate = ConfirmationGate::new(vec!["webfetch".into()], approver.clone());
    let runtime = AgentRuntime::new(Arc::new(SeqProvider::new(vec![])))
        .with_tools(tools)
        .with_confirmation(gate);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let command = runtime.execute_external_agent("webfetch", "pending", &tx, &cancel);
    tokio::pin!(command);
    assert!(futures::poll!(&mut command).is_pending());
    runtime.set_plan_mode(true);
    approver.0.notify_one();
    assert_eq!(command.await.unwrap(), crate::ToolStatus::DeniedByPolicy);
    assert_eq!(invoked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn subagent_cancel_queued_and_running_preserves_order_and_sibling() {
    use crate::subagent::runs::{State, Summary};
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let provider = Arc::new(SeqProvider::new(vec![
        vec![StreamChunk::Error("overloaded_error".into())],
        vec![
            StreamChunk::Content("sibling".into()),
            StreamChunk::Usage(baiji_ai::TokenUsage {
                input_tokens: 23,
                output_tokens: 7,
                ..Default::default()
            }),
            StreamChunk::Done,
        ],
    ]));
    let runtime = task_runtime(provider.clone(), slots.clone(), 1);
    let jobs = runtime.subagent_tool().unwrap().runs();
    let ctx = RunContext {
        task: None,
        constraint: None,
        events: &crate::event::DiscardEvents,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let calls = [
        batch_call("first", "task"),
        batch_call("second", "task"),
        batch_call("third", "task"),
    ];
    let valid = Default::default();
    let run = runtime.schedule_tools(&calls, &valid, None, &ctx);
    tokio::pin!(run);
    assert!(futures::poll!(&mut run).is_pending());
    let rows = jobs.snapshot();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].state, State::Running);
    assert_eq!(rows[1].state, State::Queued);
    assert!(jobs.cancel(rows[1].id));
    assert!(jobs.cancel(rows[0].id));
    assert!(!jobs.cancel(rows[0].id));
    let results = tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap();
    for (result, call) in results.iter().zip(&calls) {
        assert_eq!(result.tool_call_id, call.id);
    }
    assert!(
        results[..2]
            .iter()
            .all(|r| r.status == Some(crate::ToolStatus::Cancelled))
    );
    assert!(!ctx.cancel.is_cancelled());
    assert_eq!(results[2].content, "sibling");
    let rows = jobs.snapshot();
    assert_eq!(rows[2].batch, rows[0].batch);
    assert_eq!(rows[2].usage.input_tokens, 23);
    assert_eq!(rows[2].usage.output_tokens, 7);
    assert!(!rows[2].usage.estimated);
    let sum = Summary::of(&rows);
    assert_eq!((sum.cancelled, sum.completed, sum.active), (2, 1, 0));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn subagent_retry_pairs_a_new_attempt_and_checks_approval_again() {
    use crate::subagent::runs::{State, Summary};
    let provider = Arc::new(SeqProvider::new(vec![
        vec![StreamChunk::Error("overloaded_error".into())],
        text("recovered"),
    ]));
    let runtime = task_runtime(
        provider.clone(),
        Arc::new(tokio::sync::Semaphore::new(1)),
        0,
    );
    let task = runtime.subagent_tool().unwrap();
    let args = serde_json::json!({"prompt":"try me"});
    assert!(task.execute(args).await.unwrap().is_error);
    let id = task.runs().snapshot()[0].id;
    let cancel = CancellationToken::new();
    assert_eq!(
        runtime.retry_subagent(id, &cancel).await.unwrap(),
        crate::ToolStatus::Success
    );
    let rows = task.runs().snapshot();
    assert_eq!(rows[1].state, State::Completed);
    assert_eq!(rows[1].retry_of, Some(id));
    assert!(rows[1].usage.estimated && rows[1].usage.tokens > 0);
    assert_eq!(rows[1].output, "recovered");
    assert!(runtime.retry_subagent(id, &cancel).await.is_err());
    assert!(runtime.retry_subagent(rows[1].id, &cancel).await.is_err());
    let total = Summary::of(&rows);
    assert_eq!((total.attempts, total.completed, total.failed), (2, 1, 0));

    let provider = Arc::new(SeqProvider::new(vec![vec![StreamChunk::Error(
        "overloaded_error".into(),
    )]]));
    let runtime = task_runtime(
        provider.clone(),
        Arc::new(tokio::sync::Semaphore::new(1)),
        0,
    )
    .with_confirmation(ConfirmationGate::new(
        vec!["task".into()],
        Arc::new(crate::DenyAllApprover),
    ));
    let task = runtime.subagent_tool().unwrap();
    assert!(
        task.execute(serde_json::json!({"prompt":"check"}))
            .await
            .unwrap()
            .is_error
    );
    assert_eq!(
        runtime.retry_subagent(1, &cancel).await.unwrap(),
        crate::ToolStatus::DeniedByUser
    );
    assert_eq!(task.runs().snapshot()[1].state, State::Denied);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn subagent_limit_leaves_spare_capacity_and_parent_drop_stops_the_queue() {
    use crate::subagent::runs::State;
    let slots = Arc::new(tokio::sync::Semaphore::new(4));
    let provider = Arc::new(SeqProvider::new(vec![
        vec![StreamChunk::Error("overloaded_error".into())],
        text("not reached"),
    ]));
    let runtime = task_runtime(provider.clone(), slots.clone(), 1);
    let jobs = runtime.subagent_tool().unwrap().runs();
    jobs.set_limit(Some(1));
    let ctx = RunContext {
        task: None,
        constraint: None,
        events: &crate::event::DiscardEvents,
        cancel: &CancellationToken::new(),
        steering: &SteeringQueue::new(),
        confirmation: ConfirmationGate::default(),
        max_turns: 1,
    };
    let calls = [batch_call("first", "task"), batch_call("second", "task")];
    let valid = Default::default();
    {
        let run = runtime.schedule_tools(&calls, &valid, None, &ctx);
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        let rows = jobs.snapshot();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].state, State::Running);
        assert_eq!(rows[1].state, State::Queued);
        assert_eq!(slots.available_permits(), 3);
    }
    assert_eq!(jobs.active_count(), 0);
    assert!(jobs.snapshot().iter().all(|j| j.state == State::Cancelled));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(slots.available_permits(), 4);
    jobs.reset();
    assert!(jobs.limit().is_none());
}
