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
mod desktop;
pub mod events;
pub mod images;
pub mod status;
pub mod wire;

use approver::{Approvals, OrderedApprover, RemoteApprover, StartedCalls};
use baiji_agent::AgentEvent;
use baiji_app::SessionNotFound;
use baiji_app::{RunLease, RunManager, RunRequest, RunSummary, SessionManager, StartError};
use futures::FutureExt as _;
use serde_json::{Value, json};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use wire::{Incoming, Outbox, RunStart, WireError};

/// 运行所需的一切由后端提供：`status` 的内容，以及按请求组装好的 harness
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    fn status(&self) -> status::StatusInfo;
    fn favorite_models(&self) -> Vec<String> {
        Vec::new()
    }
    fn session_library(&self, _cwd: &std::path::Path) -> Option<baiji_app::SessionLibrary> {
        None
    }
    /// 只取得会话 ID，不启动运行。供 run/start 已获取消确认的准备阶段使用。
    async fn cancelled_session(&self, _start: &RunStart) -> anyhow::Result<String> {
        anyhow::bail!("cancelled before session creation")
    }

    /// 按 cwd / 会话 / 临时放行目录组装一次运行。approver 已绑定这个 runId。
    /// 会话不存在时返回的错误可以 downcast 成 SessionNotFound
    async fn prepare(
        &self,
        start: &wire::RunStart,
        approver: Arc<dyn baiji_agent::Approver>,
        cancel: CancellationToken,
    ) -> anyhow::Result<SessionManager>;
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
    let global = baiji_app::AppConfig::default_path()?;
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
    let mut writer = tokio::spawn(write_lines(output, lines, finish.clone()));
    let server = Arc::new(Server {
        backend,
        out,
        approvals: Approvals::new(),
        runs: RunManager::default(),
        query_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        text_slots: Arc::new(tokio::sync::Semaphore::new(128)),
    });

    let mut line = Vec::new();
    let read_result = loop {
        match read_request(&mut input, &mut line).await {
            Ok(0) => break Ok(()),
            Ok(_) => server.handle_line(&line),
            Err(e) => break Err(e),
        }
    };
    if let Err(e) = &read_result {
        warn!("stopped reading the protocol input: {e}");
    }

    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    server.runs.shutdown(SHUTDOWN_GRACE).await;
    // 收不住的运行可能还握着 outbox，所以不靠「发送端全部释放」来结束写任务，
    // 而是让它关掉通道、写完已排队的行就退出
    drop(server);
    finish.cancel();
    // 对端关闭输入但不再读输出时，写任务也受同一收尾期限约束。
    match tokio::time::timeout_at(deadline, &mut writer).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!("the output writer stopped abnormally: {e}"),
        Err(_) => {
            writer.abort();
            warn!("output still blocked at shutdown deadline");
        }
    }
    read_result.map_err(|e| anyhow::Error::new(e).context("reading the protocol input failed"))
}

/// Discard empty lines and leading whitespace directly in the buffered
/// reader. Reuse allocated space for subsequent requests, including large
/// prompts, instead of repeatedly dropping and growing a large allocation.
async fn read_request<R: AsyncBufRead + Unpin>(
    input: &mut R,
    line: &mut Vec<u8>,
) -> std::io::Result<usize> {
    line.clear();
    loop {
        let bytes = input.fill_buf().await?;
        if bytes.is_empty() {
            return Ok(0);
        }
        let skip = bytes.iter().take_while(|b| b.is_ascii_whitespace()).count();
        let found = skip < bytes.len();
        input.consume(skip);
        if found {
            return input.read_until(b'\n', line).await;
        }
    }
}

/// 写任务：逐行写出，每行补换行并 flush。
///
/// `finish` 触发后关闭通道（之后的发送都会失败），把已排队的行写完再退出；
/// 写出失败（对端不读了）时直接退出，之后的发送同样失败
async fn write_lines<W>(
    mut output: W,
    mut lines: UnboundedReceiver<wire::OutputLine>,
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
        if let Err(e) = write_line(&mut output, &line.text).await {
            warn!("stopped writing the protocol output: {e}");
            return;
        }
        drop(line.permit);
    }
    let _ = output.shutdown().await;
}

async fn write_line<W: AsyncWrite + Unpin>(output: &mut W, line: &str) -> std::io::Result<()> {
    output.write_all(line.as_bytes()).await?;
    output.write_all(b"\n").await?;
    output.flush().await
}

/// 读循环与各运行任务共享的状态
struct Server {
    backend: Arc<dyn Backend>,
    out: Outbox,
    approvals: Arc<Approvals>,
    runs: RunManager,
    query_slots: Arc<tokio::sync::Semaphore>,
    text_slots: Arc<tokio::sync::Semaphore>,
}

impl Server {
    /// 写往输出；写任务已经退出时发送失败，没有别的可做
    fn send(&self, line: String) {
        let _ = self.out.send(line.into());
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
            "status" => self.send(wire::response(
                &id,
                desktop::status(self.backend.as_ref(), params),
            )),
            "session/get" | "session/list" => self.sessions(id, params, method == "session/list"),
            "run/pause" => self.pause(&id, params),
            "run/start" => self.start_run(id, wire::parse_run_start(params)),
            "run/resume" => self.start_run(id, wire::parse_action(params, wire::Action::Resume)),
            "run/verify" => self.start_run(id, wire::parse_action(params, wire::Action::Verify)),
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

    fn start_run(self: &Arc<Self>, id: Value, parsed: Result<RunStart, String>) {
        let start = match parsed {
            Ok(start) => start,
            Err(message) => {
                self.send(wire::error_response(&id, wire::INVALID_PARAMS, &message));
                return;
            }
        };
        let server = Arc::clone(self);
        let run_id = start.run_id.clone();
        let request_id = id.clone();
        let result = self.runs.start(
            run_id.clone(),
            start.session_id.clone(),
            move |lease| async move {
                let last = server.drive(&request_id, &start, &lease).await;
                lease.finish(|| server.send(last));
            },
        );
        match result {
            Ok(()) => {}
            Err(StartError::DuplicateRun) => self.send(wire::error_response(
                &id,
                wire::INVALID_PARAMS,
                &format!("run {run_id} is already running"),
            )),
            Err(StartError::SessionBusy) => self.send(wire::error_response(
                &id,
                wire::RUN_START_FAILED,
                "session is busy",
            )),
        }
    }

    fn cancel_run(&self, id: &Value, params: &Value) {
        let run_id = match wire::parse_run_id(params) {
            Ok(run_id) => run_id,
            Err(message) => {
                self.send(wire::error_response(id, wire::INVALID_PARAMS, &message));
                return;
            }
        };
        self.runs.cancel(&run_id, |cancelled| {
            self.send(wire::response(id, json!({ "cancelled": cancelled })));
        });
    }

    async fn drive(&self, id: &Value, start: &RunStart, lease: &RunLease) -> String {
        let result = AssertUnwindSafe(self.prepare_and_run(id, start, lease))
            .catch_unwind()
            .await;
        result.unwrap_or_else(|_| {
            warn!("preparing run {} panicked", start.run_id);
            wire::error_response(id, wire::RUN_START_FAILED, INTERNAL_ERROR)
        })
    }

    async fn cancelled_start(&self, id: &Value, start: &RunStart, lease: &RunLease) -> String {
        let session_id = match self.backend.cancelled_session(start).await {
            Ok(id) => id,
            Err(err) => return prepare_error(id, &err),
        };
        if lease.bind_session(&session_id).is_err() {
            return wire::error_response(id, wire::RUN_START_FAILED, "session is busy");
        }
        self.send(wire::response(id, json!({ "sessionId": session_id })));
        run_event_line(&start.run_id, json!({ "type": "cancelled" }))
    }

    async fn prepare_and_run(&self, id: &Value, start: &RunStart, lease: &RunLease) -> String {
        let cancel = &lease.control().cancel;
        if cancel.is_cancelled() {
            return self.cancelled_start(id, start, lease).await;
        }
        // 图片先于准备读好：读不到、太大都当作参数错误，不建会话，也不发任何 run/event。
        // 读文件放到阻塞线程上，不占着异步线程
        let images = if start.images.is_empty() {
            Vec::new()
        } else {
            let refs = start.images.clone();
            let token = cancel.clone();
            let load =
                tokio::task::spawn_blocking(move || images::load_images_cancellable(&refs, &token));
            let loaded = tokio::select! {
                biased;
                _ = cancel.cancelled() => return self.cancelled_start(id, start, lease).await,
                result = load => result,
            };
            match loaded {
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
        let desktop = start.desktop.action.is_some();
        let verifying = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let approver = Arc::new(
            OrderedApprover::new(
                RemoteApprover::new(
                    start.run_id.clone(),
                    self.out.clone(),
                    self.approvals.clone(),
                ),
                started.clone(),
                CALL_WAIT,
            )
            .with_desktop(desktop, verifying.clone()),
        );
        // 取消直接丢弃发现模型或 MCP 握手的 future，不再等待远端响应。
        let session = tokio::select! {
            biased;
            _ = cancel.cancelled() => return self.cancelled_start(id, start, lease).await,
            prepared = self.backend.prepare(start, approver, cancel.clone()) => match prepared {
                Ok(session) => session,
                Err(_) if cancel.is_cancelled() => return self.cancelled_start(id, start, lease).await,
                Err(err) => return prepare_error(id, &err),
            },
        };
        let session_id = session.id().await;
        if lease.bind_session(&session_id).is_err() {
            return wire::error_response(id, wire::RUN_START_FAILED, "session is busy");
        }
        let input = if start.desktop.action == Some(wire::Action::Resume) {
            match session.continue_task().await {
                Ok(prompt) => prompt.to_owned(),
                Err(e) => return prepare_error(id, &e),
            }
        } else {
            images::input_with_placeholders(&start.prompt, &start.images)
        };
        self.send(wire::response(id, json!({ "sessionId": session_id })));
        let execute = async {
            let terminal = if cancel.is_cancelled() {
                AgentEvent::Interrupted
            } else if start.desktop.action == Some(wire::Action::Verify) {
                AgentEvent::RunCompleted {
                    answer: String::new(),
                }
            } else {
                let request = RunRequest {
                    input,
                    images,
                    vision: None,
                    references: None,
                };
                let workflow = desktop.then(|| session.workflow_snapshot());
                let run = session
                    .run_streaming(request, lease.control(), |event| {
                        let workflow = &workflow;
                        let session = &session;
                        let started = &started;
                        async move {
                            if let Some(wire_event) = events::run_event(&event) {
                                let permit = if matches!(event, AgentEvent::TextDelta { .. }) {
                                    self.text_slots.clone().acquire_owned().await.ok()
                                } else {
                                    None
                                };
                                let _ = self.out.send(wire::OutputLine {
                                    text: run_event_line(&start.run_id, wire_event),
                                    permit,
                                });
                                match &event {
                                    AgentEvent::ToolStarted { id, .. } => started.started(id),
                                    AgentEvent::ToolFinished { id, .. } => started.finished(id),
                                    _ => {}
                                }
                            }
                            if let Some(workflow) = workflow
                                && matches!(
                                    event,
                                    AgentEvent::TurnStarted { .. }
                                        | AgentEvent::ToolFinished { .. }
                                        | AgentEvent::TurnFinished { .. }
                                )
                            {
                                if matches!(event, AgentEvent::TurnStarted { .. }) {
                                    lease.enable_pause();
                                }
                                let todos =
                                    session.todo_store().map(|t| t.items()).unwrap_or_default();
                                let mut task = workflow.live_progress(
                                    &todos,
                                    baiji_app::TaskStatus::Running,
                                    session.task_usage(),
                                );
                                if let AgentEvent::TurnStarted { turn } = event {
                                    task.turns = turn;
                                }
                                self.emit_task(start, session, &task);
                            }
                        }
                    })
                    .await;
                match run {
                    Ok(ref summary)
                        if desktop && !summary.cancelled && summary.unresolved_edits > 0 =>
                    {
                        AgentEvent::RunFailed {
                            error: format!(
                                "仍有 {} 个文件修改未完成，请检查变更后继续。",
                                summary.unresolved_edits
                            ),
                        }
                    }
                    other => RunSummary::terminal(other),
                }
            };
            if desktop {
                self.finalize(start, &session, lease, terminal, &verifying)
                    .await
            } else {
                events::run_event(&terminal).expect("terminal event")
            }
        };
        let terminal = AssertUnwindSafe(execute)
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                warn!("run {} panicked", start.run_id);
                json!({ "type": "failed", "error": INTERNAL_ERROR })
            });
        run_event_line(&start.run_id, terminal)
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
    use async_trait::async_trait;
    use baiji_agent::{AgentRuntime, AgentTool, ConfirmationGate, ToolOutput, ToolRegistry};
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, Provider, Role, StreamChunk};
    use baiji_app::SessionNotFound;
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
        final_gate: Option<Arc<tokio::sync::Notify>>,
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
                final_gate: None,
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
                if let Some(gate) = &self.final_gate {
                    gate.notified().await;
                }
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
        final_gate: Option<Arc<tokio::sync::Notify>>,
        notes: Arc<Mutex<Vec<String>>>,
        seen: Arc<Mutex<Vec<SeenUser>>>,
        fail: bool,
    }

    impl TestBackend {
        fn new(fail: bool) -> Arc<Self> {
            Arc::new(Self {
                sessions: tempfile::tempdir().unwrap(),
                final_gate: None,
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

        async fn cancelled_session(&self, start: &RunStart) -> anyhow::Result<String> {
            if let Some(id) = &start.session_id {
                return Ok(id.clone());
            }
            JsonlStore::new(self.sessions.path())
                .empty_session(baiji_harness::project_key(&start.cwd))
        }

        async fn prepare(
            &self,
            start: &wire::RunStart,
            approver: Arc<dyn baiji_agent::Approver>,
            _cancel: CancellationToken,
        ) -> anyhow::Result<SessionManager> {
            if self.fail {
                anyhow::bail!("配置坏了");
            }
            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(NoteTool {
                notes: self.notes.clone(),
            }));
            let mut provider = ScriptProvider::new(&start.prompt, self.seen.clone());
            provider.final_gate = self.final_gate.clone();
            let runtime = Arc::new(
                AgentRuntime::new(Arc::new(provider))
                    .with_tools(tools)
                    .with_confirmation(ConfirmationGate::new(vec!["note".into()], approver)),
            );
            let sessions = self.sessions.path();
            let harness = match &start.session_id {
                Some(id) => {
                    if !JsonlStore::new(sessions).exists(id) {
                        return Err(SessionNotFound(id.clone()).into());
                    }
                    AgentHarness::load(runtime, sessions, id)
                }
                None => AgentHarness::new(runtime, sessions),
            }?;
            Ok(harness.into())
        }
    }

    /// 准备永远不结束的后端：用来测输入结束后放弃收不住的运行
    struct StuckBackend;

    #[async_trait]
    impl Backend for StuckBackend {
        fn status(&self) -> status::StatusInfo {
            test_status()
        }

        async fn cancelled_session(&self, _start: &RunStart) -> anyhow::Result<String> {
            // 模拟连取消收尾也无法返回的故障后端，验证 EOF 截止时间。
            std::future::pending().await
        }

        async fn prepare(
            &self,
            _: &wire::RunStart,
            _: Arc<dyn baiji_agent::Approver>,
            _: CancellationToken,
        ) -> anyhow::Result<SessionManager> {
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
            _: CancellationToken,
        ) -> anyhow::Result<SessionManager> {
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
            _cancel: CancellationToken,
        ) -> anyhow::Result<SessionManager> {
            let harness = self.0.prepare(start, approver, _cancel).await?;
            let file = self
                .0
                .sessions
                .path()
                .join(format!("{}.jsonl", harness.id().await));
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            Ok(harness)
        }
    }

    /// 等测试放行才开始准备：用来在准备期间取消
    struct GatedBackend {
        inner: Arc<TestBackend>,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Backend for GatedBackend {
        fn status(&self) -> status::StatusInfo {
            self.inner.status()
        }

        async fn cancelled_session(&self, start: &RunStart) -> anyhow::Result<String> {
            self.inner.cancelled_session(start).await
        }

        async fn prepare(
            &self,
            start: &wire::RunStart,
            approver: Arc<dyn baiji_agent::Approver>,
            _cancel: CancellationToken,
        ) -> anyhow::Result<SessionManager> {
            let _ = (start, approver);
            self.entered.notify_one();
            std::future::pending().await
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
    async fn framing_skips_whitespace_before_buffering_and_keeps_json_and_eof_intact() {
        let mut data = vec![b' '; 1024 * 1024];
        data.extend_from_slice(b"\r\n\t {\"id\":1,\"value\":\"  x  \"}\n  second\n   third");
        let mut input = BufReader::with_capacity(71, data.as_slice());
        let mut line = Vec::new();
        for expected in ["{\"id\":1,\"value\":\"  x  \"}\n", "second\n", "third"] {
            assert_eq!(
                read_request(&mut input, &mut line).await.unwrap(),
                expected.len()
            );
            assert_eq!(line, expected.as_bytes());
            assert!(line.capacity() < 1024);
        }
        assert_eq!(read_request(&mut input, &mut line).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn desktop_pause_during_approval_then_resume_after_restart() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());
        peer.send(&json!({"id":0,"method":"status","params":{"protocolVersion":2}}))
            .await;
        let hello = peer.recv().await;
        assert_eq!(hello["result"]["protocolVersion"], 2);
        assert!(
            hello["result"]["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("run/resume"))
        );
        let mut request = run_start(1, "p1", cwd.path(), "note");
        request["params"]["protocolVersion"] = json!(2);
        peer.send(&request).await;
        let id = peer.recv().await["result"]["sessionId"].clone();
        assert!(id.is_string());
        let (approval, seen) = peer.recv_approval("p1").await;
        assert!(
            events_of(&seen, "p1")
                .iter()
                .any(|e| e["type"] == "progress" && e["task"]["status"] == "running")
        );
        peer.send(&json!({"id":2,"method":"run/pause","params":{"runId":"p1"}}))
            .await;
        assert_eq!(
            peer.recv().await,
            json!({"id":2,"result":{"accepted":true}})
        );
        peer.send(&json!({"id":approval["id"],"result":{"decision":"allow_all"}}))
            .await;
        let seen = peer.recv_until(|m| is_terminal_of(m, "p1")).await;
        let events = events_of(&seen, "p1");
        assert_eq!(events.last().unwrap()["type"], "paused");
        assert_eq!(events[events.len() - 2]["task"]["canResume"], true);
        peer.close().await;
        peer.join().await;
        let mut peer = Peer::start(backend.clone());
        let request = json!({"id":3,"method":"run/resume","params":{"runId":"p2","protocolVersion":2,"cwd":cwd.path(),"sessionId":id}});
        peer.send(&request).await;
        assert_eq!(peer.recv().await["result"]["sessionId"], id);
        let seen = peer.recv_until(|m| is_terminal_of(m, "p2")).await;
        assert_eq!(events_of(&seen, "p2").last().unwrap()["type"], "completed");
        peer.send(&request).await;
        assert_eq!(peer.recv().await["error"]["code"], wire::RUN_START_FAILED);
        peer.close().await;
        peer.join().await;
    }

    #[tokio::test]
    async fn desktop_stop_is_terminal_while_legacy_clients_cannot_pause() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());
        for desktop in [false, true] {
            let mut start = run_start(1, "stop", cwd.path(), "note");
            if desktop {
                start["params"]["protocolVersion"] = json!(2);
            }
            peer.send(&start).await;
            let id = peer.recv().await["result"]["sessionId"].clone();
            peer.recv_approval("stop").await;
            if !desktop {
                peer.send(&json!({"id":2,"method":"run/pause","params":{"runId":"stop"}}))
                    .await;
                assert_eq!(peer.recv().await["result"]["accepted"], false);
            }
            peer.send(&json!({"id":3,"method":"run/cancel","params":{"runId":"stop"}}))
                .await;
            assert_eq!(peer.recv().await["result"]["cancelled"], true);
            let seen = peer.recv_until(|m| is_terminal_of(m, "stop")).await;
            let events = events_of(&seen, "stop");
            assert_eq!(events.last().unwrap()["type"], "cancelled");
            if desktop {
                let task = &events[events.len() - 2]["task"];
                assert_eq!(task["status"], "cancelled");
                assert_eq!(task["canResume"], false);
                peer.send(&json!({"id":4,"method":"run/resume","params":{"protocolVersion":2,"runId":"other","cwd":cwd.path(),"sessionId":id}})).await;
                assert_eq!(peer.recv().await["error"]["code"], wire::RUN_START_FAILED);
            }
        }
        assert!(backend.notes().is_empty());
        peer.close().await;
        peer.join().await;
    }

    #[tokio::test]
    async fn desktop_readback_is_project_scoped_and_does_not_require_credentials() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let backend = Arc::new(backend::ConfigBackend::new(
            home.path().into(),
            home.path().join("missing.json"),
        ));
        let key = baiji_harness::JsonlStore::new(home.path().join("sessions"))
            .empty_session(baiji_harness::project_key(work.path()))
            .unwrap();
        let mut peer = Peer::start(backend);
        for (cwd, owned) in [(work.path(), true), (home.path(), false)] {
            peer.send(&json!({"id":1,"method":"session/list","params":{"cwd":cwd}}))
                .await;
            let list = peer.recv().await;
            assert_eq!(
                list["result"]["sessions"].as_array().unwrap().len(),
                usize::from(owned)
            );
            peer.send(&json!({"id":2,"method":"session/get","params":{"cwd":cwd,"sessionId":key}}))
                .await;
            let state = peer.recv().await;
            if owned {
                assert_eq!(
                    state["result"],
                    json!({"sessionId":key,"busy":false,"task":null})
                );
            } else {
                assert_eq!(state["error"]["code"], wire::SESSION_NOT_FOUND);
            }
        }
        assert!(!home.path().join("missing.json").exists());
        peer.close().await;
        peer.join().await;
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
    async fn lifecycle_same_session_has_one_writer_until_terminal() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());
        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, seen) = peer.recv_approval("r1").await;
        let session = seen[0]["result"]["sessionId"].as_str().unwrap();
        peer.send(&run_start_in_session(2, "r2", cwd.path(), "busy", session))
            .await;
        let busy = peer.recv().await;
        assert_eq!(busy["error"]["code"], wire::RUN_START_FAILED, "{busy}");
        assert!(busy["error"]["message"].as_str().unwrap().contains("busy"));
        peer.send(&json!({"id": approval["id"], "result":{"decision":"allow"}}))
            .await;
        peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        peer.send(&run_start_in_session(3, "r2", cwd.path(), "again", session))
            .await;
        let second = peer.recv_until(|m| is_terminal_of(m, "r2")).await;
        assert_eq!(second[0]["result"]["sessionId"], session);
        assert_eq!(backend.seen().len(), 3);
    }

    #[tokio::test]
    async fn failed_tool_checkpoint_stops_before_next_model_call() {
        let backend = TestBackend::new(false);
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());
        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, seen) = peer.recv_approval("r1").await;
        let id = seen[0]["result"]["sessionId"].as_str().unwrap();
        // 模型已经开始运行，模拟此时会话文件变为不可写。
        let file = backend.sessions.path().join(format!("{id}.jsonl"));
        std::fs::rename(&file, file.with_extension("saved")).unwrap();
        std::fs::create_dir(&file).unwrap();
        peer.send(&json!({"id": approval["id"], "result": {"decision": "allow"}}))
            .await;
        let tail = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        let events = events_of(&tail, "r1");
        assert_eq!(backend.seen().len(), 1);
        assert!(!events.iter().any(|e| e["type"] == "text_delta"));
        assert_eq!(events.last().unwrap()["type"], "failed");
        assert!(
            events.last().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("open session file")
        );
    }

    #[tokio::test]
    async fn lifecycle_serve_reports_failed_when_final_writes_fail() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let mut backend = TestBackend::new(false);
        Arc::get_mut(&mut backend).unwrap().final_gate = Some(gate.clone());
        let cwd = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(backend.clone());
        peer.send(&run_start(1, "r1", cwd.path(), "note")).await;
        let (approval, seen) = peer.recv_approval("r1").await;
        let id = seen[0]["result"]["sessionId"].as_str().unwrap();
        peer.send(&json!({"id": approval["id"], "result": {"decision": "allow"}}))
            .await;
        // 等工具检查点成功，第二轮已开始，故障只发生在最终答案落盘时。
        peer.recv_until(|m| event_of(m, "r1").is_some_and(|e| e["type"] == "turn_started"))
            .await;
        let file = backend.sessions.path().join(format!("{id}.jsonl"));
        std::fs::rename(&file, file.with_extension("saved")).unwrap();
        std::fs::create_dir(&file).unwrap();
        gate.notify_one();
        let tail = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        let events = events_of(&tail, "r1");
        assert!(events.iter().any(|e| e["type"] == "text_delta"));
        assert_eq!(events.last().unwrap()["type"], "failed");
        assert!(
            events.last().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("open session file")
        );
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
        let entered = Arc::new(tokio::sync::Notify::new());
        let inner = TestBackend::new(false);
        let mut peer = Peer::start(Arc::new(GatedBackend {
            inner: inner.clone(),
            entered: entered.clone(),
        }));

        peer.send(&run_start(1, "r1", cwd.path(), "hello")).await;
        tokio::time::timeout(RECV_TIMEOUT, entered.notified())
            .await
            .unwrap();
        peer.send(&json!({"id": 2, "method": "run/cancel", "params": {"runId": "r1"}}))
            .await;
        assert_eq!(
            peer.recv().await,
            json!({"id": 2, "result": {"cancelled": true}})
        );
        // 不放行 prepare，取消本身必须使其返回。
        // 照常回 sessionId，然后只有一个 cancelled，不再开始运行
        let seen = peer.recv_until(|m| is_terminal_of(m, "r1")).await;
        assert_eq!(seen[0]["id"], 1);
        let session_id = seen[0]["result"]["sessionId"].as_str().unwrap();
        assert!(
            JsonlStore::new(inner.sessions.path())
                .load(session_id)
                .unwrap()
                .messages
                .is_empty()
        );
        assert!(inner.seen().is_empty());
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
    async fn blocked_writer_holds_credit_until_the_line_is_written() {
        let (mut reader, writer) = tokio::io::duplex(1);
        let (out, lines) = mpsc::unbounded_channel();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = slots.clone().acquire_owned().await.unwrap();
        let job = tokio::spawn(write_lines(writer, lines, CancellationToken::new()));
        out.send(wire::OutputLine {
            text: "stream".into(),
            permit: Some(permit),
        })
        .unwrap();
        let mut byte = [0; 1];
        tokio::io::AsyncReadExt::read_exact(&mut reader, &mut byte)
            .await
            .unwrap();
        assert_eq!(slots.available_permits(), 0);
        let mut rest = [0; 6];
        tokio::io::AsyncReadExt::read_exact(&mut reader, &mut rest)
            .await
            .unwrap();
        assert_eq!(&rest, b"tream\n");
        drop(out);
        job.await.unwrap();
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_forever_for_a_stalled_output_reader() {
        let (_reader, writer) = tokio::io::duplex(1);
        let input = &b"{\"id\":1,\"method\":\"status\"}\n"[..];
        tokio::time::timeout(
            SHUTDOWN_GRACE + Duration::from_secs(2),
            serve(input, writer, TestBackend::new(false)),
        )
        .await
        .unwrap()
        .unwrap();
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
