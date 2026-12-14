//! Reproducible local workloads. No model key, server or network access.
use anyhow::Result;
use async_trait::async_trait;
use baiji_agent::{AgentRuntime, AgentTool, SteeringQueue, ToolRegistry};
use baiji_ai::{ChatRequest, ChatResponse, Message, Protocol, Provider, StreamChunk, ToolResult};
use baiji_harness::{AgentHarness, CompactionPolicy, JsonlStore, Record, Session};
use baiji_tools::ExecutionEnv;
use futures::{StreamExt, stream::BoxStream};
use serde_json::{Value, json};
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const SAMPLES: usize = 21;

fn measure(name: &str, mut sample: impl FnMut() -> Duration) {
    sample();
    let mut times: Vec<_> = (0..SAMPLES).map(|_| sample()).collect();
    times.sort_unstable();
    println!(
        "{name:24} median {:9.3} ms   p95 {:9.3} ms",
        times[SAMPLES / 2].as_secs_f64() * 1000.0,
        times[SAMPLES * 95 / 100].as_secs_f64() * 1000.0
    );
}

struct Script(AtomicUsize);

#[async_trait]
impl Provider for Script {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!()
    }
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamChunk>>> {
        black_box(&request);
        let n = self.0.fetch_add(1, Ordering::Relaxed);
        let chunks = if n < 8 {
            vec![
                StreamChunk::ToolCallStart {
                    id: n.to_string(),
                    name: "probe".into(),
                },
                StreamChunk::Done,
            ]
        } else {
            vec![StreamChunk::Content("ok".into()), StreamChunk::Done]
        };
        Ok(futures::stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
    fn protocol(&self) -> Protocol {
        Protocol::OpenAIChat
    }
    fn model(&self) -> &str {
        "local-mock"
    }
    fn provider_name(&self) -> &str {
        "local-mock"
    }
}

struct Probe;

#[async_trait]
impl AgentTool for Probe {
    fn name(&self) -> &str {
        "probe"
    }
    fn description(&self) -> &str {
        "No IO"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn execute(&self, _: Value) -> Result<baiji_agent::ToolOutput> {
        Ok(baiji_agent::ToolOutput::ok("ok"))
    }
}

fn main() -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root)?;
    for i in 0..200 {
        let code: String = (0..20)
            .map(|j| format!("pub fn search_route_{i}_{j}(x: usize) -> usize {{ x + {i} }}\n"))
            .collect();
        std::fs::write(root.join(format!("routes_{i}.rs")), code)?;
    }
    let tools = baiji_tools::builtin_tools(ExecutionEnv::new(&root));
    let search = tools.iter().find(|t| t.name() == "search").unwrap();
    let mut step = 0;
    for edited in [false, true] {
        measure(
            if edited {
                "search/one-file-edit"
            } else {
                "search/warm"
            },
            || {
                step += 1;
                if edited {
                    std::fs::write(
                        root.join("routes_0.rs"),
                        format!("pub fn changed_{step}() {{}}\n"),
                    )
                    .unwrap();
                }
                let args = json!({"query":format!("search route {}",step%200)});
                let start = Instant::now();
                let result = rt.block_on(search.execute(args)).unwrap();
                assert!(!result.is_error && result.content.contains("matches"));
                start.elapsed()
            },
        );
    }
    let metas: Vec<_> = (0usize..4000)
        .map(|i| baiji_harness::SessionMeta {
            id: format!("session_{i:04}"),
            parent_id: (i % 8 != 0).then(|| format!("session_{:04}", i - 1)),
            project: Some(format!("project_{}", i / 80)),
            title: None,
            created_at: format!("{i:04}"),
        })
        .collect();
    measure("session/tree-4000", || {
        let data = metas.clone();
        let start = Instant::now();
        let tree = baiji_harness::SessionTree::from_metas(data);
        let rows = tree.flattened();
        assert_eq!(rows.len(), 4000);
        assert_eq!(rows[7].0, 7);
        black_box(&rows);
        start.elapsed()
    });
    let sessions = temp.path().join("sessions");
    let store = JsonlStore::new(&sessions);
    let mut session = Session::new(None);
    let id = session.meta.id.clone();
    let mut log = BufWriter::new(std::fs::File::create(sessions.join(format!("{id}.jsonl")))?);
    writeln!(
        log,
        "{}",
        serde_json::to_string(&Record::Started {
            meta: session.meta.clone()
        })?
    )?;
    for i in 0..256 {
        let mut assistant = Message::assistant("checking");
        assistant.tool_calls = Some(vec![baiji_ai::ToolCall {
            id: i.to_string(),
            name: "probe".into(),
            arguments: json!({}),
        }]);
        let mut result = Message::tool("");
        result.tool_results = Some(vec![ToolResult {
            status: None,
            tool_call_id: i.to_string(),
            content: "abcd".repeat(1024),
        }]);
        for message in [
            Message::user("inspect"),
            assistant,
            result,
            Message::assistant("ok"),
        ] {
            writeln!(
                log,
                "{}",
                serde_json::to_string(&Record::Message {
                    message: message.clone()
                })?
            )?;
            session.messages.push(message);
        }
    }
    log.flush()?;
    drop(log);
    measure("context/estimate-1MiB", || {
        let start = Instant::now();
        black_box(baiji_harness::estimate_tokens(black_box(&session.messages)));
        start.elapsed()
    });
    measure("session/load-1MiB", || {
        let start = Instant::now();
        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.messages.len(), 1024);
        start.elapsed()
    });
    let recall = baiji_harness::RecallTool::new(
        &sessions,
        None,
        Arc::new(std::sync::RwLock::new(Some(id.clone()))),
    );
    for (label, args, expected) in [
        (
            "recall/current-hit",
            json!({"scope": "current", "query": "inspect"}),
            "#0 user",
        ),
        (
            "recall/project-miss",
            json!({"query": "unmatched"}),
            "No matches",
        ),
        (
            "recall/range",
            json!({"session": "current", "start": 128, "end": 134}),
            "#128 user",
        ),
    ] {
        measure(label, || {
            let start = Instant::now();
            let result = rt.block_on(recall.execute(args.clone())).unwrap();
            assert!(!result.is_error && result.content.contains(expected));
            start.elapsed()
        });
    }
    let line = format!("{}\n", "x".repeat(63));
    let page_env = Arc::new(ExecutionEnv::new(&root).with_ctx_store(temp.path().join("paging")));
    std::fs::write(root.join("page.txt"), line.repeat(16384))?;
    let handle = page_env.spill(&line.repeat(131072)).unwrap();
    let read = baiji_tools::tools::ReadTool::new(page_env.clone());
    let expand = baiji_tools::tools::ExpandTool::new(page_env);
    measure("read/range-1MiB", || {
        let start = Instant::now();
        let result = rt
            .block_on(read.execute(json!({"path":"page.txt","offset":65,"limit":16})))
            .unwrap();
        assert!(
            !result.is_error
                && result.content.starts_with("65\tx")
                && result.content.lines().count() == 16
        );
        start.elapsed()
    });
    measure("expand/range-8MiB", || {
        let start = Instant::now();
        let result = rt
            .block_on(expand.execute(json!({"handle": handle,"offset":65,"limit":16})))
            .unwrap();
        assert!(
            !result.is_error
                && result.content.starts_with("65\tx")
                && result.content.lines().count() == 16
        );
        start.elapsed()
    });
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Probe));
    let script = Arc::new(Script(AtomicUsize::new(0)));
    let runtime = Arc::new(AgentRuntime::new(script.clone()).with_tools(registry));
    runtime.set_context_budget(1_000_000);
    let cancel = CancellationToken::new();
    let steering = SteeringQueue::new();
    measure("runtime/9-turns", || {
        let mut history = session.messages.clone();
        history.push(Message::user("run"));
        script.0.store(0, Ordering::Relaxed);
        let (tx, _rx) = mpsc::unbounded_channel();
        let start = Instant::now();
        let answer = rt
            .block_on(runtime.run("system", &mut history, &tx, &cancel, &steering))
            .unwrap();
        assert_eq!(answer, "ok");
        start.elapsed()
    });
    let mut harness = AgentHarness::load(runtime, sessions, &id)?;
    harness.set_compaction_policy(CompactionPolicy {
        max_estimated_tokens: 1_000_000,
        keep_recent_turns: 6,
    });
    harness.set_ctx_store(temp.path().join("ctx"));
    measure("harness/single-turn", || {
        script.0.store(8, Ordering::Relaxed);
        let (tx, _rx) = mpsc::unbounded_channel();
        let start = Instant::now();
        assert_eq!(
            rt.block_on(harness.run("next", &tx, &cancel, &steering))
                .unwrap(),
            "ok"
        );
        start.elapsed()
    });
    Ok(())
}
