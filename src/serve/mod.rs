//! `baiji serve`：常驻进程模式，通过标准输入输出与桌宠交换按行分隔的 JSON 消息。
//!
//! 结构：
//! - 一个写任务独占输出，所有回应、通知、审批请求都经同一个 outbox 发出，顺序即发送顺序；
//! - 读循环逐行分发请求，自己从不等待某次运行；
//! - 每次 `run/start` 一个任务：读图片 → 准备 → 回 sessionId → 跑 harness → 发出恰好一个终结事件；
//! - 输入结束时取消全部运行，最多等 [`SHUTDOWN_GRACE`]，写完剩下的行后返回。
//!
//! 对端能依赖的顺序：
//! - `run/start` 的回应排在这次运行的所有 `run/event` 之前；
//! - 终结事件（或读图片、准备失败时的错误回应）是这次运行的最后一行；它发出时运行已经注销，
//!   同一个 runId 可以马上再用，会话文件也已经写完（运行中 panic 除外：
//!   此时发出的是顶替的 failed，会话文件可能停在写到一半的状态）；
//! - `run/cancel` 回 `cancelled: true` 时，这次运行的终结事件一定排在这条回应之后。

pub mod approver;
pub mod backend;
pub mod events;
pub mod images;
pub mod status;
pub mod wire;

use crate::assemble::SessionNotFound;
use approver::{Approvals, OrderedApprover, RemoteApprover, StartedCalls};
use baiji_agent::{AgentEvent, SteeringQueue};
use baiji_harness::AgentHarness;
use futures::FutureExt as _;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use wire::{Incoming, Outbox, RunStart, WireError};

/// 运行所需的一切由后端提供：`status` 的内容，以及按请求组装好的 harness
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    fn status(&self) -> status::StatusInfo;
    /// 按 cwd / 会话 / 临时放行目录组装一次运行。approver 已绑定这个 runId。
    /// 会话不存在时返回的错误可以 downcast 成 assemble::SessionNotFound
    async fn prepare(
        &self,
        start: &wire::RunStart,
        approver: Arc<dyn baiji_agent::Approver>,
    ) -> anyhow::Result<AgentHarness>;
}

/// 输入结束后等运行收尾的上限，到时还没结束的运行直接放弃
pub const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);

/// 准备或运行中 panic 时报给桌宠的错误（panic 的细节只写到标准错误）
pub const INTERNAL_ERROR: &str = "baiji 内部错误";

/// 审批请求等它那次调用的 tool_started 写出的上限；超时照样发出（少一条事件也不卡住运行）
const CALL_WAIT: Duration = Duration::from_secs(2);

/// `baiji serve` 的真实入口：标准输入输出 + 读真实配置的后端，直到标准输入结束。
///
/// 标准输出只给协议消息；日志走 tracing（写到 `~/.baiji/logs`），致命错误由调用方写标准错误
pub async fn run(baiji_dir: std::path::PathBuf) -> anyhow::Result<()> {
    let global = crate::config::AppConfig::default_path()?;
    serve(
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        Arc::new(backend::ConfigBackend::new(baiji_dir, global)),
    )
    .await
}

/// 跑 serve 循环，直到输入结束。
///
/// `output` 只写协议消息，一行一条。输入结束返回 `Ok(())`；读输入出错时同样收尾，然后返回错误
pub async fn serve<R, W>(mut input: R, output: W, backend: Arc<dyn Backend>) -> anyhow::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out, lines) = mpsc::unbounded_channel();
    let finish = CancellationToken::new();
    let writer = tokio::spawn(write_lines(output, lines, finish.clone()));
    let server = Arc::new(Server {
        backend,
        out,
        approvals: Approvals::new(),
        runs: Mutex::new(HashMap::new()),
        next_serial: AtomicU64::new(1),
    });

    let mut line = Vec::new();
    let read_result = loop {
        line.clear();
        match input.read_until(b'\n', &mut line).await {
            Ok(0) => break Ok(()),
            Ok(_) => server.handle_line(&line),
            Err(e) => break Err(e),
        }
    };
    if let Err(e) = &read_result {
        warn!("stopped reading the protocol input: {e}");
    }

    server.shutdown().await;
    // 收不住的运行可能还握着 outbox，所以不靠「发送端全部释放」来结束写任务，
    // 而是让它关掉通道、写完已排队的行就退出
    drop(server);
    finish.cancel();
    if let Err(e) = writer.await {
        warn!("the output writer stopped abnormally: {e}");
    }
    read_result.map_err(|e| anyhow::Error::new(e).context("reading the protocol input failed"))
}

/// 写任务：逐行写出，每行补换行并 flush。
///
/// `finish` 触发后关闭通道（之后的发送都会失败），把已排队的行写完再退出；
/// 写出失败（对端不读了）时直接退出，之后的发送同样失败
async fn write_lines<W>(
    mut output: W,
    mut lines: UnboundedReceiver<String>,
    finish: CancellationToken,
) where
    W: AsyncWrite + Unpin,
{
    let mut closing = false;
    loop {
        let line = tokio::select! {
            // 先取排队的行，保证关闭前已发出的都能写出去
            biased;
            line = lines.recv() => line,
            _ = finish.cancelled(), if !closing => {
                lines.close();
                closing = true;
                continue;
            }
        };
        let Some(line) = line else { break };
        if let Err(e) = write_line(&mut output, &line).await {
            warn!("stopped writing the protocol output: {e}");
            return;
        }
    }
    let _ = output.shutdown().await;
}

async fn write_line<W: AsyncWrite + Unpin>(output: &mut W, line: &str) -> std::io::Result<()> {
    output.write_all(line.as_bytes()).await?;
    output.write_all(b"\n").await?;
    output.flush().await
}

/// 登记表里的一次运行
struct RunSlot {
    /// 进程内唯一的编号：任务注销时确认表里登记的还是自己
    serial: u64,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl RunSlot {
    /// 任务还没结束（panic 已在任务里接住；这里再兜一层，任务意外中止也不占着 runId）
    fn is_live(&self) -> bool {
        !self.task.is_finished()
    }
}

/// 读循环与各运行任务共享的状态
struct Server {
    backend: Arc<dyn Backend>,
    out: Outbox,
    approvals: Arc<Approvals>,
    /// runId → 正在跑的运行。登记、查重、取消和注销都在这把锁里完成，锁里从不 await
    runs: Mutex<HashMap<String, RunSlot>>,
    next_serial: AtomicU64,
}

impl Server {
    /// 写往输出；写任务已经退出时发送失败，没有别的可做
    fn send(&self, line: String) {
        let _ = self.out.send(line);
    }

    /// 处理读到的一行（含换行符）
    fn handle_line(self: &Arc<Self>, raw: &[u8]) {
        let Ok(line) = std::str::from_utf8(raw) else {
            warn!(
                "ignoring an input line that is not UTF-8 ({} bytes)",
                raw.len()
            );
            return;
        };
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        match wire::parse_line(line) {
            Some(Incoming::Request { id, method, params }) => self.dispatch(id, &method, &params),
            Some(Incoming::Response { id, result, error }) => {
                self.answer_approval(&id, result, error)
            }
            // 只记长度，不记内容：输入里可能有用户的提问
            None => warn!(
                "ignoring an input line that is not a protocol message ({} bytes)",
                line.len()
            ),
        }
    }

    fn dispatch(self: &Arc<Self>, id: Value, method: &str, params: &Value) {
        match method {
            "status" => self.send(wire::response(&id, self.backend.status().to_json())),
            "run/start" => self.start_run(id, params),
            "run/cancel" => self.cancel_run(&id, params),
            other => self.send(wire::error_response(
                &id,
                wire::METHOD_NOT_FOUND,
                &format!("unknown method {other}"),
            )),
        }
    }

    /// 桌宠对 approval/request 的回答：带 error 或没有 decision 都按拒绝处理
    fn answer_approval(&self, id: &Value, result: Option<Value>, error: Option<WireError>) {
        let Some(id) = id.as_u64() else {
            debug!("ignoring a response whose id is not one of our approval ids");
            return;
        };
        let decision = match error {
            Some(_) => None,
            None => result
                .as_ref()
                .and_then(|r| r.get("decision"))
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        if !self.approvals.resolve(id, decision) {
            // 运行已取消或已回答过：迟到的回答直接丢弃
            debug!("no pending approval {id}");
        }
    }

    fn start_run(self: &Arc<Self>, id: Value, params: &Value) {
        let start = match wire::parse_run_start(params) {
            Ok(start) => start,
            Err(message) => {
                self.send(wire::error_response(&id, wire::INVALID_PARAMS, &message));
                return;
            }
        };
        // 查重、spawn、登记在同一把锁里：任务结束时要先拿到这把锁才能注销，
        // 所以不会出现「任务已经注销完，登记才写进去」而留下死条目
        let mut runs = self.runs.lock().unwrap();
        if runs.get(&start.run_id).is_some_and(RunSlot::is_live) {
            let message = format!("run {} is already running", start.run_id);
            self.send(wire::error_response(&id, wire::INVALID_PARAMS, &message));
            return;
        }
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let cancel = CancellationToken::new();
        let run_id = start.run_id.clone();
        let task = tokio::spawn(Arc::clone(self).run(id, start, cancel.clone(), serial));
        runs.insert(
            run_id,
            RunSlot {
                serial,
                cancel,
                task,
            },
        );
    }

    fn cancel_run(&self, id: &Value, params: &Value) {
        let run_id = match wire::parse_run_id(params) {
            Ok(run_id) => run_id,
            Err(message) => {
                self.send(wire::error_response(id, wire::INVALID_PARAMS, &message));
                return;
            }
        };
        let runs = self.runs.lock().unwrap();
        // 已经取消过的运行正在收尾，不算「这次取消了它」
        let live = runs
            .get(&run_id)
            .filter(|slot| slot.is_live() && !slot.cancel.is_cancelled());
        // 先回应再取消（都在锁里）：运行的终结事件要等锁，必然排在这条回应之后
        self.send(wire::response(id, json!({ "cancelled": live.is_some() })));
        if let Some(slot) = live {
            slot.cancel.cancel();
        }
    }

    /// 一次运行的任务：跑完后发出最后一行并注销
    async fn run(
        self: Arc<Self>,
        id: Value,
        start: RunStart,
        cancel: CancellationToken,
        serial: u64,
    ) {
        let last_line = self.drive(&id, &start, &cancel).await;
        self.finish(&start.run_id, serial, last_line);
    }

    /// 读图片、准备并跑完这次运行，返回它的最后一行：读图片或准备失败时是错误回应，否则是终结事件
    async fn drive(&self, id: &Value, start: &RunStart, cancel: &CancellationToken) -> String {
        // 图片先于准备读好：读不到、太大都当作参数错误，不建会话，也不发任何 run/event。
        // 读文件放到阻塞线程上，不占着异步线程
        let images = if start.images.is_empty() {
            Vec::new()
        } else {
            let refs = start.images.clone();
            match tokio::task::spawn_blocking(move || images::load_images(&refs)).await {
                Ok(Ok(parts)) => parts,
                Ok(Err(message)) => {
                    return wire::error_response(id, wire::INVALID_PARAMS, &message);
                }
                Err(_) => {
                    warn!("reading the images of run {} panicked", start.run_id);
                    return wire::error_response(id, wire::RUN_START_FAILED, INTERNAL_ERROR);
                }
            }
        };
        // 转发方写出 tool_started 后登记调用 id，审批人等到登记才发 approval/request
        let started = Arc::new(StartedCalls::default());
        let approver = Arc::new(OrderedApprover::new(
            RemoteApprover::new(
                start.run_id.clone(),
                self.out.clone(),
                self.approvals.clone(),
            ),
            started.clone(),
            CALL_WAIT,
        ));
        // 后端或运行里的 panic 不能让任务悄悄消失：桌宠照样要收到结尾，runId 照样要空出来
        let prepared = AssertUnwindSafe(self.backend.prepare(start, approver))
            .catch_unwind()
            .await;
        let mut harness = match prepared {
            Ok(Ok(harness)) => harness,
            // 准备失败不发任何 run/event
            Ok(Err(e)) => return prepare_error(id, &e),
            Err(_) => {
                warn!("preparing run {} panicked", start.run_id);
                return wire::error_response(id, wire::RUN_START_FAILED, INTERNAL_ERROR);
            }
        };
        self.send(wire::response(
            id,
            json!({ "sessionId": harness.session().meta.id }),
        ));
        let terminal = if cancel.is_cancelled() {
            // 准备期间就被取消了：不再开始
            json!({ "type": "cancelled" })
        } else {
            // panic 时转发也一起丢弃，留着的终结事件不会发出，由这里的 failed 顶替
            AssertUnwindSafe(self.run_harness(&mut harness, start, images, cancel, &started))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    warn!("run {} panicked", start.run_id);
                    json!({ "type": "failed", "error": INTERNAL_ERROR })
                })
        };
        run_event_line(&start.run_id, terminal)
    }

    /// 跑 harness，同时把事件转发出去；返回这次运行唯一的终结事件。
    ///
    /// 提问后面接上每张图的占位行，会话里留下的就是这段文字；图片本身只随这一轮发给模型。
    /// 没有图片时和 `harness.run(prompt, …)` 完全一样
    async fn run_harness(
        &self,
        harness: &mut AgentHarness,
        start: &RunStart,
        images: Vec<baiji_ai::ImagePart>,
        cancel: &CancellationToken,
        started: &StartedCalls,
    ) -> Value {
        let (tx, rx) = mpsc::unbounded_channel();
        let input = images::input_with_placeholders(&start.prompt, &start.images);
        let run = async move {
            let result = harness
                .run_with_images(input, images, &tx, cancel, &SteeringQueue::new())
                .await;
            // 发送端释放后转发才会结束（harness 返回前已把事件全部交给 tx）
            drop(tx);
            result
        };
        let (result, terminal) = tokio::join!(run, self.forward(rx, &start.run_id, started));
        // 运行时每次运行恰好发一个终结事件；harness 在运行时开始前就出错时没有，这里补上
        terminal.unwrap_or_else(|| match &result {
            _ if cancel.is_cancelled() => json!({ "type": "cancelled" }),
            Ok(answer) => json!({ "type": "completed", "answer": answer }),
            Err(e) => json!({ "type": "failed", "error": format!("{e:#}") }),
        })
    }

    /// 把运行时事件包成 run/event 发出。
    ///
    /// tool_started 那一行交给 outbox 之后才登记调用 id：等它的审批请求只会排在这一行之后。
    ///
    /// 终结事件先留着，交给 [`Server::finish`] 和注销一起发：这样它一定是这次运行的最后一行，
    /// 发出时 harness 也已经把会话写完（桌宠紧接着续这个会话不会读到写了一半的文件）。
    /// 例外是运行中 panic：这时转发被丢弃、由 failed 顶替，会话文件可能没写完
    async fn forward(
        &self,
        mut agent_events: UnboundedReceiver<AgentEvent>,
        run_id: &str,
        started: &StartedCalls,
    ) -> Option<Value> {
        let mut terminal = None;
        while let Some(agent_event) = agent_events.recv().await {
            let Some(event) = events::run_event(&agent_event) else {
                continue;
            };
            if events::is_terminal(&event) {
                // 万一多出来，只留第一个
                terminal.get_or_insert(event);
                continue;
            }
            self.send(run_event_line(run_id, event));
            match &agent_event {
                AgentEvent::ToolStarted { id, .. } => started.started(id),
                AgentEvent::ToolFinished { id, .. } => started.finished(id),
                _ => {}
            }
        }
        terminal
    }

    /// 发出这次运行的最后一行并注销，两步在登记表的锁里一起完成。
    ///
    /// 对端收到最后一行时同一个 runId 已经空出来；run/cancel 也不会在它之后还回 cancelled: true
    fn finish(&self, run_id: &str, serial: u64, last_line: String) {
        let mut runs = self.runs.lock().unwrap();
        self.send(last_line);
        // 收尾阶段登记表已经清空；其余情况下表里的就是自己，确认一下再删
        if runs.get(run_id).is_some_and(|slot| slot.serial == serial) {
            runs.remove(run_id);
        }
    }

    /// 输入结束：取消全部运行，最多等 SHUTDOWN_GRACE，还没结束的直接放弃
    async fn shutdown(&self) {
        let slots: Vec<RunSlot> = self.runs.lock().unwrap().drain().map(|(_, s)| s).collect();
        for slot in &slots {
            slot.cancel.cancel();
        }
        let mut tasks: Vec<JoinHandle<()>> = slots.into_iter().map(|slot| slot.task).collect();
        let stopped =
            tokio::time::timeout(SHUTDOWN_GRACE, futures::future::join_all(tasks.iter_mut()))
                .await
                .is_ok();
        if !stopped {
            let stuck = tasks.iter().filter(|task| !task.is_finished()).count();
            warn!("{stuck} run(s) did not stop within {SHUTDOWN_GRACE:?}; giving up on them");
            for task in &tasks {
                task.abort();
            }
        }
    }
}

/// 准备失败的回应：会话不存在回 -32004，其余回 -32000（消息带上完整的错误链）
fn prepare_error(id: &Value, error: &anyhow::Error) -> String {
    match error.downcast_ref::<SessionNotFound>() {
        Some(missing) => wire::error_response(
            id,
            wire::SESSION_NOT_FOUND,
            &format!("session {} not found", missing.0),
        ),
        None => wire::error_response(id, wire::RUN_START_FAILED, &format!("{error:#}")),
    }
}

fn run_event_line(run_id: &str, event: Value) -> String {
    wire::notification("run/event", json!({ "runId": run_id, "event": event }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assemble::SessionNotFound;
    use async_trait::async_trait;
    use baiji_agent::{AgentRuntime, AgentTool, ConfirmationGate, ToolOutput, ToolRegistry};
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, Provider, Role, StreamChunk};
    use baiji_harness::{AgentHarness, JsonlStore};
    use futures::StreamExt as _;
    use futures::stream::BoxStream;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };
    use tokio::task::JoinHandle;

    /// 等一条消息的上限：超时就失败，测试不会卡住
    const RECV_TIMEOUT: Duration = Duration::from_secs(5);
    /// 输入结束后 serve 必须在这段时间内返回
    const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

    /// 按 prompt 走脚本：含 note 的先调一次 note 工具再回答，含 panic 的直接 panic，
    /// 其余直接回答「你好」
    struct ScriptProvider {
        note: bool,
        panic: bool,
        calls: AtomicU32,
        /// 每次请求里最后一条用户消息（模型这一轮看到的提问和图片）
        seen: Arc<Mutex<Vec<SeenUser>>>,
    }

    /// 模型看到的一条用户消息：文字，以及每张图片的 (MIME 类型, base64)
    #[derive(Debug, Clone, PartialEq)]
    struct SeenUser {
        content: String,
        images: Vec<(String, String)>,
    }

    impl ScriptProvider {
        fn new(prompt: &str, seen: Arc<Mutex<Vec<SeenUser>>>) -> Self {
            Self {
                note: prompt.contains("note"),
                panic: prompt.contains("panic"),
                calls: AtomicU32::new(0),
                seen,
            }
        }
    }

    #[async_trait]
    impl Provider for ScriptProvider {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            request: ChatRequest,
        ) -> anyhow::Result<BoxStream<'static, anyhow::Result<StreamChunk>>> {
            if let Some(user) = request.messages.iter().rev().find(|m| m.role == Role::User) {
                self.seen.lock().unwrap().push(SeenUser {
                    content: user.content.clone(),
                    images: user
                        .images
                        .iter()
                        .map(|i| (i.mime_type.clone(), i.data.to_string()))
                        .collect(),
                });
            }
            if self.panic {
                panic!("scripted provider panic");
            }
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let chunks = if self.note && n == 1 {
                vec![
                    StreamChunk::ToolCallStart {
                        id: "c1".into(),
                        name: "note".into(),
                    },
                    StreamChunk::ToolCallArguments {
                        id: "c1".into(),
                        arguments: "{\"text\":\"hi\"}".into(),
                    },
                    StreamChunk::Done,
                ]
            } else if self.note {
                vec![StreamChunk::Content("记下了".into()), StreamChunk::Done]
            } else {
                vec![
                    StreamChunk::Content("你".into()),
                    StreamChunk::Content("好".into()),
                    StreamChunk::Done,
                ]
            };
            Ok(futures::stream::iter(chunks.into_iter().map(Ok)).boxed())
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

    /// 需要审批的工具：执行时把 text 记进共享列表
    struct NoteTool {
        notes: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl AgentTool for NoteTool {
        fn name(&self) -> &str {
            "note"
        }
        fn description(&self) -> &str {
            "saves a note"
        }
        fn parameters(&self) -> Value {
            json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            })
        }
        async fn execute(&self, args: Value) -> anyhow::Result<ToolOutput> {
            let text = args["text"].as_str().unwrap_or_default().to_string();
            self.notes.lock().unwrap().push(text);
            Ok(ToolOutput::ok("saved"))
        }
    }

    /// 测试用后端：会话存在临时目录里，模型是 ScriptProvider，工具只有 note
    struct TestBackend {
        sessions: TempDir,
        notes: Arc<Mutex<Vec<String>>>,
        seen: Arc<Mutex<Vec<SeenUser>>>,
        fail: bool,
    }

    impl TestBackend {
        fn new(fail: bool) -> Arc<Self> {
            Arc::new(Self {
                sessions: tempfile::tempdir().unwrap(),
                notes: Arc::new(Mutex::new(Vec::new())),
                seen: Arc::new(Mutex::new(Vec::new())),
                fail,
            })
        }

        fn notes(&self) -> Vec<String> {
            self.notes.lock().unwrap().clone()
        }

        /// 模型收到的每次请求里的最后一条用户消息
        fn seen(&self) -> Vec<SeenUser> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn test_status() -> status::StatusInfo {
        status::StatusInfo {
            version: "9.9.9".into(),
            vendor: Some("glm".into()),
            model: None,
            vision_model: None,
            ready: true,
            reason: None,
        }
    }

    #[async_trait]
    impl Backend for TestBackend {
        fn status(&self) -> status::StatusInfo {
            test_status()
        }

        async fn prepare(
            &self,
            start: &wire::RunStart,
            approver: Arc<dyn baiji_agent::Approver>,
        ) -> anyhow::Result<AgentHarness> {
            if self.fail {
                anyhow::bail!("配置坏了");
            }
            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(NoteTool {
                notes: self.notes.clone(),
            }));
            let runtime = Arc::new(
                AgentRuntime::new(Arc::new(ScriptProvider::new(
                    &start.prompt,
                    self.seen.clone(),
                )))
                .with_tools(tools)
                .with_confirmation(ConfirmationGate::new(vec!["note".into()], approver)),
            );
            let sessions = self.sessions.path();
            match &start.session_id {
                Some(id) => {
                    if !JsonlStore::new(sessions).exists(id) {
                        return Err(SessionNotFound(id.clone()).into());
                    }
                    AgentHarness::load(runtime, sessions, id)
                }
                None => AgentHarness::new(runtime, sessions),
            }
        }
    }

    /// 准备永远不结束的后端：用来测输入结束后放弃收不住的运行
    struct StuckBackend;

    #[async_trait]
    impl Backend for StuckBackend {
        fn status(&self) -> status::StatusInfo {
            test_status()
        }

        async fn prepare(
            &self,
            _: &wire::RunStart,
            _: Arc<dyn baiji_agent::Approver>,
        ) -> anyhow::Result<AgentHarness> {
            std::future::pending().await
        }
    }

    /// 准备时直接 panic 的后端
    struct PanickingBackend;

    #[async_trait]
    impl Backend for PanickingBackend {
        fn status(&self) -> status::StatusInfo {
            test_status()
        }

        async fn prepare(
            &self,
            _: &wire::RunStart,
            _: Arc<dyn baiji_agent::Approver>,
        ) -> anyhow::Result<AgentHarness> {
            panic!("scripted prepare panic");
        }
    }

    /// 准备完成后把会话文件换成同名目录：harness 在运行时开始前就写不进会话而出错
    struct BrokenStoreBackend(Arc<TestBackend>);

    #[async_trait]
    impl Backend for BrokenStoreBackend {
        fn status(&self) -> status::StatusInfo {
            self.0.status()
        }

        async fn prepare(
            &self,
            start: &wire::RunStart,
            approver: Arc<dyn baiji_agent::Approver>,
        ) -> anyhow::Result<AgentHarness> {
            let harness = self.0.prepare(start, approver).await?;
            let file = self
                .0
                .sessions
                .path()
                .join(format!("{}.jsonl", harness.session().meta.id));
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            Ok(harness)
        }
    }

    /// 等测试放行才开始准备：用来在准备期间取消
    struct GatedBackend {
        inner: Arc<TestBackend>,
        gate: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Backend for GatedBackend {
        fn status(&self) -> status::StatusInfo {
            self.inner.status()
        }

        async fn prepare(
            &self,
            start: &wire::RunStart,
            approver: Arc<dyn baiji_agent::Approver>,
        ) -> anyhow::Result<AgentHarness> {
            self.gate.notified().await;
            self.inner.prepare(start, approver).await
        }
    }

    /// 测试里的桌宠一端：经 duplex 管道与 serve 相连
    struct Peer {
        reader: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
        server: JoinHandle<anyhow::Result<()>>,
    }

    impl Peer {
        fn start(backend: Arc<dyn Backend>) -> Self {
            let (client, server_side) = tokio::io::duplex(64 * 1024);
            let (r, w) = tokio::io::split(server_side);
            let server = tokio::spawn(serve(BufReader::new(r), w, backend));
            let (reader, writer) = tokio::io::split(client);
            Self {
                reader: BufReader::new(reader).lines(),
                writer,
                server,
            }
        }

        async fn send(&mut self, message: &Value) {
            self.send_raw(&message.to_string()).await;
        }

        /// 原样写一行（测解析不了的行）
        async fn send_raw(&mut self, line: &str) {
            self.writer
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }

        /// 下一条消息；5 秒内没有就失败
        async fn recv(&mut self) -> Value {
            let line = tokio::time::timeout(RECV_TIMEOUT, self.reader.next_line())
                .await
                .expect("no message within 5 seconds")
                .unwrap()
                .expect("serve closed its output");
            serde_json::from_str(&line).unwrap()
        }

        /// 一直收到满足条件的那条为止，返回途中收到的全部（含那一条）
        async fn recv_until(&mut self, done: impl Fn(&Value) -> bool) -> Vec<Value> {
            let mut seen = Vec::new();
            loop {
                let message = self.recv().await;
                let stop = done(&message);
                seen.push(message);
                if stop {
                    return seen;
                }
            }
        }

        /// 收到这次运行的 approval/request 和它的 tool_started 为止。
        ///
        /// serve 保证 tool_started 先于审批请求（顺序本身由专门的测试检查）；这里两条都等，
        /// 不依赖这一点。两条都到了，运行就一定停在审批上，之后不会再有它的消息
        async fn recv_approval(&mut self, run_id: &str) -> (Value, Vec<Value>) {
            let mut approval = None;
            let mut tool_started = false;
            let mut seen = Vec::new();
            while approval.is_none() || !tool_started {
                let message = self.recv().await;
                if message["method"] == "approval/request" && message["params"]["runId"] == run_id {
                    approval = Some(message.clone());
                }
                if event_of(&message, run_id).is_some_and(|e| e["type"] == "tool_started") {
                    tool_started = true;
                }
                seen.push(message);
            }
            (approval.unwrap(), seen)
        }

        /// 关闭写往 serve 的一端（serve 读到输入结束）
        async fn close(&mut self) {
            self.writer.shutdown().await.unwrap();
        }

        /// 等 serve 返回，并要求它返回 Ok
        async fn join(&mut self) {
            let joined = tokio::time::timeout(EXIT_TIMEOUT, &mut self.server)
                .await
                .expect("serve did not return within 3 seconds after the input ended");
            joined.unwrap().unwrap();
        }

        /// 读到 serve 关闭输出为止
        async fn recv_to_end(&mut self) -> Vec<Value> {
            let mut rest = Vec::new();
            loop {
                let line = tokio::time::timeout(RECV_TIMEOUT, self.reader.next_line())
                    .await
                    .expect("serve did not close its output")
                    .unwrap();
                match line {
                    Some(line) => rest.push(serde_json::from_str(&line).unwrap()),
                    None => return rest,
                }
            }
        }
    }

    fn run_start(id: u64, run_id: &str, cwd: &Path, prompt: &str) -> Value {
        json!({
            "id": id,
            "method": "run/start",
            "params": { "runId": run_id, "cwd": cwd.to_str().unwrap(), "prompt": prompt },
        })
    }

    fn run_start_in_session(
        id: u64,
        run_id: &str,
        cwd: &Path,
        prompt: &str,
        session: &str,
    ) -> Value {
        let mut message = run_start(id, run_id, cwd, prompt);
        message["params"]["sessionId"] = json!(session);
        message
    }

    /// 在 run_start 上加 `images`：每项是 (路径, MIME 类型)
    fn run_start_with_images(
        id: u64,
        run_id: &str,
        cwd: &Path,
        prompt: &str,
        images: &[(&Path, &str)],
    ) -> Value {
        let mut message = run_start(id, run_id, cwd, prompt);
        message["params"]["images"] = images
            .iter()
            .map(|(path, mime)| json!({ "path": path.to_str().unwrap(), "mimeType": mime }))
            .collect();
        message
    }

    /// 这次运行的 run/event 里的 event；别的消息返回 None
    fn event_of<'a>(message: &'a Value, run_id: &str) -> Option<&'a Value> {
        (message["method"] == "run/event" && message["params"]["runId"] == run_id)
            .then(|| &message["params"]["event"])
    }

    fn is_terminal_of(message: &Value, run_id: &str) -> bool {
        event_of(message, run_id).is_some_and(events::is_terminal)
    }

    fn events_of(seen: &[Value], run_id: &str) -> Vec<Value> {
        seen.iter()
            .filter_map(|message| event_of(message, run_id).cloned())
            .collect()
    }

    #[tokio::test]
    async fn test_status_unknown_method_and_garbage() {
        let mut peer = Peer::start(TestBackend::new(false));
        peer.send_raw("not json").await;
        peer.send(&json!({"id": 1, "method": "status"})).await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 1, "result": {"version": "9.9.9", "vendor": "glm", "model": null, "visionModel": null, "ready": true}})
        );
        peer.send(&json!({"id": 2, "method": "foo/bar"})).await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 2, "error": {"code": -32601, "message": "unknown method foo/bar"}})
        );
    }

    #[tokio::test]
    async fn test_run_streams_events_then_resumes_the_session() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        let first = peer.recv().await;
        let session = first["result"]["sessionId"].as_str().unwrap().to_string();
        assert!(!session.is_empty());
        assert_eq!(first, json!({"id": 1, "result": {"sessionId": session}}));
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        for message in &seen {
            assert_eq!(message["method"], "run/event", "{message}");
            assert_eq!(message["params"]["runId"], "r1", "{message}");
        }
        assert_eq!(
            events_of(&seen, "r1"),
            vec![
                json!({"type": "turn_started"}),
                json!({"type": "text_delta", "text": "你"}),
                json!({"type": "text_delta", "text": "好"}),
                json!({"type": "completed", "answer": "你好"}),
            ]
        );

        peer.send(&run_start_in_session(
            2,
            "r2",
            cwd.path(),
            "hello",
            &session,
        ))
        .await;
        let resumed = peer.recv().await;
        assert_eq!(resumed["id"], 2);
        assert_eq!(resumed["result"]["sessionId"], session.as_str());
        let seen = peer.recv_until(|m| is_terminal_of(m, "r2")).await;
        assert_eq!(
            events_of(&seen, "r2").last(),
            Some(&json!({"type": "completed", "answer": "你好"}))
        );

        // 收尾后再读会话文件：两问两答
        peer.close().await;
        peer.join().await;
        let stored = JsonlStore::new(backend.sessions.path())
            .load(&session)
            .unwrap();
        assert_eq!(stored.messages.len(), 4);
    }

    #[tokio::test]
    async fn test_approval_allow_runs_the_tool() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, _) = peer.recv_approval("r1").await;
        let n = approval["id"].as_u64().unwrap();
        assert_eq!(
            approval,
            json!({"id": n, "method": "approval/request",
                "params": {"runId": "r1", "tool": "note", "summary": "note"}})
        );

        peer.send(&json!({"id": n, "result": {"decision": "allow"}}))
            .await;
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        let events = events_of(&seen, "r1");
        assert!(
            events.contains(
                &json!({"type": "tool_finished", "callId": "c1", "name": "note",
                "ok": true, "summary": "saved"})
            ),
            "{events:?}"
        );
        assert_eq!(
            events.last(),
            Some(&json!({"type": "completed", "answer": "记下了"}))
        );
        assert_eq!(backend.notes(), vec!["hi".to_string()]);
    }

    #[tokio::test]
    async fn test_approval_deny_reaches_the_model() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, _) = peer.recv_approval("r1").await;
        peer.send(&json!({"id": approval["id"], "result": {"decision": "deny"}}))
            .await;
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        let events = events_of(&seen, "r1");
        let finished = events
            .iter()
            .find(|e| e["type"] == "tool_finished")
            .expect("a tool_finished event");
        assert_eq!(finished["ok"], false);
        assert!(
            finished["summary"]
                .as_str()
                .unwrap()
                .starts_with("[Denied by user]"),
            "{finished}"
        );
        assert!(backend.notes().is_empty());
        assert_eq!(events.last().unwrap()["type"], "completed");
    }

    #[tokio::test]
    async fn test_cancel_during_approval() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        peer.recv_approval("r1").await;
        peer.send(&json!({"id": 9, "method": "run/cancel", "params": {"runId": "r1"}}))
            .await;
        // 先回应，再有运行收尾的事件
        assert_eq!(
            peer.recv().await,
            json!({"id": 9, "result": {"cancelled": true}})
        );
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        let events = events_of(&seen, "r1");
        assert_eq!(events.last(), Some(&json!({"type": "cancelled"})));
        // 等审批的工具被拒，没有执行
        assert_eq!(events[0]["type"], "tool_finished");
        assert_eq!(events[0]["ok"], false);
        assert!(backend.notes().is_empty());

        // 已经结束的运行不能再取消
        peer.send(&json!({"id": 10, "method": "run/cancel", "params": {"runId": "r1"}}))
            .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 10, "result": {"cancelled": false}})
        );
        // 参数不对
        peer.send(&json!({"id": 11, "method": "run/cancel", "params": {}}))
            .await;
        let bad = peer.recv().await;
        assert_eq!(bad["id"], 11);
        assert_eq!(bad["error"]["code"], -32602);
    }

    /// 审批请求应当在 run/start 之后多久内到达：远小于 [`CALL_WAIT`]，
    /// 所以审批人退到超时兜底才发出的话，测试会失败
    const APPROVAL_DEADLINE: Duration = Duration::from_secs(1);

    /// 跑 20 轮：每一轮里 note 调用的 tool_started 都必须先于它的 approval/request 到达，
    /// 而且 approval/request 要在 [`APPROVAL_DEADLINE`] 内到（不是靠 2 秒的超时兜底才发出的）
    async fn assert_tool_started_precedes_its_approval() {
        assert!(APPROVAL_DEADLINE < CALL_WAIT);
        for round in 0..20 {
            let cwd = tempfile::tempdir().unwrap();
            let mut peer = Peer::start(TestBackend::new(false));
            let started = std::time::Instant::now();
            peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
            let seen = peer.recv_until(|m| m["method"] == "approval/request").await;
            let elapsed = started.elapsed();
            assert!(
                seen.iter().any(|m| event_of(m, "r1")
                    .is_some_and(|e| e["type"] == "tool_started" && e["callId"] == "c1")),
                "round {round}: approval/request arrived before tool_started: {seen:?}"
            );
            assert!(
                elapsed < APPROVAL_DEADLINE,
                "round {round}: approval/request took {elapsed:?} (fell back to the {CALL_WAIT:?} wait?)"
            );
        }
    }

    #[tokio::test]
    async fn test_tool_started_precedes_its_approval_current_thread() {
        assert_tool_started_precedes_its_approval().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_tool_started_precedes_its_approval_multi_thread() {
        assert_tool_started_precedes_its_approval().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_two_runs_do_not_mix() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());

        // r1 停在审批上：此前只有 turn_started 和审批前的 tool_started
        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, seen) = peer.recv_approval("r1").await;
        assert_eq!(
            events_of(&seen, "r1"),
            vec![
                json!({"type": "turn_started"}),
                json!({"type": "tool_started", "callId": "c1", "name": "note", "summary": "note"}),
            ]
        );

        // r2 照常跑完，期间所有消息都只属于 r2
        peer.send(&run_start(2, "r2", cwd.path(), "hello")).await;
        let window = peer.recv_until(|m| is_terminal_of(m, "r2")).await;
        assert_eq!(window[0]["id"], 2);
        assert!(window[0]["result"]["sessionId"].is_string());
        for message in &window[1..] {
            assert_eq!(message["method"], "run/event", "{message}");
            assert_eq!(message["params"]["runId"], "r2", "{message}");
        }
        assert_eq!(
            events_of(&window, "r2"),
            vec![
                json!({"type": "turn_started"}),
                json!({"type": "text_delta", "text": "你"}),
                json!({"type": "text_delta", "text": "好"}),
                json!({"type": "completed", "answer": "你好"}),
            ]
        );

        // 回答 r1 的审批：r1 接着跑完，消息都只属于 r1
        peer.send(&json!({"id": approval["id"], "result": {"decision": "allow"}}))
            .await;
        let tail = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        for message in &tail {
            assert_eq!(message["params"]["runId"], "r1", "{message}");
        }
        assert_eq!(
            events_of(&tail, "r1"),
            vec![
                json!({"type": "tool_finished", "callId": "c1", "name": "note", "ok": true, "summary": "saved"}),
                json!({"type": "turn_started"}),
                json!({"type": "text_delta", "text": "记下了"}),
                json!({"type": "completed", "answer": "记下了"}),
            ]
        );
        assert_eq!(backend.notes(), vec!["hi".to_string()]);
    }

    #[tokio::test]
    async fn test_missing_session_bad_params_duplicate_and_prepare_failure() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(TestBackend::new(false));

        peer.send(&run_start_in_session(
            1,
            "r1",
            cwd.path(),
            "hello",
            "nope_1",
        ))
        .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 1, "error": {"code": -32004, "message": "session nope_1 not found"}})
        );

        let mut relative = run_start(2, "r2", cwd.path(), "hello");
        relative["params"]["cwd"] = json!("relative");
        peer.send(&relative).await;
        let bad = peer.recv().await;
        assert_eq!(bad["id"], 2);
        assert_eq!(bad["error"]["code"], -32602);

        // 失败的 r1 没有留下任何东西：同一个 runId 马上可以再用，下一条就是它的回应
        peer.send(&run_start(3, "r1", cwd.path(), "note")).await;
        let (_, seen) = peer.recv_approval("r1").await;
        assert_eq!(seen[0]["id"], 3);
        assert!(seen[0]["result"]["sessionId"].is_string());

        // r1 还停在审批上
        peer.send(&run_start(4, "r1", cwd.path(), "hello")).await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 4, "error": {"code": -32602, "message": "run r1 is already running"}})
        );

        // 准备失败：回 -32000，之后没有这次运行的任何消息
        let mut failing = Peer::start(TestBackend::new(true));
        failing.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        let failed = failing.recv().await;
        assert_eq!(failed["id"], 1);
        assert_eq!(failed["error"]["code"], -32000);
        assert!(
            failed["error"]["message"]
                .as_str()
                .unwrap()
                .contains("配置坏了"),
            "{failed}"
        );
        failing.send(&json!({"id": 2, "method": "status"})).await;
        assert_eq!(failing.recv().await["id"], 2);
    }

    #[tokio::test]
    async fn test_harness_error_before_the_runtime_still_ends_the_run() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(Arc::new(BrokenStoreBackend(TestBackend::new(false))));

        peer.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(seen[0]["id"], 1);
        assert!(seen[0]["result"]["sessionId"].is_string());
        // 运行时没开始，没有别的事件；补上的终结事件带着完整的错误链
        let events = events_of(&seen, "r1");
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["type"], "failed");
        assert!(
            events[0]["error"]
                .as_str()
                .unwrap()
                .starts_with("open session file for "),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn test_a_panicking_run_ends_with_failed_and_frees_the_run_id() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(TestBackend::new(false));

        peer.send(&run_start(1, "r1", cwd.path(), "panic")).await;
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(seen[0]["id"], 1);
        assert!(seen[0]["result"]["sessionId"].is_string());
        let events = events_of(&seen, "r1");
        assert_eq!(
            events.iter().filter(|e| events::is_terminal(e)).count(),
            1,
            "{events:?}"
        );
        assert_eq!(
            events.last(),
            Some(&json!({"type": "failed", "error": "baiji 内部错误"}))
        );

        // 同一个 runId 马上可以再用
        peer.send(&run_start(2, "r1", cwd.path(), "hello")).await;
        let again = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(again[0]["id"], 2);
        assert!(again[0]["result"]["sessionId"].is_string());
        assert_eq!(
            events_of(&again, "r1").last(),
            Some(&json!({"type": "completed", "answer": "你好"}))
        );
    }

    #[tokio::test]
    async fn test_a_panicking_prepare_still_answers_the_start() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(Arc::new(PanickingBackend));

        // 两次都回 -32000：第一次的运行已经注销，第二次不是「已经在跑」
        for id in [1, 2] {
            peer.send(&run_start(id, "r1", cwd.path(), "hello")).await;
            assert_eq!(
                peer.recv().await,
                json!({"id": id, "error": {"code": -32000, "message": "baiji 内部错误"}})
            );
        }
    }

    #[tokio::test]
    async fn test_cancel_while_preparing_ends_with_cancelled() {
        let cwd = tempfile::tempdir().unwrap();
        let gate = Arc::new(tokio::sync::Notify::new());
        let mut peer = Peer::start(Arc::new(GatedBackend {
            inner: TestBackend::new(false),
            gate: gate.clone(),
        }));

        peer.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        peer.send(&json!({"id": 2, "method": "run/cancel", "params": {"runId": "r1"}}))
            .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 2, "result": {"cancelled": true}})
        );
        gate.notify_one();
        // 照常回 sessionId，然后只有一个 cancelled，不再开始运行
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(seen[0]["id"], 1);
        assert!(seen[0]["result"]["sessionId"].is_string());
        assert_eq!(events_of(&seen, "r1"), vec![json!({"type": "cancelled"})]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_eof_cancels_runs_and_returns() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(TestBackend::new(false));

        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (_, before) = peer.recv_approval("r1").await;
        peer.close().await;
        peer.join().await;
        let after = peer.recv_to_end().await;
        let last = before
            .iter()
            .chain(&after)
            .filter_map(|m| event_of(m, "r1"))
            .next_back();
        assert_eq!(last, Some(&json!({"type": "cancelled"})));
    }

    #[tokio::test]
    async fn test_eof_gives_up_on_a_run_that_does_not_stop() {
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(Arc::new(StuckBackend));

        peer.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        // 读循环还在：状态照常回应
        peer.send(&json!({"id": 2, "method": "status"})).await;
        assert_eq!(peer.recv().await["id"], 2);
        // 计时从关闭之前开始：serve 读到输入结束才开始等，耗时一定不少于等待上限
        let started = std::time::Instant::now();
        peer.close().await;
        peer.join().await;
        assert!(started.elapsed() >= SHUTDOWN_GRACE);
        assert!(peer.recv_to_end().await.is_empty());
    }

    /// 造一张超过上限的稀疏文件：能通过参数校验（存在、是文件），但读之前就会被拒绝
    fn oversized_image(dir: &Path) -> std::path::PathBuf {
        let big = dir.join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(images::MAX_IMAGE_BYTES + 1)
            .unwrap();
        big
    }

    /// 会话目录里一个文件也没有：没有建出会话
    fn assert_no_session_files(backend: &TestBackend) {
        let files: Vec<_> = std::fs::read_dir(backend.sessions.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(files.is_empty(), "unexpected session files: {files:?}");
    }

    #[tokio::test]
    async fn test_run_with_an_image_reaches_the_harness_and_leaves_a_placeholder() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let png = pictures.path().join("a.png");
        std::fs::write(&png, b"foo").unwrap();
        let mut peer = Peer::start(backend.clone());

        // 不带图片的提问照旧：模型看到的就是原文，没有图片
        peer.send(&run_start(1, "r0", cwd.path(), "hello")).await;
        peer.recv_until(|m| is_terminal_of(m, "r0")).await;

        peer.send(&run_start_with_images(
            2,
            "r1",
            cwd.path(),
            "这是什么",
            &[(png.as_path(), "image/png")],
        ))
        .await;
        let started = peer.recv().await;
        let session = started["result"]["sessionId"].as_str().unwrap().to_string();
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(
            events_of(&seen, "r1").last(),
            Some(&json!({"type": "completed", "answer": "你好"}))
        );

        // 模型收到文字加占位行，以及那张图片的内容（"foo" 的 base64）
        assert_eq!(
            backend.seen(),
            vec![
                SeenUser {
                    content: "hello".into(),
                    images: vec![]
                },
                SeenUser {
                    content: "这是什么\n[图片：a.png]".into(),
                    images: vec![("image/png".into(), "Zm9v".into())],
                },
            ]
        );

        // 落盘的用户消息是同一段文字，没有图片
        peer.close().await;
        peer.join().await;
        let stored = JsonlStore::new(backend.sessions.path())
            .load(&session)
            .unwrap();
        assert_eq!(stored.messages[0].content, "这是什么\n[图片：a.png]");
        assert!(stored.messages[0].images.is_empty());
        let raw = std::fs::read_to_string(backend.sessions.path().join(format!("{session}.jsonl")))
            .unwrap();
        assert!(
            !raw.contains("Zm9v"),
            "image data leaked into the session file"
        );
    }

    #[tokio::test]
    async fn test_two_images_leave_two_placeholder_lines_in_order() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let a = pictures.path().join("a.png");
        let b = pictures.path().join("b.jpg");
        std::fs::write(&a, b"foo").unwrap();
        std::fs::write(&b, b"fo").unwrap();
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start_with_images(
            1,
            "r1",
            cwd.path(),
            "比较一下",
            &[(a.as_path(), "image/png"), (b.as_path(), "image/jpeg")],
        ))
        .await;
        peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(
            backend.seen(),
            vec![SeenUser {
                content: "比较一下\n[图片：a.png]\n[图片：b.jpg]".into(),
                images: vec![
                    ("image/png".into(), "Zm9v".into()),
                    ("image/jpeg".into(), "Zm8=".into()),
                ],
            }]
        );
    }

    #[tokio::test]
    async fn test_an_oversized_image_fails_the_start_without_a_session() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let big = oversized_image(pictures.path());
        let mut peer = Peer::start(backend.clone());

        // 参数校验通过（文件存在、类型对），读文件时才发现太大
        peer.send(&run_start_with_images(
            1,
            "r1",
            cwd.path(),
            "这是什么",
            &[(big.as_path(), "image/png")],
        ))
        .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 1, "error": {"code": -32602,
                "message": format!("image too large (over 20 MB): {}", big.display())}})
        );

        // 失败的运行什么也没留下：没有会话文件、模型没被调用、runId 马上可以再用，
        // 整段输出里除了那条错误回应就是后面的回应，没有任何 run/event
        assert_no_session_files(&backend);
        assert!(backend.seen().is_empty());
        peer.send(&run_start(2, "r1", cwd.path(), "hello")).await;
        let again = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(again[0]["id"], 2);
        assert!(again[0]["result"]["sessionId"].is_string());
        peer.close().await;
        peer.join().await;
        assert!(peer.recv_to_end().await.is_empty());
    }

    #[tokio::test]
    async fn test_images_over_the_total_limit_fail_the_start_without_a_session() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        // 每张都在单张上限内，合计 41 MB
        let sparse = |name: &str, len: u64| {
            let path = pictures.path().join(name);
            std::fs::File::create(&path).unwrap().set_len(len).unwrap();
            path
        };
        let a = sparse("a.png", images::MAX_IMAGE_BYTES);
        let b = sparse("b.png", images::MAX_IMAGE_BYTES);
        let c = sparse("c.png", 1024 * 1024);
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start_with_images(
            1,
            "r1",
            cwd.path(),
            "这是什么",
            &[
                (a.as_path(), "image/png"),
                (b.as_path(), "image/png"),
                (c.as_path(), "image/png"),
            ],
        ))
        .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 1, "error": {"code": -32602,
                "message": "images too large in total (over 40 MB)"}})
        );

        // 和单张太大一样：没有会话、模型没被调用、没有任何 run/event
        assert_no_session_files(&backend);
        assert!(backend.seen().is_empty());
        peer.close().await;
        peer.join().await;
        assert!(peer.recv_to_end().await.is_empty());
    }

    #[tokio::test]
    async fn test_too_many_images_are_refused_as_invalid_params() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let png = pictures.path().join("a.png");
        std::fs::write(&png, b"foo").unwrap();
        let mut peer = Peer::start(backend.clone());

        let nine = vec![(png.as_path(), "image/png"); 9];
        peer.send(&run_start_with_images(1, "r1", cwd.path(), "hi", &nine))
            .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 1, "error": {"code": -32602, "message": "too many images (max 8)"}})
        );
        assert_no_session_files(&backend);
        assert!(backend.seen().is_empty());

        // 刚好 8 张照常运行
        peer.send(&run_start_with_images(
            2,
            "r1",
            cwd.path(),
            "hi",
            &nine[..8],
        ))
        .await;
        let ok = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert!(ok[0]["result"]["sessionId"].is_string());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_an_unreadable_image_fails_the_start_without_a_session() {
        use std::os::unix::fs::PermissionsExt as _;
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let png = pictures.path().join("a.png");
        std::fs::write(&png, b"foo").unwrap();
        // 文件还在、类型对（参数校验通过），但进程读不了它
        std::fs::set_permissions(&png, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&png).is_ok() {
            // 以 root 等不受权限约束的身份运行时读得了，没法造出读不了的文件
            return;
        }
        let mut peer = Peer::start(backend.clone());

        peer.send(&run_start_with_images(
            1,
            "r1",
            cwd.path(),
            "这是什么",
            &[(png.as_path(), "image/png")],
        ))
        .await;
        let failed = peer.recv().await;
        assert_eq!(failed["id"], 1);
        assert_eq!(failed["error"]["code"], -32602);
        let message = failed["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!("cannot read image {}: ", png.display())),
            "{message}"
        );

        assert_no_session_files(&backend);
        assert!(backend.seen().is_empty());
        // 之后没有这次运行的任何消息
        peer.close().await;
        peer.join().await;
        assert!(peer.recv_to_end().await.is_empty());
    }

    #[tokio::test]
    async fn test_images_are_read_before_the_run_is_prepared() {
        let cwd = tempfile::tempdir().unwrap();
        let pictures = tempfile::tempdir().unwrap();
        let big = oversized_image(pictures.path());
        let ok = pictures.path().join("ok.png");
        std::fs::write(&ok, b"foo").unwrap();
        // 准备必然失败的后端：读图失败回 -32602，说明读图排在准备之前；
        // 图片没问题时才轮到准备，回的是准备的 -32000
        let mut peer = Peer::start(TestBackend::new(true));

        peer.send(&run_start_with_images(
            1,
            "r1",
            cwd.path(),
            "hi",
            &[(big.as_path(), "image/png")],
        ))
        .await;
        assert_eq!(peer.recv().await["error"]["code"], -32602);

        peer.send(&run_start_with_images(
            2,
            "r1",
            cwd.path(),
            "hi",
            &[(ok.as_path(), "image/png")],
        ))
        .await;
        let failed = peer.recv().await;
        assert_eq!(failed["id"], 2);
        assert_eq!(failed["error"]["code"], -32000);
    }
}
