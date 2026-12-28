//! 单个工具调用的执行管道。工具失败一律作为 ToolOutput 交还模型。
use super::helpers::CANCELLED_BY_USER;
use super::repair::{coerce_args, resolve_tool_name};
use super::{AgentRuntime, RunContext};
use crate::{AgentEvent, ConfirmationDecision, ConfirmationRequest, ToolOutput, ToolStatus};
use baiji_ai::ToolCall;
use baiji_telemetry::{AttrValue, attrs};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

impl RunContext<'_> {
    /// 无效参数或未知工具也必须有配对的开始和结束事件。
    pub(super) async fn reject_call(&self, call: &ToolCall, message: String) -> ToolOutput {
        self.events
            .emit(AgentEvent::ToolStarted {
                id: call.id.clone(),
                name: call.name.clone(),
                args: call.arguments.clone(),
            })
            .await;
        let output = ToolOutput::err(message);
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
    /// A foreground check uses the same bash implementation, approvals,
    /// cancellation, risk checks, hooks and telemetry as a normal tool call.
    pub async fn verify_command(
        &self,
        command: &str,
        custom: bool,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        if self.tools.get("bash").is_none() {
            return ToolOutput::policy_denied("bash is not registered");
        }
        let run = RunContext {
            events: &crate::event::DiscardEvents,
            cancel,
            steering: &crate::SteeringQueue::new(),
            confirmation: self.confirmation.for_verification(custom),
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
            output = self.execute_tool_with_hooks(&call, &run, None) => output,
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
        Ok(self.execute_tool_with_hooks(&call, &run, None).await.status)
    }

    /// 工具执行 + hooks + HITL 确认 + 事件 + 遥测
    pub(super) async fn execute_tool_with_hooks(
        &self,
        tool_call: &ToolCall,
        run: &RunContext<'_>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> ToolOutput {
        let events = run.events;
        // 工具名修复（functions.read / read_file / Bash → read / bash）；未知名带建议回给模型
        let resolved = match resolve_tool_name(&tool_call.name, &self.tools) {
            Ok(resolved) => resolved,
            Err(message) => {
                warn!("unknown tool '{}'", tool_call.name);
                return run.reject_call(tool_call, message).await;
            }
        };
        let name = resolved.as_str();
        if name != tool_call.name {
            info!("tool name '{}' resolved to '{name}'", tool_call.name);
        }
        // 按 schema 宽松纠正参数类型（"true" → true、"10" → 10）；hooks、确认框、
        // 工具本体看到的都是纠正后的参数
        let call_args = match self.tools.get(name) {
            Some(tool) => coerce_args(&tool.parameters(), tool_call.arguments.clone()),
            None => tool_call.arguments.clone(),
        };
        events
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

        // 计划模式在钩子之前检查；工具实际开始前还要复核审批期间的模式切换。
        let output = if !self.tool_allowed(name) {
            tool_span.set_attribute("denied", AttrValue::from("plan_mode"));
            plan_denial(name)
        } else {
            let output = tool_span
                .scope(self.authorize_and_run(tool_call, name, call_args, run, permit))
                .await;
            let status = output.status;
            // 结果钩子允许脱敏，不能抹掉取消或拒绝状态。
            match self.hooks.tool_result(name, output.clone()).await {
                Ok(rewritten) if run.confirmation.verification && status.is_error() => {
                    rewritten.with_status(status)
                }
                Ok(rewritten) => rewritten.normalized(status),
                Err(error) => {
                    warn!("tool_result hook failed on '{name}': {error}");
                    output.normalized(status)
                }
            }
        };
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
    ) -> ToolOutput {
        // 钩子改写后的参数必须同时用于确认和执行。
        let args = match self.hooks.tool_call(name, &args).await {
            Ok(crate::HookDecision::Modify(new_args))
                if run.confirmation.verification && new_args != args =>
            {
                return ToolOutput::err("Verification command modified by hook")
                    .with_status(ToolStatus::DeniedByHook);
            }
            Ok(crate::HookDecision::Modify(new_args)) => new_args,
            Ok(crate::HookDecision::Deny(reason)) => {
                run.confirmation.permissions().record(
                    name,
                    false,
                    crate::permissions::Decision::Blocked,
                );
                return ToolOutput::err(format!("[Denied by hook] {reason}"))
                    .with_status(ToolStatus::DeniedByHook);
            }
            Err(error) => {
                return ToolOutput::err(format!("[Denied by hook] hook error: {error}"))
                    .with_status(ToolStatus::DeniedByHook);
            }
            Ok(crate::HookDecision::Proceed) => args,
        };
        if !self.tool_allowed(name) {
            return plan_denial(name);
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
            let request = ConfirmationRequest {
                call_id: Some(call.id.clone()),
                directory: prepared.as_ref().map(|c| c.directory.clone()),
                file_change: prepared.as_ref().map(|change| change.preview.clone()),
                ..ConfirmationRequest::new(name, args.clone())
            };
            if let ConfirmationDecision::Deny(reason) =
                run.confirmation.confirm(request, run.cancel).await
            {
                let status = if run.cancel.is_cancelled() {
                    ToolStatus::Cancelled
                } else {
                    ToolStatus::DeniedByUser
                };
                return ToolOutput::err(format!("[Denied by user] {reason}")).with_status(status);
            }
        }
        if !self.tool_allowed(name) {
            return plan_denial(name);
        }
        if let Some(change) = prepared {
            let output = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
                output = change.apply => output,
            };
            if output.is_error {
                run.confirmation.revoke(name);
            }
            return output;
        }
        self.run_tool(name, args, run.cancel, permit).await
    }

    /// 执行工具本体（查找 + 调用，错误包装为 ToolOutput）。
    ///
    /// 取消 = 丢弃工具的 future：bash 的进程组守卫会随之 SIGKILL 整个进程组，
    /// 其它工具的 IO 在下一个 await 点停止。
    async fn run_tool(
        &self,
        name: &str,
        args: serde_json::Value,
        cancel: &CancellationToken,
        permit: Option<OwnedSemaphorePermit>,
    ) -> ToolOutput {
        let Some(tool) = self.tools.get(name) else {
            return ToolOutput::err(format!("[Unknown tool: {}]", name));
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled),
            result = async {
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
