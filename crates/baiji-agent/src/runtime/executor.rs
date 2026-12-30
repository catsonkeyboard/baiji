//! 单个工具调用的执行管道。工具失败一律作为 ToolOutput 交还模型。
use super::helpers::CANCELLED_BY_USER;
use super::repair::{coerce_args, resolve_tool_name};
use super::{AgentRuntime, RunContext};
use crate::subagent::runs::Ticket;
use crate::{AgentEvent, ConfirmationDecision, ConfirmationRequest, ToolOutput, ToolStatus};
use baiji_ai::ToolCall;
use baiji_telemetry::{AttrValue, attrs};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

mod batch;

struct CallTrace {
    started: std::time::Instant,
    span: baiji_telemetry::TraceSpan,
}

impl RunContext<'_> {
    /// 无效参数或未知工具也必须有配对的开始和结束事件。
    pub(super) async fn reject_call(
        &self,
        runtime: &AgentRuntime,
        call: &ToolCall,
        message: String,
    ) -> ToolOutput {
        self.events
            .emit(AgentEvent::ToolStarted {
                id: call.id.clone(),
                name: call.name.clone(),
                args: call.arguments.clone(),
            })
            .await;
        let output = ToolOutput::err(message).with_issue(crate::EditIssue::Arguments);
        if let Ok(name) = resolve_tool_name(&call.name, &runtime.tools)
            && matches!(name.as_str(), "edit" | "write")
            && let Some(task) = self.task
        {
            task.observe_edit(output.status, output.edit_issue);
        }
        runtime.account_tool(self, &call.name, &output);
        self.emit_result(call, &call.name, &output, 0).await;
        output
    }

    async fn emit_result(
        &self,
        call: &ToolCall,
        name: &str,
        output: &ToolOutput,
        duration_ms: u64,
    ) {
        self.events
            .emit(AgentEvent::ToolFinished {
                id: call.id.clone(),
                name: name.to_owned(),
                output: output.content.clone(),
                status: output.status,
                is_error: output.is_error,
                duration_ms,
                original_bytes: output.original_bytes,
                original_tokens: output.original_tokens,
            })
            .await;
    }
}

fn plan_denial(name: &str) -> ToolOutput {
    ToolOutput::policy_denied(format!(
        "[Plan mode] tool '{name}' is not allowed while planning — this session is \
         read-only. Explore with read/search/grep/task, then present your \
         implementation plan as the final answer; the user approves it before execution."
    ))
}

impl AgentRuntime {
    fn account_tool(&self, run: &RunContext<'_>, name: &str, output: &ToolOutput) {
        if let Some(sink) = self.usage_sink() {
            let source = if run.confirmation.verification {
                crate::usage::Source::Verification
            } else if self.tools.get(name).is_some_and(|t| t.is_external_agent()) {
                crate::usage::Source::External
            } else {
                self.policy.source
            };
            crate::usage::report(
                sink,
                source,
                self.provider().as_ref(),
                crate::usage::Sample::tool(output),
            );
        }
    }

    pub fn subagent_tool(&self) -> Option<&crate::SubagentTool> {
        self.tools.get("task")?.as_subagent()
    }

    /// User-initiated retry gets fresh approvals and traverses both hooks.
    /// Never insert a second response for an already committed tool_call_id.
    pub async fn retry_subagent(
        &self,
        id: u64,
        cancel: &CancellationToken,
    ) -> anyhow::Result<ToolStatus> {
        let Some((ticket, arguments)) = self.subagent_tool().and_then(|t| t.retry(id)) else {
            anyhow::bail!("Subtask unavailable for retry or role changed")
        };
        let call = ToolCall {
            id: format!("retry-{}", ticket.id),
            name: "task".into(),
            arguments,
        };
        let run = RunContext {
            task: None,
            constraint: None,
            events: &crate::event::DiscardEvents,
            cancel,
            steering: &crate::SteeringQueue::new(),
            confirmation: self.confirmation.for_run(),
            max_turns: 0,
        };
        let output = self
            .execute_tool_with_hooks(&call, &run, None, Some(&ticket))
            .await;
        ticket.finish(&output);
        Ok(output.status)
    }

    /// A foreground check uses the same bash implementation, approvals,
    /// cancellation, risk checks, hooks and telemetry as a normal tool call.
    pub async fn verify_command(
        &self,
        command: &str,
        custom: bool,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        self.verify_with_expectation(command, custom, None, cancel)
            .await
    }

    /// The expected value is never exposed to the model, shell or command hook.
    pub async fn verify_with_expectation(
        &self,
        command: &str,
        custom: bool,
        expected_json: Option<&serde_json::Value>,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        self.verify_check(command, custom, expected_json, None, cancel)
            .await
    }

    /// A fixed, separately approved command receives only the serialized inputs.
    pub async fn verify_check(
        &self,
        command: &str,
        custom: bool,
        expected_json: Option<&serde_json::Value>,
        stdin: Option<&[u8]>,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        if stdin.is_some() && expected_json.is_none() {
            return ToolOutput::policy_denied("Missing case expectations");
        }
        self.checked_command(
            command,
            custom,
            expected_json.map(|value| super::Constraint::Json(value, stdin)),
            cancel,
        )
        .await
    }

    pub async fn verify_mutant(
        &self,
        command: &str,
        expected: &serde_json::Value,
        input: &[u8],
        cancel: &CancellationToken,
    ) -> ToolOutput {
        self.checked_command(
            command,
            true,
            Some(super::Constraint::Mutant(expected, input)),
            cancel,
        )
        .await
    }

    async fn checked_command(
        &self,
        command: &str,
        custom: bool,
        constraint: Option<super::Constraint<'_>>,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        if self.tools.get("bash").is_none() {
            return ToolOutput::policy_denied("bash is not registered");
        }
        let run = RunContext {
            task: None,
            constraint,
            events: &crate::event::DiscardEvents,
            cancel,
            steering: &crate::SteeringQueue::new(),
            confirmation: self
                .confirmation
                .for_verification(custom || constraint.is_some()),
            max_turns: 0,
        };
        let call = ToolCall {
            id: "verification".to_owned(),
            name: "bash".to_owned(),
            arguments: serde_json::json!({"command":command,"run_in_background":false}),
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
            output = self.execute_tool_with_hooks(&call, &run, None,None) => output,
        }
    }

    /// 用户直接指定已注册的外部代理。复用模型调用的审批、取消、钩子和遥测，
    /// 不请求模型，不创建会话消息。直接命令必须精确匹配，不能修复成其他工具名。
    pub async fn execute_external_agent(
        &self,
        name: &str,
        prompt: &str,
        events: &dyn crate::EventSink,
        cancel: &CancellationToken,
    ) -> anyhow::Result<ToolStatus> {
        anyhow::ensure!(
            self.tools
                .get(name)
                .is_some_and(|tool| tool.is_external_agent()),
            "external agent is not registered"
        );
        let run = RunContext {
            task: None,
            constraint: None,
            events,
            cancel,
            steering: &crate::SteeringQueue::new(),
            confirmation: self.confirmation.for_run(),
            max_turns: 0,
        };
        let call = ToolCall {
            id: name.to_owned(),
            name: name.to_owned(),
            arguments: serde_json::json!({"prompt":prompt}),
        };
        Ok(self
            .execute_tool_with_hooks(&call, &run, None, None)
            .await
            .status)
    }

    /// 工具执行 + hooks + HITL 确认 + 事件 + 遥测
    pub(super) async fn execute_tool_with_hooks(
        &self,
        tool_call: &ToolCall,
        run: &RunContext<'_>,
        permit: Option<OwnedSemaphorePermit>,
        job: Option<&Ticket>,
    ) -> ToolOutput {
        // 工具名修复（functions.read / read_file / Bash → read / bash）；未知名带建议回给模型
        let resolved = match resolve_tool_name(&tool_call.name, &self.tools) {
            Ok(resolved) => resolved,
            Err(message) => {
                warn!("unknown tool '{}'", tool_call.name);
                return run.reject_call(self, tool_call, message).await;
            }
        };
        let name = resolved.as_str();
        if name != tool_call.name {
            info!("tool name '{}' resolved to '{name}'", tool_call.name);
        }
        let (call_args, trace) = self.start_tool(tool_call, name, run).await;
        let draft_blocked =
            matches!(run.constraint, Some(super::Constraint::Draft(_))) && !self.draft_tool(name);
        let stage_blocked =
            matches!(run.constraint, Some(super::Constraint::Stage(_))) && !self.stage_tool(name);
        let allowed = self.tool_allowed(name) && !draft_blocked && !stage_blocked;
        // 计划模式在钩子之前检查；工具实际开始前还要复核审批期间的模式切换。
        let output = if draft_blocked {
            ToolOutput::policy_denied(
                "Design drafting allows local inspection and edits to the draft only",
            )
        } else if stage_blocked {
            ToolOutput::policy_denied("This tool is unavailable during a staged implementation")
        } else if !allowed {
            trace
                .span
                .set_attribute("denied", AttrValue::from("plan_mode"));
            plan_denial(name)
        } else {
            trace
                .span
                .scope(self.authorize_and_run(tool_call, name, call_args, run, permit, job))
                .await
        };
        self.finish_tool(tool_call, name, run, trace, output, allowed)
            .await
    }

    async fn start_tool(
        &self,
        tool_call: &ToolCall,
        name: &str,
        run: &RunContext<'_>,
    ) -> (serde_json::Value, CallTrace) {
        // 按 schema 宽松纠正参数类型（"true" → true、"10" → 10）；hooks、确认框、
        // 工具本体看到的都是纠正后的参数
        let call_args = match self.tools.get(name) {
            Some(tool) => coerce_args(&tool.parameters(), tool_call.arguments.clone()),
            None => tool_call.arguments.clone(),
        };
        run.events
            .emit(AgentEvent::ToolStarted {
                id: tool_call.id.clone(),
                name: name.to_string(),
                args: call_args.clone(),
            })
            .await;

        let started = std::time::Instant::now();
        let tool_span =
            baiji_telemetry::TraceSpan::start(self.telemetry.as_ref(), "agent.tool", || {
                attrs(&[("name", AttrValue::from(name.to_string()))])
            });

        (
            call_args,
            CallTrace {
                started,
                span: tool_span,
            },
        )
    }

    async fn finish_tool(
        &self,
        tool_call: &ToolCall,
        name: &str,
        run: &RunContext<'_>,
        trace: CallTrace,
        output: ToolOutput,
        run_hooks: bool,
    ) -> ToolOutput {
        let CallTrace {
            started,
            span: tool_span,
        } = trace;
        let issue = output.edit_issue;
        let output = if !run_hooks {
            output
        } else {
            let status = output.status;
            // 结果钩子允许脱敏，不能抹掉取消或拒绝状态。
            match self.hooks.tool_result(name, output.clone()).await {
                Ok(rewritten)
                    if (run.confirmation.verification || matches!(name, "edit" | "write"))
                        && status.is_error() =>
                {
                    rewritten.with_status(status)
                }
                Ok(rewritten) => rewritten.normalized(status),
                Err(error) => {
                    warn!("tool_result hook failed on '{name}': {error}");
                    output.normalized(status)
                }
            }
        };
        if matches!(name, "edit" | "write")
            && let Some(task) = run.task
        {
            task.observe_edit(output.status, issue);
        }
        let duration_ms = started.elapsed().as_millis() as u64;
        tool_span.set_attribute("duration_ms", AttrValue::Uint(duration_ms));
        tool_span.set_attribute("is_error", AttrValue::Bool(output.is_error));
        tool_span.set_attribute(
            "bytes_delivered",
            AttrValue::Uint(output.content.len() as u64),
        );
        tool_span.set_attribute(
            "tokens_delivered",
            AttrValue::Uint(crate::estimate_text_tokens(&output.content) as u64),
        );
        if let Some(original) = output.original_bytes {
            tool_span.set_attribute("bytes_original", AttrValue::Uint(original));
            tool_span.set_attribute("bytes_saved", AttrValue::Uint(output.bytes_saved()));
        }
        if let Some(tokens) = output.original_tokens {
            tool_span.set_attribute("tokens_original", AttrValue::Uint(tokens));
            tool_span.set_attribute("tokens_saved", AttrValue::Uint(output.tokens_saved()));
        }
        self.account_tool(run, name, &output);
        tool_span.finish(output.status.as_str());

        run.emit_result(tool_call, name, &output, duration_ms).await;
        output
    }

    async fn authorize_and_run(
        &self,
        call: &ToolCall,
        name: &str,
        args: serde_json::Value,
        run: &RunContext<'_>,
        permit: Option<OwnedSemaphorePermit>,
        job: Option<&Ticket>,
    ) -> ToolOutput {
        let args = match self.filter_args(call, name, args, run).await {
            Ok(args) => args,
            Err(output) => return output,
        };
        let draft = match run.constraint {
            Some(super::Constraint::Draft(path)) if matches!(name, "edit" | "write") => Some(path),
            _ => None,
        };
        if let Some(path) = draft {
            let requested = std::path::Path::new(args["path"].as_str().unwrap_or(""));
            let relative =
                std::path::Path::new(".baiji/specs").join(path.file_name().unwrap_or_default());
            if requested != path && requested != relative {
                return ToolOutput::policy_denied("Only the current design draft may be modified");
            }
        }
        let mut prepared = None;
        if run.confirmation.needs(name) {
            if run.confirmation.wants_file_preview()
                && let Some(tool) = self.tools.get(name)
            {
                prepared = tokio::select! {
                    biased;
                    _ = run.cancel.cancelled() => return ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
                    change = tool.prepare_file_change(&args) => match change {
                        Ok(change) => change,
                        Err(output) => return output,
                    },
                };
            }
            if let Err(output) = self
                .confirm_call(
                    Self::approval_request(call, name, &args, prepared.as_ref()),
                    run,
                )
                .await
            {
                return output;
            }
        }
        if !self.tool_allowed(name) {
            return plan_denial(name);
        }
        let staged_change = matches!(run.constraint, Some(super::Constraint::Stage(_)))
            && matches!(name, "edit" | "write");
        if draft.is_some() || staged_change {
            if prepared.is_none()
                && let Some(tool) = self.tools.get(name)
            {
                prepared = tokio::select! {
                    biased;
                    _=run.cancel.cancelled()=>return ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
                    change=tool.prepare_file_change(&args)=>match change{Ok(c)=>c, Err(e)=>return e}
                };
            }
            let Some(change) = prepared.as_ref() else {
                return ToolOutput::policy_denied(
                    "A prepared change is required for this operation",
                );
            };
            if draft.is_some_and(|path| change.target != path) {
                return ToolOutput::policy_denied("Design draft target changed");
            }
            if let Some(super::Constraint::Stage(policy)) = run.constraint {
                if let Err(reason) = policy.review(change) {
                    return reason;
                }
                if let Some(tool) = self.tools.get(name)
                    && let Err(reason) = tool
                        .review_syntax(&change.target, change.preview.clone())
                        .await
                {
                    return reason;
                }
            }
        }
        if let Some(change) = prepared {
            let path = change.preview.path.clone();
            let output = self.apply_change(name, change, run).await;
            return self.after_change(name, Some(path), output, run).await;
        }
        let changed = matches!(name, "write" | "edit")
            .then(|| args.get("path")?.as_str().map(str::to_owned))
            .flatten();
        let tracked = job.map(|t| (t, args == call.arguments));
        let output = self.run_tool(name, args, run, permit, tracked).await;
        self.after_change(name, changed, output, run).await
    }

    async fn filter_args(
        &self,
        call: &ToolCall,
        name: &str,
        args: serde_json::Value,
        run: &RunContext<'_>,
    ) -> Result<serde_json::Value, ToolOutput> {
        // 钩子改写后的参数必须同时用于确认和执行。
        let args = match self.hooks.tool_call(name, &args).await {
            Ok(crate::HookDecision::Modify(new_args))
                if run.confirmation.verification && new_args != args =>
            {
                return Err(ToolOutput::err("Verification command modified by hook")
                    .with_status(ToolStatus::DeniedByHook));
            }
            Ok(crate::HookDecision::Modify(new_args)) => {
                if matches!(name, "edit" | "write") {
                    if args.get("expected_revision").is_some()
                        && (args.get("expected_revision") != new_args.get("expected_revision")
                            || args.get("path") != new_args.get("path"))
                    {
                        return Err(ToolOutput::err(
                            "[Denied by hook] Cannot change a guarded revision or target",
                        )
                        .with_status(ToolStatus::DeniedByHook));
                    }
                    run.events.file_target(&call.id, new_args["path"].as_str());
                }
                new_args
            }
            Ok(crate::HookDecision::Deny(reason)) => {
                run.confirmation.permissions().record(
                    name,
                    false,
                    crate::permissions::Decision::Blocked,
                );
                return Err(ToolOutput::err(format!("[Denied by hook] {reason}"))
                    .with_status(ToolStatus::DeniedByHook));
            }
            Err(error) => {
                return Err(
                    ToolOutput::err(format!("[Denied by hook] hook error: {error}"))
                        .with_status(ToolStatus::DeniedByHook),
                );
            }
            Ok(crate::HookDecision::Proceed) => args,
        };
        if !self.tool_allowed(name) {
            return Err(plan_denial(name));
        }
        if let Some(super::Constraint::Stage(policy)) = run.constraint {
            policy.validate(name, &args)?;
        }
        Ok(args)
    }

    fn approval_request(
        call: &ToolCall,
        name: &str,
        args: &serde_json::Value,
        prepared: Option<&crate::PreparedFileChange>,
    ) -> ConfirmationRequest {
        ConfirmationRequest {
            call_id: Some(call.id.clone()),
            directory: prepared.map(|c| c.directory.clone()),
            file_change: prepared.map(|change| change.preview.clone()),
            ..ConfirmationRequest::new(name, args.clone())
        }
    }

    async fn confirm_call(
        &self,
        request: ConfirmationRequest,
        run: &RunContext<'_>,
    ) -> Result<(), ToolOutput> {
        if let ConfirmationDecision::Deny(reason) =
            run.confirmation.confirm(request, run.cancel).await
        {
            let status = if run.cancel.is_cancelled() {
                ToolStatus::Cancelled
            } else {
                ToolStatus::DeniedByUser
            };
            return Err(ToolOutput::err(format!("[Denied by user] {reason}")).with_status(status));
        }
        Ok(())
    }

    async fn apply_change(
        &self,
        name: &str,
        change: crate::PreparedFileChange,
        run: &RunContext<'_>,
    ) -> ToolOutput {
        let output = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
            output = change.apply => output,
        };
        if output.is_error {
            run.confirmation.revoke(name);
        } else if let Some(super::Constraint::Stage(policy)) = run.constraint {
            policy.applied(&change.target, &change.preview);
        }
        output
    }

    async fn after_change(
        &self,
        name: &str,
        changed: Option<String>,
        mut output: ToolOutput,
        run: &RunContext<'_>,
    ) -> ToolOutput {
        if !output.is_error
            && let Some(path) = changed
            && let Some(tool) = self.tools.get(name)
        {
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => {},
                feedback = tool.after_file_change(&path) => if let Some(text) = feedback {
                    output.content.push('\n');
                    output.content.push_str(&text);
                }
            }
        }
        output
    }

    /// 执行工具本体（查找 + 调用，错误包装为 ToolOutput）。
    ///
    /// 取消 = 丢弃工具的 future：bash 的进程组守卫会随之 SIGKILL 整个进程组，
    /// 其它工具的 IO 在下一个 await 点停止。
    async fn run_tool(
        &self,
        name: &str,
        args: serde_json::Value,
        run: &RunContext<'_>,
        permit: Option<OwnedSemaphorePermit>,
        tracked: Option<(&Ticket, bool)>,
    ) -> ToolOutput {
        let Some(tool) = self.tools.get(name) else {
            return ToolOutput::err(format!("[Unknown tool: {}]", name));
        };
        tokio::select! {
            biased;
            _ = run.cancel.cancelled() => ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
            result = async {
                if let Some(super::Constraint::Mutant(expected,input))=run.constraint {
                    return tool.execute_mutant_check(args,expected,input).await;
                }
                if let Some(super::Constraint::Json(expected,input))=run.constraint {
                    return match input {
                        Some(input)=>tool.execute_case_check(args,expected,input).await,
                        None=>tool.execute_json_check(args,expected).await,
                    }
                }
                if let (Some(child),Some((job,replayable)))=(tool.as_subagent(),tracked){
                    return Box::pin(child.tracked(args,permit,job,replayable)).await;
                }
                match permit {
                    Some(permit) => tool.execute_with_permit(args,permit).await,
                    None => tool.execute(args).await,
                }
            } => match result {
                Ok(output) => output,
                Err(e) => ToolOutput::err(format!("[Tool error] {}", e)),
            },
        }
    }
}
