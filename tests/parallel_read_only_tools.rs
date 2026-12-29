//! 只读工具并发的运行时级验证（真实 AgentRuntime + 真实内置工具）：
//! - 一轮里全是只读调用 → 走 join_all 并发路径；read 的进程内重读缓存与 ctx store
//!   spill 在并发下结果正确（同参并发读取要么都拿到全文，要么拿到可 expand 的 stub）
//! - 被 HITL 门控的只读工具回退串行：审批一次只裁决一个请求

use async_trait::async_trait;
use baiji_agent::{
    AgentRuntime, AgentTool, Approver, ChatRequest, ChatResponse, ConfirmationDecision,
    ConfirmationGate, ConfirmationRequest, Message, SteeringQueue, StreamChunk, ToolOutput,
    ToolRegistry,
};
use baiji_ai::{Protocol, Provider};
use baiji_tools::ExecutionEnv;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// 第一轮在同一条 assistant 消息里发出全部工具调用，第二轮给出最终回答
struct ScriptedProvider {
    calls: Vec<(&'static str, Value)>,
    turn: AtomicUsize,
}

#[async_trait]
impl Provider for ScriptedProvider {
    async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
        unreachable!("runtime uses chat_stream")
    }
    async fn chat_stream(
        &self,
        _: ChatRequest,
    ) -> anyhow::Result<BoxStream<'static, anyhow::Result<StreamChunk>>> {
        let chunks: Vec<anyhow::Result<StreamChunk>> =
            if self.turn.fetch_add(1, Ordering::SeqCst) == 0 {
                let mut chunks = Vec::new();
                for (i, (name, args)) in self.calls.iter().enumerate() {
                    chunks.push(Ok(StreamChunk::ToolCallStart {
                        id: format!("t{i}"),
                        name: name.to_string(),
                    }));
                    chunks.push(Ok(StreamChunk::ToolCallArguments {
                        id: format!("t{i}"),
                        arguments: args.to_string(),
                    }));
                }
                chunks.push(Ok(StreamChunk::Done));
                chunks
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

/// 并发探针：两个探针只有被并发执行时才会在 barrier 相遇
struct BarrierProbe {
    name: &'static str,
    barrier: Arc<tokio::sync::Barrier>,
    met: Arc<AtomicBool>,
}

#[async_trait]
impl AgentTool for BarrierProbe {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "probe"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn parallel(&self) -> bool {
        true
    }
    async fn execute(&self, _: Value) -> anyhow::Result<ToolOutput> {
        if tokio::time::timeout(Duration::from_secs(5), self.barrier.wait())
            .await
            .is_ok()
        {
            self.met.store(true, Ordering::SeqCst);
        }
        Ok(ToolOutput::ok(self.name))
    }
}

fn workspace() -> (tempfile::TempDir, ExecutionEnv) {
    let dir = tempfile::tempdir().unwrap();
    // >2KB 的读取输出才进入重读缓存（并发时同时触发缓存与 spill）
    let big: String = (1..=200)
        .map(|i| format!("line {i} lorem ipsum dolor sit amet\n"))
        .collect();
    std::fs::write(dir.path().join("big.txt"), big).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "mod util;\nuse crate::util::helper;\n\npub fn alpha() {\n    helper(); // lorem\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/util.rs"), "pub fn helper() {}\n").unwrap();
    let env = ExecutionEnv::new(dir.path()).with_ctx_store(dir.path().join(".ctx-store"));
    (dir, env)
}

async fn run(runtime: &AgentRuntime) -> Vec<Message> {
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
    history
}

fn results(history: &[Message]) -> Vec<String> {
    history
        .iter()
        .find_map(|m| m.tool_results.as_ref())
        .expect("tool results recorded")
        .iter()
        .map(|r| r.content.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_batch_runs_concurrently_and_stays_correct() {
    let (_dir, env) = workspace();
    let store = env.ctx_store().unwrap().to_path_buf();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let met = Arc::new(AtomicBool::new(false));

    let mut tools = ToolRegistry::new();
    for tool in baiji_tools::builtin_tools(env.clone()) {
        tools.register(tool);
    }
    for name in ["probe_a", "probe_b"] {
        tools.register(Arc::new(BarrierProbe {
            name,
            barrier: barrier.clone(),
            met: met.clone(),
        }));
    }
    let read_big = json!({"path": "big.txt"});
    let calls = vec![
        ("read", read_big.clone()),
        ("read", read_big.clone()),
        ("read", read_big),
        ("grep", json!({"pattern": "lorem"})),
        ("find", json!({"pattern": "lib"})),
        ("ls", json!({"path": "src"})),
        ("search", json!({"query": "helper"})),
        ("imports", json!({"target": "util"})),
        ("probe_a", json!({})),
        ("probe_b", json!({})),
    ];
    let runtime = AgentRuntime::new(Arc::new(ScriptedProvider {
        calls,
        turn: AtomicUsize::new(0),
    }))
    .with_tools(tools);

    let history = run(&runtime).await;
    assert!(
        met.load(Ordering::SeqCst),
        "an all-read-only turn must take the concurrent path"
    );
    let out = results(&history);
    assert_eq!(out.len(), 10);
    for content in &out {
        assert!(
            !content.starts_with("[Error") && !content.starts_with("[Policy"),
            "{content}"
        );
    }
    // 同参并发读取：全文，或指向全文的 [unchanged] stub（句柄必须可取回）
    let expand = baiji_tools::tools::ExpandTool::new(Arc::new(
        ExecutionEnv::new(store.parent().unwrap()).with_ctx_store(&store),
    ));
    for content in &out[..3] {
        let full = if content.starts_with("[unchanged:") {
            let handle = content
                .split("ctx:")
                .nth(1)
                .unwrap()
                .chars()
                .take(16)
                .collect::<String>();
            expand
                .execute(json!({"handle": handle}))
                .await
                .unwrap()
                .content
        } else {
            content.clone()
        };
        assert!(full.contains("1\tline 1 lorem"), "{full}");
        assert!(full.contains("200\tline 200 lorem"), "{full}");
    }
    assert!(out[3].contains("lorem"), "{}", out[3]);
    assert!(out[4].contains("lib.rs"), "{}", out[4]);
    assert!(out[5].contains("util.rs"), "{}", out[5]);
    assert!(out[6].contains("helper"), "{}", out[6]);
    assert!(out[7].contains("lib.rs"), "{}", out[7]);
}

/// 记录同时在审批中的请求数
struct TrackingApprover {
    active: AtomicUsize,
    max_active: AtomicUsize,
}

#[async_trait]
impl Approver for TrackingApprover {
    async fn confirm(&self, _: ConfirmationRequest, _: &CancellationToken) -> ConfirmationDecision {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        ConfirmationDecision::Allow
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hitl_gated_read_only_calls_stay_sequential() {
    let (_dir, env) = workspace();
    let mut tools = ToolRegistry::new();
    for tool in baiji_tools::builtin_tools(env) {
        tools.register(tool);
    }
    let approver = Arc::new(TrackingApprover {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
    });
    let runtime = AgentRuntime::new(Arc::new(ScriptedProvider {
        calls: vec![
            ("read", json!({"path": "big.txt", "limit": 5})),
            ("read", json!({"path": "src/lib.rs"})),
            ("grep", json!({"pattern": "helper"})),
        ],
        turn: AtomicUsize::new(0),
    }))
    .with_tools(tools)
    .with_confirmation(ConfirmationGate::new(
        vec!["read".to_string()],
        approver.clone(),
    ));

    let history = run(&runtime).await;
    // 两个 read 都经审批放行，且审批从不重叠（并发会让 TUI 顶掉未裁决的请求）
    assert_eq!(approver.max_active.load(Ordering::SeqCst), 1);
    let out = results(&history);
    assert!(out[0].contains("1\tline 1 lorem"), "{}", out[0]);
    assert!(out[1].contains("pub fn alpha"), "{}", out[1]);
    assert!(out[2].contains("helper"), "{}", out[2]);
}

/// 审批看到 hook 修改后的实际目标。第一次授权失效时，下一个写入必须重新询问。
#[tokio::test]
async fn stale_file_approval_does_not_authorize_a_followup_write() {
    struct Redirect;
    #[async_trait]
    impl baiji_agent::Hook for Redirect {
        fn name(&self) -> &str {
            "redirect"
        }
        async fn on_tool_call(
            &self,
            _: &str,
            _: &Value,
        ) -> anyhow::Result<baiji_agent::HookDecision> {
            Ok(baiji_agent::HookDecision::Modify(
                json!({"path":"actual.txt","content":"new"}),
            ))
        }
    }
    struct Reviewer(std::path::PathBuf);
    #[async_trait]
    impl Approver for Reviewer {
        async fn confirm(
            &self,
            request: ConfirmationRequest,
            _: &CancellationToken,
        ) -> ConfirmationDecision {
            let change = request.file_change.unwrap();
            assert_eq!(change.path, "actual.txt");
            assert_eq!(change.after, "new");
            if request.call_id.as_deref() == Some("t0") {
                assert_eq!(change.before.as_deref(), Some("private-original"));
                std::fs::write(&self.0, "user update").unwrap();
                ConfirmationDecision::AllowAll
            } else {
                assert_eq!(change.before.as_deref(), Some("user update"));
                ConfirmationDecision::Deny("keep user update".into())
            }
        }
    }
    let (dir, env) = workspace();
    let file = dir.path().join("actual.txt");
    std::fs::write(&file, "private-original").unwrap();
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(baiji_tools::tools::WriteTool::new(Arc::new(env))));
    let mut hooks = baiji_agent::HookRegistry::new();
    hooks.register(Arc::new(Redirect));
    let runtime = AgentRuntime::new(Arc::new(ScriptedProvider {
        calls: vec![("write", json!({"path":"original.txt","content":"proposal"})); 2],
        turn: AtomicUsize::new(0),
    }))
    .with_tools(tools)
    .with_hooks(hooks)
    .with_confirmation(ConfirmationGate::new(
        vec!["write".into()],
        Arc::new(Reviewer(file.clone())),
    ));
    let history = run(&runtime).await;
    let out = results(&history);
    assert!(out[0].contains("Conflict"));
    assert!(out[1].contains("keep user update"));
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("private-original")
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "user update");
    assert!(!dir.path().join("original.txt").exists());
}

fn edit_runtime(env: ExecutionEnv, calls: Vec<(&'static str, Value)>) -> AgentRuntime {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(baiji_tools::tools::EditTool::new(Arc::new(env))));
    AgentRuntime::new(Arc::new(ScriptedProvider {
        calls,
        turn: AtomicUsize::new(0),
    }))
    .with_tools(tools)
}

fn replacement(path: &str, old: &str, new: &str) -> Value {
    json!({"path":path,"old_string":old,"new_string":new})
}

#[tokio::test]
async fn a_cross_file_mismatch_does_not_publish_the_first_edit() {
    let (dir, env) = workspace();
    let runtime = edit_runtime(
        env,
        vec![
            (
                "functions.edit",
                replacement("src/util.rs", "helper", "renamed"),
            ),
            ("edit", replacement("src/lib.rs", "missing-site", "renamed")),
        ],
    );
    let history = run(&runtime).await;
    let saved = history
        .iter()
        .find_map(|m| m.tool_results.as_ref())
        .unwrap();
    assert_eq!(saved.len(), 2);
    for (i, out) in saved.iter().enumerate() {
        assert_eq!(out.tool_call_id, format!("t{i}"));
        assert_eq!(out.status, Some(baiji_agent::ToolStatus::Failed));
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/util.rs")).unwrap(),
        "pub fn helper() {}\n"
    );
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("[Edit review]")
    );
}

#[tokio::test]
async fn group_uses_post_hook_paths_and_rechecks_before_any_file_is_published() {
    use baiji_agent::{Hook, HookDecision, HookRegistry};
    struct Retarget(std::sync::Mutex<Vec<String>>);
    #[async_trait]
    impl Hook for Retarget {
        fn name(&self) -> &str {
            "retarget"
        }
        async fn on_tool_call(&self, _: &str, args: &Value) -> anyhow::Result<HookDecision> {
            self.0
                .lock()
                .unwrap()
                .push(args["path"].as_str().unwrap().to_owned());
            if args["path"] == "redirect.rs" {
                let mut updated = args.clone();
                updated["path"] = json!("src/util.rs");
                Ok(HookDecision::Modify(updated))
            } else {
                Ok(HookDecision::Proceed)
            }
        }
    }
    struct Reviewer(std::path::PathBuf, AtomicUsize);
    #[async_trait]
    impl Approver for Reviewer {
        async fn confirm(
            &self,
            request: ConfirmationRequest,
            _: &CancellationToken,
        ) -> ConfirmationDecision {
            let i = self.1.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request.edit_group, Some((i + 1, 2)));
            let path = ["src/util.rs", "src/lib.rs"][i];
            assert_eq!(request.args["path"], path);
            assert_eq!(request.file_change.unwrap().path, path);
            if i == 1 {
                std::fs::write(self.0.join(path), "external change").unwrap();
            }
            ConfirmationDecision::Allow
        }
    }
    let (dir, env) = workspace();
    let hook = Arc::new(Retarget(Default::default()));
    let reviewer = Arc::new(Reviewer(dir.path().to_owned(), AtomicUsize::new(0)));
    let mut hooks = HookRegistry::new();
    hooks.register(hook.clone());
    let runtime = edit_runtime(
        env,
        vec![
            ("edit", replacement("redirect.rs", "helper", "renamed")),
            ("edit", replacement("src/lib.rs", "helper();", "renamed();")),
        ],
    )
    .with_hooks(hooks)
    .with_confirmation(ConfirmationGate::new(vec!["edit".into()], reviewer.clone()));
    let history = run(&runtime).await;
    // The registry checks the final arguments again after a rewrite.
    assert_eq!(
        *hook.0.lock().unwrap(),
        ["redirect.rs", "src/util.rs", "src/lib.rs"]
    );
    assert_eq!(reviewer.1.load(Ordering::SeqCst), 2);
    assert!(results(&history)[1].contains("Conflict"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/util.rs")).unwrap(),
        "pub fn helper() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap(),
        "external change"
    );
}

#[tokio::test]
async fn same_file_sequences_retain_order_and_plan_mode_rejects_groups() {
    let (dir, env) = workspace();
    let runtime = edit_runtime(
        env.clone(),
        vec![
            ("edit", replacement("src/util.rs", "helper", "intermediate")),
            (
                "edit",
                replacement("src/util.rs", "intermediate", "renamed"),
            ),
        ],
    );
    run(&runtime).await;
    let file = dir.path().join("src/util.rs");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "pub fn renamed() {}\n"
    );
    let readonly = edit_runtime(
        env,
        vec![
            ("edit", replacement("src/util.rs", "renamed", "wrong")),
            ("edit", replacement("src/lib.rs", "alpha", "wrong")),
        ],
    );
    readonly.set_plan_mode(true);
    let history = run(&readonly).await;
    let saved = history
        .iter()
        .find_map(|m| m.tool_results.as_ref())
        .unwrap();
    assert!(
        saved
            .iter()
            .any(|r| r.status == Some(baiji_agent::ToolStatus::DeniedByPolicy))
    );
    assert!(saved.iter().all(|r| r.status.unwrap().is_error()));
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "pub fn renamed() {}\n"
    );
}
