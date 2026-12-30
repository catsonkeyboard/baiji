//! Runtime 事件的唯一持久化入口。终结事件由 Harness 在收尾后统一发送。
use crate::TodoStore;
use crate::{JsonlStore, Record};
use baiji_agent::EventSink;
use baiji_agent::{AgentEvent, estimate_text_tokens};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

#[derive(Default)]
pub(super) struct RunProgress {
    pub tool_calls: u32,
    pub original_bytes: u64,
    pub delivered_bytes: u64,
    pub original_tokens: u64,
    pub delivered_tokens: u64,
    pub persisted: usize,
    pub persist_error: Option<anyhow::Error>,
    pending_call: Option<Record>,
    /// 先收到 UsageReported，随后本轮 assistant 才提交。二者配对后才能建立用量锚点。
    pending_usage: Option<usize>,
    pub measured_prefix: Option<(usize, usize)>,
    pub interrupted: bool,
    pub denied: Option<crate::TaskBlock>,
    pub wrote: bool,
    targets: HashMap<String, (String, Option<u64>)>,
    pub unresolved: BTreeSet<String>,
    edits_changed: bool,
}

impl RunProgress {
    pub fn for_workflow(workflow: &crate::Workflow) -> Self {
        let mut state = Self::default();
        if !workflow.paused {
            state.unresolved.clone_from(&workflow.unresolved_edits);
        }
        state
    }

    fn target(path: &str, root: Option<&Path>) -> String {
        // Track the requested path (including aliases like ./src), without
        // reading the filesystem before the approval gate.
        let path = Path::new(path);
        let relative = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
        let key: PathBuf = relative
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        format!("{:x}", Sha256::digest(key.as_os_str().as_encoded_bytes()))
    }

    fn track(&mut self, id: &str, path: Option<&str>, root: Option<&Path>, revision: Option<u64>) {
        if let Some(path) = path.filter(|s| !s.is_empty()) {
            self.targets
                .insert(id.to_owned(), (Self::target(path, root), revision));
        } else {
            self.targets.remove(id);
        }
    }

    fn complete(&mut self, id: &str, status: baiji_agent::ToolStatus, revision: Option<u64>) {
        let Some((key, before)) = self.targets.remove(id) else {
            return;
        };
        use baiji_agent::ToolStatus as S;
        self.edits_changed |= match status {
            S::Failed | S::TimedOut => self.unresolved.insert(key),
            // A successful write of the original contents does not repair a failed edit.
            S::Success if before.is_none() || before != revision => self.unresolved.remove(&key),
            _ => false,
        };
    }
}

/// 运行时直接交付，无须中转队列。消息和任务快照在进入下一轮之前写入。
pub(super) struct RunEvents<'a> {
    pub cancel: tokio_util::sync::CancellationToken,
    pub output: &'a dyn EventSink,
    pub store: &'a JsonlStore,
    pub session_id: &'a str,
    pub root: Option<&'a Path>,
    pub revision: Option<&'a (dyn Fn() -> Option<u64> + Send + Sync)>,
    pub workflow: &'a crate::Workflow,
    pub stage: Option<&'a crate::delivery::Guard>,
    pub todos: Option<&'a TodoStore>,
    pub progress: Mutex<RunProgress>,
}

/// 只在工具调用和结果已经配对后发布检查点。写入失败时保留待办的未保存标志。
fn append_checkpoint(
    store: &JsonlStore,
    session: &str,
    mut records: Vec<Record>,
    todos: Option<&TodoStore>,
) -> anyhow::Result<()> {
    let changed = todos.filter(|store| store.take_dirty());
    if let Some(todos) = changed {
        records.push(Record::Todo {
            items: todos.items(),
        });
    }
    let result = store.append_batch(session, &records);
    if result.is_err()
        && let Some(todos) = changed
    {
        todos.mark_dirty();
    }
    result
}

pub(super) fn checkpoint_todos(
    store: &JsonlStore,
    session: &str,
    todos: &TodoStore,
) -> anyhow::Result<()> {
    append_checkpoint(store, session, Vec::new(), Some(todos))
}

#[async_trait::async_trait]
impl EventSink for RunEvents<'_> {
    fn file_target(&self, id: &str, path: Option<&str>) {
        let revision = self.revision.and_then(|read| read());
        self.progress
            .lock()
            .unwrap()
            .track(id, path, self.root, revision);
    }

    fn draft_checkpoint(&self, path: &Path) -> Option<Result<String, &'static str>> {
        let spec = self.workflow.spec.as_ref()?;
        if !spec.structured || spec.phase != crate::SpecPhase::Draft || self.workflow.paused {
            return None;
        }
        {
            let state = self.progress.lock().unwrap();
            if state.denied.is_some()
                || state.persist_error.is_some()
                || !state.unresolved.is_empty()
            {
                return None;
            }
        }
        let target = self
            .root?
            .canonicalize()
            .ok()?
            .join(".baiji/specs")
            .join(format!("{}.md", spec.slug));
        if target != path || target.canonicalize().ok()? != target {
            return None;
        }
        let text = crate::workflow::read_spec(&target).ok()?;
        Some(crate::design::checkpoint(&text, spec.staged))
    }

    async fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::MessageCommitted { message } => {
                let mut progress = self.progress.lock().unwrap();
                if progress.persist_error.is_some() {
                    return;
                }
                if message.role == baiji_ai::Role::Assistant
                    && let Some(tokens) = progress.pending_usage.take()
                {
                    progress.measured_prefix = Some((tokens, progress.persisted + 1));
                }
                if message.role == baiji_ai::Role::Assistant
                    && message
                        .tool_calls
                        .as_ref()
                        .is_some_and(|calls| !calls.is_empty())
                {
                    progress.pending_call = Some(Record::Message { message });
                    return;
                }
                let mut records = Vec::with_capacity(3);
                if let Some(call) = progress.pending_call.take() {
                    records.push(call);
                }
                let todos = if message.role == baiji_ai::Role::Tool {
                    self.todos
                } else {
                    None
                };
                records.push(Record::Message { message });
                let committed = records.len();
                if (progress.edits_changed || self.stage.is_some()) && !self.workflow.paused {
                    let mut checkpoint = self.workflow.clone();
                    let updated = self.stage.is_some_and(|s| s.save(&mut checkpoint, true));
                    if updated || progress.edits_changed {
                        checkpoint.unresolved_edits.clone_from(&progress.unresolved);
                        records.push(checkpoint.record());
                        progress.edits_changed = false;
                    }
                }
                match append_checkpoint(self.store, self.session_id, records, todos) {
                    Ok(()) => progress.persisted += committed,
                    Err(error) => {
                        tracing::warn!("incremental persist failed: {error}");
                        progress.persist_error = Some(error);
                        self.cancel.cancel();
                    }
                }
                return;
            }
            AgentEvent::Interrupted => {
                self.progress.lock().unwrap().interrupted = true;
                return;
            }
            AgentEvent::RunCompleted { .. } | AgentEvent::RunFailed { .. } => return,
            AgentEvent::TurnStarted { .. } => {
                // 空响应和续写的临时消息没有提交，不能把其用量归到下一轮。
                self.progress.lock().unwrap().pending_usage = None;
            }
            AgentEvent::UsageReported {
                input_tokens,
                output_tokens,
            } => {
                self.progress.lock().unwrap().pending_usage =
                    Some((input_tokens as usize).saturating_add(output_tokens as usize));
            }
            AgentEvent::ToolStarted {
                ref id,
                ref name,
                ref args,
            } if matches!(name.as_str(), "write" | "edit") => {
                self.file_target(id, args["path"].as_str());
            }
            AgentEvent::ToolFinished {
                ref id,
                output: ref text,
                ref name,
                status,
                original_bytes,
                original_tokens,
                ..
            } => {
                let revision = if matches!(name.as_str(), "write" | "edit") {
                    self.revision.and_then(|read| read())
                } else {
                    None
                };
                let mut progress = self.progress.lock().unwrap();
                progress.complete(id, status, revision);
                progress.wrote |= status == baiji_agent::ToolStatus::Success
                    && matches!(name.as_str(), "write" | "edit");
                progress.denied = match status {
                    baiji_agent::ToolStatus::DeniedByUser => Some(crate::TaskBlock::Denied),
                    baiji_agent::ToolStatus::DeniedByHook => Some(crate::TaskBlock::Hook),
                    baiji_agent::ToolStatus::DeniedByPolicy => Some(crate::TaskBlock::Policy),
                    _ => progress.denied,
                };
                progress.tool_calls += 1;
                let bytes = text.len() as u64;
                let tokens = estimate_text_tokens(text) as u64;
                progress.delivered_bytes += bytes;
                progress.original_bytes += original_bytes.unwrap_or(bytes);
                progress.delivered_tokens += tokens;
                progress.original_tokens += original_tokens.unwrap_or(tokens);
            }
            _ => {}
        }
        self.output.emit(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentHarness, TodoStatus, TodoTool};
    use async_trait::async_trait;
    use baiji_agent::{AgentRuntime, SteeringQueue, ToolRegistry};
    use baiji_ai::{ChatRequest, ChatResponse, Protocol, Provider, StreamChunk};
    use futures::{StreamExt, stream::BoxStream};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn failed_target_requires_a_change_at_the_effective_path() {
        use baiji_agent::ToolStatus::*;
        let mut state = RunProgress::default();
        let root = Some(Path::new("/work"));
        state.track("a", Some("src/one"), root, Some(0));
        state.complete("a", Failed, Some(0));
        state.track("b", Some("/work/src/one"), root, Some(0));
        state.track("b", Some("src/two"), root, Some(0));
        state.complete("b", Success, Some(1));
        state.track("c", Some("src/one"), root, Some(1));
        state.complete("c", Success, Some(1));
        state.track("d", None, root, Some(1));
        state.complete("d", Failed, Some(1));
        assert_eq!(state.unresolved.len(), 1);
        state.track("e", Some("/work/./src/one"), root, Some(1));
        state.complete("e", Success, Some(2));
        assert!(state.unresolved.is_empty());
    }

    struct StepThenWait;

    #[async_trait]
    impl Provider for StepThenWait {
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            request: ChatRequest,
        ) -> anyhow::Result<BoxStream<'static, anyhow::Result<StreamChunk>>> {
            assert!(
                request
                    .messages
                    .iter()
                    .any(|m| m.role == baiji_ai::Role::User && m.content == "plan\nREFERENCE")
            );
            if request
                .messages
                .iter()
                .any(|m| m.role == baiji_ai::Role::Tool)
            {
                return Ok(futures::stream::pending().boxed());
            }
            Ok(futures::stream::iter(vec![
                Ok(StreamChunk::ToolCallStart {
                    id: "first".into(),
                    name: "todo".into(),
                }),
                Ok(StreamChunk::ToolCallArguments {
                    id: "first".into(),
                    arguments: r#"{"action":"add","content":"review"}"#.into(),
                }),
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
    async fn interrupted_before_finalization_replays_the_last_completed_batch() {
        let dir = tempfile::tempdir().unwrap();
        let todos = Arc::new(TodoStore::new());
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(TodoTool::new(todos.clone())));
        let runtime = Arc::new(AgentRuntime::new(Arc::new(StepThenWait)).with_tools(tools));
        let mut harness = AgentHarness::new(runtime.clone(), dir.path()).unwrap();
        harness.set_todos(todos);
        let id = harness.session().meta.id.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        // 停在第二轮，直接丢弃 future，确保完全没有机会执行 finalize_run。
        {
            let cancel = CancellationToken::new();
            let steering = SteeringQueue::new();
            let run = harness.run_with_options(
                "plan",
                vec![baiji_ai::ImagePart::from_bytes("image/png", b"sample")],
                &tx,
                &cancel,
                &steering,
                baiji_agent::RunOptions {
                    draft_file: None,
                    stage: None,
                    task: None,
                    permissions: None,
                    input_context: "\nREFERENCE",
                    turn_limit: None,
                },
            );
            tokio::pin!(run);
            loop {
                tokio::select! {
                    _ = &mut run => panic!("expected a pending second turn"),
                    event = rx.recv() => {
                        if matches!(event, Some(AgentEvent::TurnStarted { turn: 2 })) { break; }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_secs(3)) => panic!("no second turn"),
                }
            }
        }
        assert!(
            harness
                .session()
                .messages
                .iter()
                .all(|m| m.images.is_empty()),
            "a dropped run left images in memory"
        );
        assert_eq!(
            harness.session().messages.len(),
            3,
            "the live session should match its checkpoint"
        );
        assert_eq!(harness.session().messages[0].content, "plan");
        assert_eq!(harness.session().todos.len(), 1);
        drop(harness);
        let restored = AgentHarness::load(runtime, dir.path(), &id).unwrap();
        let session = restored.session();
        assert_eq!(session.todos.len(), 1);
        assert_eq!(session.todos[0].content, "review");
        assert_eq!(session.todos[0].status, TodoStatus::Pending);
        assert_eq!(session.messages.len(), 3);
        let call = &session.messages[1].tool_calls.as_ref().unwrap()[0];
        let result = &session.messages[2].tool_results.as_ref().unwrap()[0];
        assert_eq!(call.id, result.tool_call_id);
    }

    #[test]
    fn failed_checkpoint_is_retried_and_clean_state_is_not_written_twice() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("blocked");
        std::fs::write(&bad, "not a directory").unwrap();
        let todos = TodoStore::new();
        todos.add("pending".into());
        assert!(checkpoint_todos(&JsonlStore::new(bad), "s", &todos).is_err());
        let store = JsonlStore::new(dir.path());
        std::fs::File::create_new(dir.path().join("s.jsonl")).unwrap();
        checkpoint_todos(&store, "s", &todos).unwrap();
        checkpoint_todos(&store, "s", &todos).unwrap();
        let log = std::fs::read_to_string(dir.path().join("s.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 1);
        assert!(log.contains("pending"));
    }
}
