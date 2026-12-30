//! 共用执行入口。流式事件交给客户端，终结结果只在会话锁释放之后返回。
use crate::{AutoContinueConfig, SessionManager};
use anyhow::Result;
use baiji_agent::{AgentEvent, SteeringQueue};
use baiji_ai::ImagePart;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// 对话和本地命令共用会话互斥、取消和事件通道。只有对话会写入会话历史。
pub enum SessionAction {
    Conversation(RunRequest),
    RetrySubagent { id: u64 },
    ExternalAgent { name: String, prompt: String },
}

impl From<RunRequest> for SessionAction {
    fn from(request: RunRequest) -> Self {
        Self::Conversation(request)
    }
}

pub struct RunRequest {
    pub input: String,
    pub images: Vec<ImagePart>,
    pub vision: Option<crate::vision::Route>,
    pub references: Option<crate::references::References>,
}

impl From<&str> for RunRequest {
    fn from(input: &str) -> Self {
        Self::text(input)
    }
}

impl RunRequest {
    pub fn text(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            images: Vec::new(),
            vision: None,
            references: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct RunControl {
    pub cancel: CancellationToken,
    pub steering: Arc<SteeringQueue>,
    pub turn_limit: Option<u32>,
    pub followup: bool,
    /// Only the initiating client may carry a lease into an automatic continuation.
    pub permissions: Option<baiji_agent::permissions::TaskPermissions>,
}

impl RunControl {
    pub fn with_cancel(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            ..Self::default()
        }
    }

    /// 新运行独享取消令牌和引导队列，保留上一轮末尾到达的用户输入。
    pub fn next_run(&mut self) -> Self {
        let next = Self::default();
        for message in self.steering.drain() {
            next.steering.push(message);
        }
        *self = next.clone();
        next
    }
}

#[derive(Default, Debug)]
pub struct RunSummary {
    pub answer: String,
    pub cancelled: bool,
    pub turns: u32,
    pub denied_tools: usize,
    pub denied_by_user: usize,
    pub unresolved_edits: usize,
}

impl RunSummary {
    pub fn terminal(result: Result<Self>) -> AgentEvent {
        match result {
            Ok(report) if report.cancelled => AgentEvent::Interrupted,
            Ok(report) => AgentEvent::RunCompleted {
                answer: report.answer,
            },
            Err(error) => AgentEvent::RunFailed {
                error: format!("{error:#}"),
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Continuation {
    Stop,
    BudgetExhausted,
    Continue(&'static str),
}

impl SessionManager {
    /// 计划模式和普通单次运行使用原来的单次上限。
    pub fn remaining_turns(&self, policy: AutoContinueConfig, used: u32) -> Option<u32> {
        let active = policy.enabled || self.harness.try_lock().is_ok_and(|h| h.goal_active());
        (active && !self.plan_mode()).then(|| policy.max_turns.saturating_sub(used))
    }

    /// 正常结束后由客户端判定是否接力。计划模式和取消优先于工作流的自主推进。
    pub fn continuation(
        &self,
        policy: AutoContinueConfig,
        used: u32,
        cancelled: bool,
    ) -> Continuation {
        if cancelled || self.plan_mode() {
            return Continuation::Stop;
        }
        let Ok(h) = self.harness.try_lock() else {
            return Continuation::Stop;
        };
        if !h.may_auto_continue() {
            return Continuation::Stop;
        }
        let enabled = policy.enabled || h.goal_active();
        let open = h.has_continuation_work();
        if baiji_harness::should_auto_continue(enabled, policy.max_turns, open, used, true) {
            Continuation::Continue(baiji_harness::AUTO_CONTINUE_PROMPT)
        } else if enabled && open {
            Continuation::BudgetExhausted
        } else {
            Continuation::Stop
        }
    }

    /// 同步回调适用于立即消费进度的调用方。
    pub async fn run(
        &self,
        request: RunRequest,
        control: &RunControl,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Result<RunSummary> {
        self.run_streaming(request, control, |event| {
            emit(event);
            std::future::ready(())
        })
        .await
    }

    /// 客户端处理完一个进度事件再读取下一块响应。终结状态由返回值统一交付。
    pub async fn run_streaming<F, Fut>(
        &self,
        request: impl Into<SessionAction> + Send,
        control: &RunControl,
        emit: F,
    ) -> Result<RunSummary>
    where
        F: FnMut(AgentEvent) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        let events = ClientEvents {
            state: Mutex::new((RunSummary::default(), emit)),
            cancel: &control.cancel,
        };
        let mut h = self
            .harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?;
        let mut unresolved_edits = 0;
        let (answer, cancelled) = match request.into() {
            SessionAction::Conversation(request) => {
                if !control.followup {
                    self.budget.reset();
                    if let Some(runs) = self.subagent_runs() {
                        runs.reset_budget();
                    }
                }
                let has_images = !request.images.is_empty();
                anyhow::ensure!(
                    request.vision.is_none() || has_images,
                    "vision override requires images"
                );
                let manual = request.vision.map(|r| r.0);
                let model = match &self.router {
                    Some(router) => Some(router.begin(
                        self.route_purpose(has_images),
                        control.followup,
                        manual,
                    )?),
                    None => manual,
                };
                let mut temporary;
                let runner = if let Some(model) = model {
                    temporary =
                        h.temporary_model(model.provider, model.provider_config, model.limits);
                    &mut *temporary
                } else {
                    &mut *h
                };
                let answer = runner
                    .run_with_options(
                        request.input,
                        request.images,
                        &events,
                        &control.cancel,
                        &control.steering,
                        baiji_agent::RunOptions {
                            draft_file: None,
                            stage: None,
                            turn_limit: control.turn_limit,
                            task: Some(&self.budget),
                            permissions: control.permissions.as_ref(),
                            input_context: request.references.as_ref().map_or("", |r| r.context()),
                        },
                    )
                    .await?;
                unresolved_edits = runner.last_unresolved_edits();
                (answer, false)
            }
            SessionAction::RetrySubagent { id } => {
                h.runtime_handle()
                    .retry_subagent(id, &control.cancel)
                    .await?;
                (String::new(), control.cancel.is_cancelled())
            }
            SessionAction::ExternalAgent { name, prompt } => {
                let status = h
                    .runtime_handle()
                    .execute_external_agent(&name, &prompt, &events, &control.cancel)
                    .await?;
                (String::new(), status == baiji_agent::ToolStatus::Cancelled)
            }
        };
        drop(h);
        let (mut summary, _) = events.state.into_inner().unwrap();
        summary.answer = answer;
        summary.unresolved_edits = unresolved_edits;
        summary.cancelled |= cancelled;
        Ok(summary)
    }
}

struct ClientEvents<'a, F> {
    state: Mutex<(RunSummary, F)>,
    cancel: &'a CancellationToken,
}

#[async_trait::async_trait]
impl<F, Fut> baiji_agent::EventSink for ClientEvents<'_, F>
where
    F: FnMut(AgentEvent) -> Fut + Send,
    Fut: Future<Output = ()> + Send,
{
    async fn emit(&self, event: AgentEvent) {
        let delta = matches!(
            event,
            AgentEvent::TextDelta { .. } | AgentEvent::ReasoningDelta { .. }
        );
        let pending = {
            let mut state = self.state.lock().unwrap();
            let (summary, emit) = &mut *state;
            match &event {
                AgentEvent::Interrupted => {
                    summary.cancelled = true;
                    return;
                }
                AgentEvent::RunCompleted { .. } | AgentEvent::RunFailed { .. } => return,
                AgentEvent::TurnStarted { .. } => summary.turns += 1,
                AgentEvent::ToolFinished { status, .. } if status.is_denied() => {
                    summary.denied_tools += 1;
                    summary.denied_by_user +=
                        usize::from(*status == baiji_agent::ToolStatus::DeniedByUser);
                }
                _ => {}
            }
            emit(event)
        };
        // 取消时允许放弃仍在等待输出空间的增量。工具配对和重试重置仍按序交付。
        if delta {
            tokio::select! { biased; _ = pending => {}, _ = self.cancel.cancelled() => {} }
        } else {
            pending.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_agent::AgentRuntime;
    use baiji_ai::{Protocol, ProviderConfig, build_provider};
    use baiji_harness::{AgentHarness, TodoItem, TodoStatus, TodoStore};

    #[tokio::test]
    async fn denial_totals_use_status_even_with_misleading_or_translated_output() {
        use baiji_agent::{EventSink, ToolStatus};
        let cancel = CancellationToken::new();
        let events = ClientEvents {
            state: Mutex::new((RunSummary::default(), |_| std::future::ready(()))),
            cancel: &cancel,
        };
        for (status, message) in [
            (ToolStatus::Success, "[Denied by hook] example"),
            (ToolStatus::Failed, "[Denied by user] example"),
            (ToolStatus::TimedOut, "timeout"),
            (ToolStatus::Skipped, "skip"),
            (ToolStatus::Cancelled, "cancelled"),
            (ToolStatus::DeniedByUser, "用户拒绝"),
            (ToolStatus::DeniedByPolicy, "[Plan mode] read only"),
            (
                ToolStatus::DeniedByPolicy,
                "[Policy denied] outside workspace",
            ),
            (ToolStatus::DeniedByHook, "redacted"),
        ] {
            events
                .emit(AgentEvent::ToolFinished {
                    id: "c1".into(),
                    name: "test".into(),
                    output: message.into(),
                    status,
                    is_error: status.is_error(),
                    duration_ms: 1,
                    original_bytes: None,
                    original_tokens: None,
                })
                .await;
        }
        let (stats, _) = events.state.into_inner().unwrap();
        assert_eq!((stats.denied_tools, stats.denied_by_user), (4, 1));
    }

    #[tokio::test]
    async fn a_blocked_delta_waits_for_capacity_and_can_be_cancelled() {
        use baiji_agent::EventSink;
        let cancel = CancellationToken::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let events = ClientEvents {
            state: Mutex::new((RunSummary::default(), |event| async {
                tx.send(event).await.unwrap();
            })),
            cancel: &cancel,
        };
        let delta = |s: &str| AgentEvent::TextDelta { text: s.into() };
        events.emit(delta("first")).await;
        let second = events.emit(delta("second"));
        tokio::pin!(second);
        assert!(futures::poll!(&mut second).is_pending());
        assert!(matches!(rx.recv().await, Some(AgentEvent::TextDelta { text }) if text == "first"));
        second.await;
        let blocked = events.emit(delta("blocked"));
        tokio::pin!(blocked);
        assert!(futures::poll!(&mut blocked).is_pending());
        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(1), blocked)
            .await
            .unwrap();
        assert!(
            matches!(rx.recv().await, Some(AgentEvent::TextDelta { text }) if text == "second")
        );
        assert!(rx.try_recv().is_err());
        events.emit(AgentEvent::StreamRestarted).await;
        assert!(matches!(rx.recv().await, Some(AgentEvent::StreamRestarted)));
    }

    #[tokio::test]
    async fn session_controls_are_independent_and_continuation_obeys_the_chain_budget() {
        let dir = tempfile::tempdir().unwrap();
        let provider = build_provider(ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "unused",
            "mock",
        ))
        .unwrap();
        let mut harness =
            AgentHarness::new(Arc::new(AgentRuntime::new(provider)), dir.path()).unwrap();
        let todos = Arc::new(TodoStore::new());
        harness.set_todos(todos.clone());
        todos.replace(vec![TodoItem {
            parent_id: None,
            id: 1,
            content: "open".into(),
            status: TodoStatus::Pending,
            note: None,
        }]);
        let session = SessionManager::from(harness);
        let policy = AutoContinueConfig {
            enabled: false,
            max_turns: 3,
        };
        assert_eq!(session.continuation(policy, 1, false), Continuation::Stop);
        session.set_goal(Some("goal")).await.unwrap();
        assert!(matches!(
            session.continuation(policy, 1, false),
            Continuation::Continue(_)
        ));
        assert_eq!(
            session.continuation(policy, 3, false),
            Continuation::BudgetExhausted
        );
        assert_eq!(session.continuation(policy, 1, true), Continuation::Stop);
        session.set_plan_mode(true);
        assert_eq!(session.continuation(policy, 1, false), Continuation::Stop);
        session.set_plan_mode(false);
        session.record_turn_limit().unwrap();
        assert_eq!(session.continuation(policy, 1, false), Continuation::Stop);
        assert_eq!(
            session.task_progress().unwrap().blocker,
            Some(baiji_harness::TaskBlock::TurnLimit)
        );
        session.new_session().await.unwrap();
        assert_eq!(session.continuation(policy, 1, false), Continuation::Stop);
        assert!(!todos.has_open());
    }

    #[test]
    fn replacing_a_run_preserves_pending_steering_and_resets_cancellation() {
        let mut current = RunControl::default();
        current.cancel.cancel();
        current.steering.push("first");
        current.steering.push("second");
        let previous = current.clone();
        let active = current.next_run();
        assert!(!active.cancel.is_cancelled());
        assert!(previous.steering.is_empty());
        previous.steering.push("old");
        assert_eq!(active.steering.drain(), ["first", "second"]);
        current.cancel.cancel();
        assert!(active.cancel.is_cancelled());
    }
}
