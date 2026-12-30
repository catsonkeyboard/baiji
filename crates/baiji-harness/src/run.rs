//! 单次运行的生命周期。执行结果在持久化、图片清理后才对外可见。
use crate::{AgentHarness, CompactionPolicy, Record, UsageAnchor, run_events, stub, templates};
use anyhow::Result;
use baiji_agent::EventSink;
use baiji_agent::{AgentEvent, RunOptions, SteeringQueue};
use baiji_ai::Message;
use tokio_util::sync::CancellationToken;
use tracing::info;

/// 正常返回和调用方直接丢弃 future 都必须释放本轮图片，不能把图片带到下一次请求。
struct RunScope<'a> {
    harness: &'a mut AgentHarness,
    has_images: bool,
    finished: bool,
}

impl Drop for RunScope<'_> {
    fn drop(&mut self) {
        let h = &mut *self.harness;
        if let Ok(revision) = h.store.revision(&h.session.meta.id) {
            h.log_revision = revision;
        }
        if self.has_images {
            for message in &mut h.session.messages {
                message.images.clear();
            }
        }
        if !self.finished {
            if h.workflow.status == crate::TaskStatus::Running {
                h.workflow.status = crate::TaskStatus::Interrupted;
                h.workflow.paused = true;
            }
            // 已提交消息由 Runtime 的工作副本带回。取消时不再信任上一次模型的用量。
            h.last_context_tokens = None;
            h.invalidate_usage_anchor();
            if let Some(todos) = &h.todos {
                h.session.todos = todos.items();
            }
        }
    }
}

struct TemporaryModel<'a> {
    harness: &'a mut AgentHarness,
    _model: baiji_agent::ModelOverride,
    policy: CompactionPolicy,
    budget: usize,
}
impl std::ops::Deref for TemporaryModel<'_> {
    type Target = AgentHarness;
    fn deref(&self) -> &AgentHarness {
        self.harness
    }
}
impl std::ops::DerefMut for TemporaryModel<'_> {
    fn deref_mut(&mut self) -> &mut AgentHarness {
        self.harness
    }
}
impl Drop for TemporaryModel<'_> {
    fn drop(&mut self) {
        self.harness.runtime.set_context_budget(self.budget);
        self.harness.compaction = self.policy.clone();
        self.harness.last_context_tokens = None;
        self.harness.invalidate_usage_anchor();
    }
}

impl AgentHarness {
    /// Restore both routing and compaction on success, error, cancellation
    /// or a dropped run future. Keep the session and its permission policy.
    pub fn temporary_model(
        &mut self,
        provider: std::sync::Arc<dyn baiji_ai::Provider>,
        config: baiji_ai::ProviderConfig,
        limits: baiji_ai::ModelLimits,
    ) -> impl std::ops::DerefMut<Target = Self> + '_ {
        let budget = self.context_budget();
        let policy = self.compaction.clone();
        let model = self
            .runtime
            .model_handle()
            .temporary(provider, config, limits);
        self.set_context_window(limits.context_length);
        self.last_context_tokens = None;
        self.invalidate_usage_anchor();
        TemporaryModel {
            harness: self,
            _model: model,
            policy,
            budget,
        }
    }

    /// 执行一轮对话：持久化 → 压缩 → runtime 循环 → 持久化新增消息
    pub async fn run(
        &mut self,
        user_input: impl Into<String>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
    ) -> Result<String> {
        self.run_with_images(user_input, Vec::new(), events, cancel, steering)
            .await
    }

    /// 同 `run`，并把 `images` 放进这一轮的用户消息；运行结束（成功、失败、取消）后
    /// 从内存历史里去掉这些图片。落盘的消息本来就不带图片（`Message.images` 是 serde skip），
    /// 所以会话文件里只有 `user_input` 这段文字（调用方在其中写好占位行）
    pub async fn run_with_images(
        &mut self,
        user_input: impl Into<String>,
        images: Vec<baiji_ai::ImagePart>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
    ) -> Result<String> {
        self.run_with_turn_limit(user_input, images, events, cancel, steering, None)
            .await
    }

    pub async fn run_with_turn_limit(
        &mut self,
        user_input: impl Into<String>,
        images: Vec<baiji_ai::ImagePart>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
        turn_limit: Option<u32>,
    ) -> Result<String> {
        self.run_with_options(
            user_input,
            images,
            events,
            cancel,
            steering,
            RunOptions {
                turn_limit,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn run_with_options(
        &mut self,
        user_input: impl Into<String>,
        images: Vec<baiji_ai::ImagePart>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
        options: RunOptions<'_>,
    ) -> Result<String> {
        self.last_unresolved_edits = 0;
        let run_span =
            baiji_telemetry::TraceSpan::start(self.telemetry.as_ref(), "harness.run", || {
                baiji_telemetry::attrs(&[
                    (
                        "messages_before",
                        (self.session.messages.len() as u64).into(),
                    ),
                    ("images", (images.len() as u64).into()),
                ])
            });
        let result = match self
            .store
            .lock(&self.session.meta.id, Some(self.log_revision))
        {
            Err(err) => Err(err),
            Ok(_lock) => {
                let mut scope = RunScope {
                    harness: self,
                    has_images: !images.is_empty(),
                    finished: false,
                };
                let result = run_span
                    .scope(scope.harness.run_turn(
                        user_input.into(),
                        images,
                        events,
                        cancel,
                        steering,
                        options,
                    ))
                    .await;
                scope.finished = true;
                result
            }
        };
        // 只有 Harness 完成持久化和清理后，客户端才能将本次运行视为结束。
        match result {
            Ok((answer, interrupted)) => {
                run_span.set_attribute(
                    "messages_after",
                    (self.session.messages.len() as u64).into(),
                );
                run_span.finish(if interrupted {
                    "cancelled"
                } else {
                    "completed"
                });
                let terminal = if interrupted {
                    AgentEvent::Interrupted
                } else {
                    AgentEvent::RunCompleted {
                        answer: answer.clone(),
                    }
                };
                events.emit(terminal).await;
                Ok(answer)
            }
            Err(err) => {
                let error = format!("{err:#}");
                use crate::persist::SessionConflict;
                let kind = match err.downcast_ref::<SessionConflict>() {
                    Some(SessionConflict::Busy) => "session_busy",
                    Some(SessionConflict::Changed) => "session_changed",
                    None if self.requires_resume
                        || err.downcast_ref::<std::io::Error>().is_some() =>
                    {
                        "storage"
                    }
                    None => baiji_agent::error_kind(&err),
                };
                run_span.fail(kind);
                events.emit(AgentEvent::RunFailed { error }).await;
                Err(err)
            }
        }
    }

    /// `run_with_images` 的主体；图片的清理由外层负责，这里的任何返回路径都不必操心
    async fn run_turn(
        &mut self,
        user_input: String,
        images: Vec<baiji_ai::ImagePart>,
        events: &dyn EventSink,
        cancel: &CancellationToken,
        steering: &SteeringQueue,
        options: RunOptions<'_>,
    ) -> Result<(String, bool)> {
        anyhow::ensure!(
            options.turn_limit != Some(0),
            baiji_agent::RunError::NoBudget
        );
        let extra = if options.input_context.is_empty() {
            0
        } else {
            baiji_context::estimate_text_tokens(options.input_context)
        };
        anyhow::ensure!(
            self.context_budget() == 0 || extra < self.context_budget(),
            "references exceed the model context budget"
        );
        let draft = if let Some(spec) = self
            .spec_active()
            .filter(|s| s.structured && s.phase == crate::SpecPhase::Draft && !self.workflow.paused)
        {
            // Bind the workspace itself once; do not follow an alias at the
            // draft directory or leaf into a different file.
            let root = self
                .workdir()
                .ok_or_else(|| anyhow::anyhow!("design requires a workspace"))?
                .canonicalize()?;
            let path = root.join(".baiji/specs").join(format!("{}.md", spec.slug));
            anyhow::ensure!(
                path.parent().unwrap().canonicalize()? == path.parent().unwrap()
                    && !path.is_symlink(),
                "linked design draft"
            );
            Some(path)
        } else {
            None
        };
        self.ensure_writable()?;
        if !self.workflow.paused
            && self
                .spec_active()
                .is_some_and(|spec| spec.phase == crate::SpecPhase::Implement)
        {
            self.checked_spec()?;
        }
        let stage = self.stage_guard()?;
        let followup = options.task.is_some_and(|meter| meter.usage().turns > 0);
        let before = if followup {
            self.todos_snapshot()
                .into_iter()
                .map(|t| (t.id, t.status))
                .collect::<std::collections::HashMap<_, _>>()
        } else {
            Default::default()
        };
        let initial_revision = if followup {
            self.change_revision.as_ref().and_then(|read| read())
        } else {
            None
        };
        if !self.workflow.paused
            && let Some(meter) = options.task
        {
            self.workflow.update_usage(meter.usage());
        }
        self.record_input(user_input, images)
            .inspect_err(|_| self.requires_resume = true)?;
        // 生成上下文摘要也可能等待网络，Esc 必须能在模型主循环开始前生效。
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.finish_task_locked(true,None,None,None)?;
                return Ok((String::new(), true));
            },
            result = self.prepare_context(extra) => result.inspect_err(|_| self.requires_resume = true)?,
        }
        let checkpoint = self.session.messages.len();

        if let Some(store) = &self.todos {
            store.lock_planning(
                self.workflow.paused || self.workflow.spec.is_some() || self.plan_mode(),
            );
        }
        let mut prompt = self.system_prompt();
        if let Some(stage) = &stage {
            prompt.push_str(&stage.prompt());
        }
        let runtime_cancel = cancel.child_token();
        let sink = run_events::RunEvents {
            cancel: runtime_cancel.clone(),
            output: events,
            store: &self.store,
            session_id: &self.session.meta.id,
            todos: self.todos.as_deref(),
            root: self.workdir.as_deref(),
            revision: self.change_revision.as_deref(),
            workflow: &self.workflow,
            stage: stage.as_ref(),
            progress: std::sync::Mutex::new(run_events::RunProgress::for_workflow(&self.workflow)),
        };
        let answer = self
            .runtime
            .run_with_options(
                &prompt,
                &mut self.session.messages,
                &sink,
                &runtime_cancel,
                steering,
                RunOptions {
                    draft_file: draft.as_deref().or(options.draft_file),
                    stage: stage
                        .as_ref()
                        .map(|s| s as &dyn baiji_agent::runtime::StagePolicy)
                        .or(options.stage),
                    ..options
                },
            )
            .await;
        let mut progress = sink.progress.into_inner().unwrap();
        if let Some(stage) = &stage {
            stage.save(&mut self.workflow, false);
        }
        self.last_unresolved_edits = progress.unresolved.len();
        if self.workflow.status == crate::TaskStatus::Running {
            self.workflow.unresolved_edits = std::mem::take(&mut progress.unresolved);
        }
        let interrupted = progress.interrupted;
        let denied = progress.denied;
        let wrote = progress.wrote;
        let ledger = self
            .finalize_run(checkpoint, progress, extra)
            .inspect_err(|_| self.requires_resume = true)?;
        let mut answer = answer;
        if let Some(meter) = options.task
            && self.workflow.status == crate::TaskStatus::Running
        {
            if followup
                && !interrupted
                && answer.is_ok()
                && denied.is_none()
                && self.has_continuation_work()
            {
                let changed = wrote
                    && initial_revision.is_none_or(|old| {
                        self.change_revision
                            .as_ref()
                            .and_then(|read| read())
                            .is_some_and(|new| new != old)
                    });
                let advanced = changed
                    || self.todos_snapshot().iter().any(|item| {
                        self.workflow.tracks_todo(item.id)
                            && item.status != crate::TodoStatus::Pending
                            && before.get(&item.id).is_none_or(|old| {
                                *old == crate::TodoStatus::Pending
                                    || (*old != crate::TodoStatus::Done
                                        && item.status == crate::TodoStatus::Done)
                            })
                    });
                if meter.observe_followup(advanced) {
                    answer =
                        Err(baiji_agent::RunError::NoProgress(meter.usage().stagnant_runs).into());
                }
            }
            self.workflow.update_usage(meter.usage());
        }
        self.finish_task_locked(interrupted, answer.as_ref().err(), denied, ledger)?;
        answer.map(|text| (text, interrupted))
    }

    fn record_input(&mut self, user_input: String, images: Vec<baiji_ai::ImagePart>) -> Result<()> {
        if let Some(cursor) = &self.session_cursor
            && let Ok(mut current) = cursor.write()
        {
            *current = Some(self.session.meta.id.clone());
        }
        // `/name 参数` 形式且 name 是已加载的 prompt 模板 → 展开为模板正文
        let user_input =
            templates::expand_invocation(&user_input, &self.templates, &self.template_vars())
                .unwrap_or(user_input);

        // 1. 记录用户输入：内存里的这条带图片，落盘的永远只有文字
        let input = Record::Message {
            message: Message::user(&user_input),
        };
        let mut records = vec![input];
        let title = self
            .session
            .meta
            .title
            .is_none()
            .then(|| crate::session::title_from(&user_input));
        if let Some(title) = &title {
            records.push(Record::Title {
                title: title.clone(),
            });
        }
        let mut next = self.workflow.clone();
        if !next.paused {
            if !std::mem::take(&mut next.resuming) {
                next.unresolved_edits.clear();
            }
            next.status = crate::TaskStatus::Running;
            next.blocker = None;
        }
        if !next.paused || next.verification.is_some() {
            next.retire_verification();
            records.push(next.record());
        }
        self.store.append_batch(&self.session.meta.id, &records)?;
        self.workflow = next;
        if let Some(title) = title {
            self.session.meta.title = Some(title);
        }
        self.session
            .messages
            .push(Message::user_with_images(user_input, images));
        Ok(())
    }

    async fn prepare_context(&mut self, extra: usize) -> Result<()> {
        // 2. 上下文压缩（超限时旧轮次折叠为摘要；会缩短消息列表，须其后取 checkpoint）
        // usage 锚定：锚点可用时，触发判定按「字符估算 + 偏移」进行，
        // 其中偏移 = 真实占用 − 锚点前字符估算（系统提示/工具定义/tokenizer
        // 差异）。预算按偏移收紧后，stub/compact 内部的循环判据自动等价于
        // 真实占用 + 尾部估算 ≤ 预算。锚点在历史被重写后失效（版本不符）。
        let budget = self.compaction.max_estimated_tokens;
        if budget == usize::MAX {
            return Ok(());
        }
        let budget = budget.saturating_sub(extra);
        let anchored = self.valid_usage_anchor();
        let offset = self.usage_offset();
        let initial = self.history_estimate.extend(&self.session.messages);
        let observed_over =
            anchored.is_none() && self.last_context_tokens.is_some_and(|v| v > budget);
        if !observed_over && initial.saturating_add(offset) <= budget {
            return Ok(());
        }
        let anchored_policy = CompactionPolicy {
            max_estimated_tokens: budget.saturating_sub(offset),
            ..self.compaction.clone()
        };
        // 2a. 先尝试 stub 化：保留窗口外的大体积 tool result 换成 ctx 句柄引用
        //     （可逆、零 LLM 成本）；预算已含锚定偏移
        let (stubbed, stub_saved) = stub::stub_tool_results(
            &mut self.session.messages,
            self.ctx_store.as_deref(),
            &anchored_policy,
        );
        if stubbed > 0 {
            self.runtime.context_saved(stub_saved);
            info!(
                "stubbed {stubbed} old tool result(s), ~{stub_saved} tokens saved (reversible via expand)"
            );
            self.invalidate_usage_anchor(); // stub 改写了历史内容
        }
        // Stub 节省量来自同一估算器，前后消息条数不变。
        let estimated_total = initial.saturating_sub(stub_saved).saturating_add(offset);
        if !observed_over && estimated_total <= budget {
            return Ok(());
        }
        info!(
            "estimated context ~{estimated_total} tokens, reducing history to fit budget {budget}"
        );
        if let Some(summary) = self.compact_older_turns().await? {
            info!("context compacted (summary {} chars)", summary.len());
        }
        Ok(())
    }

    fn finalize_run(
        &mut self,
        checkpoint: usize,
        progress: run_events::RunProgress,
        extra: usize,
    ) -> Result<Option<Record>> {
        let run_events::RunProgress {
            tool_calls,
            original_bytes,
            delivered_bytes,
            persisted,
            measured_prefix,
            original_tokens,
            delivered_tokens,
            ..
        } = progress;
        // 存储层已经按偏移重试过。最终状态仍不确定时，不能盲目再次写入。
        if let Some(error) = progress.persist_error {
            return Err(error);
        }
        anyhow::ensure!(
            checkpoint + persisted == self.session.messages.len(),
            "session checkpoint incomplete; resume before continuing"
        );
        if let Some((observed, committed)) = measured_prefix {
            // 工具的执行结果以及随后未上报 usage 的回答不在本次计量范围内。
            let message_count = checkpoint + committed;
            self.last_context_tokens = Some(observed);
            self.usage_anchor = Some(UsageAnchor {
                // 上一轮引用不随会话保留，不能永久抬高后续消息的预算估计。
                tokens: observed.saturating_sub(extra),
                estimated: self
                    .history_estimate
                    .extend(&self.session.messages[..message_count]),
                message_count,
                version: self.history_version,
            });
        }
        // 没有工具轮次或上一次检查点之后仍有待办变更时补写。
        if let Some(todos) = &self.todos {
            run_events::checkpoint_todos(&self.store, &self.session.meta.id, todos)?;
            self.session.todos = todos.items();
        }
        // 台账（有工具调用才记录）
        if tool_calls > 0 {
            info!(
                "context ledger: {tool_calls} tool calls, {} -> {} bytes ({:.1}% saved), \
                 ~{} -> ~{} tokens ({:.1}% saved)",
                original_bytes,
                delivered_bytes,
                if original_bytes > 0 {
                    original_bytes.saturating_sub(delivered_bytes) as f64 / original_bytes as f64
                        * 100.0
                } else {
                    0.0
                },
                original_tokens,
                delivered_tokens,
                if original_tokens > 0 {
                    original_tokens.saturating_sub(delivered_tokens) as f64 / original_tokens as f64
                        * 100.0
                } else {
                    0.0
                },
            );
        }
        Ok((tool_calls > 0).then_some(Record::Ledger {
            tool_calls,
            original_bytes,
            delivered_bytes,
            original_tokens,
            delivered_tokens,
        }))
    }
}
