//! Consecutive cross-file replacements share a preflight, never a permission.
//! Keep the original tool IDs and result ordering, including on cancellation.
use super::{AgentRuntime, CallTrace, RunContext, ToolCall, ToolOutput, ToolStatus, plan_denial};
use crate::runtime::helpers::invalid_args_message;
use crate::tool::{BatchEditor, StagedEdit};
use baiji_ai::{StopReason, ToolResult};
use std::collections::HashSet;

const MAX_SNAPSHOTS: usize = 16 * 1024 * 1024;

struct Pending {
    trace: CallTrace,
    args: serde_json::Value,
    edit: Option<StagedEdit>,
    hooked: bool,
}

impl AgentRuntime {
    fn edit_allowed(&self, run: &RunContext<'_>) -> Result<(), ToolOutput> {
        if let Some(output) = run.skipped() {
            Err(output)
        } else if !self.tool_allowed("edit") {
            Err(plan_denial("edit"))
        } else {
            Ok(())
        }
    }

    async fn prepare_group(
        &self,
        calls: &[ToolCall],
        pending: &mut [Pending],
        editor: &dyn BatchEditor,
        run: &RunContext<'_>,
    ) -> Result<(), (usize, ToolOutput)> {
        let gate = run.confirmation.needs("edit");
        let preview = run.confirmation.wants_file_preview();
        let mut bytes = 0;
        let mut targets = HashSet::new();
        for (i, (call, item)) in calls.iter().zip(pending.iter_mut()).enumerate() {
            self.edit_allowed(run).map_err(|e| (i, e))?;
            item.hooked = true;
            item.args = item
                .trace
                .span
                .scope(self.filter_args(call, "edit", item.args.take(), run))
                .await
                .map_err(|e| (i, e))?;
            // Headless denial must happen before reading a file.
            if gate && !preview {
                self.confirm_call(Self::approval_request(call, "edit", &item.args, None), run)
                    .await
                    .map_err(|e| (i, e))?;
            }
            self.edit_allowed(run).map_err(|e| (i, e))?;
            let edit = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err((i, ToolOutput::err(super::CANCELLED_BY_USER).with_status(ToolStatus::Cancelled))),
                edit = editor.stage(&item.args) => edit.map_err(|e| (i,e))?,
            };
            if let Some(super::super::Constraint::Stage(policy)) = run.constraint {
                policy.review(&edit.change).map_err(|reason| (i, reason))?;
                if let Some(tool) = self.tools.get("edit") {
                    tool.review_syntax(&edit.change.target, edit.change.preview.clone())
                        .await
                        .map_err(|reason| (i, reason))?;
                }
            }
            if !targets.insert(edit.target.clone()) {
                return Err((
                    i,
                    ToolOutput::err(
                        "[Edit group] Duplicate target. Combine replacements for one file in edits.",
                    ),
                ));
            }
            let change = &edit.change.preview;
            bytes += change.before.as_ref().map_or(0, String::len) + change.after.len();
            if bytes > MAX_SNAPSHOTS {
                return Err((
                    i,
                    ToolOutput::err(
                        "[Edit group] Snapshots exceed 16 MiB. Split the change into smaller groups.",
                    ),
                ));
            }
            item.edit = Some(edit);
        }
        if gate && preview {
            for (i, (call, item)) in calls.iter().zip(pending.iter_mut()).enumerate() {
                self.edit_allowed(run).map_err(|e| (i, e))?;
                let mut request = Self::approval_request(
                    call,
                    "edit",
                    &item.args,
                    Some(&item.edit.as_ref().unwrap().change),
                );
                request.edit_group = Some((i + 1, calls.len()));
                self.confirm_call(request, run).await.map_err(|e| (i, e))?;
            }
        }
        // Approval of a later file may have taken minutes. Recheck all
        // targets before the first publish, then each again inside commit.
        for (i, item) in pending.iter_mut().enumerate() {
            self.edit_allowed(run).map_err(|e| (i, e))?;
            item.edit
                .as_mut()
                .unwrap()
                .recheck
                .as_mut()
                .await
                .map_err(|e| (i, e))?;
        }
        Ok(())
    }

    pub(in crate::runtime) async fn edit_group(
        &self,
        calls: &[ToolCall],
        invalid: &HashSet<String>,
        stop: Option<&StopReason>,
        run: &RunContext<'_>,
        editor: &dyn BatchEditor,
    ) -> Vec<ToolResult> {
        let mut pending = Vec::with_capacity(calls.len());
        for call in calls {
            let (args, trace) = self.start_tool(call, "edit", run).await;
            pending.push(Pending {
                trace,
                args,
                edit: None,
                hooked: false,
            });
        }
        let preflight = match calls.iter().position(|c| invalid.contains(&c.id)) {
            Some(i) => Err((
                i,
                ToolOutput::err(invalid_args_message("edit", stop, self.max_tokens()))
                    .with_issue(crate::EditIssue::Arguments),
            )),
            None => self.prepare_group(calls, &mut pending, editor, run).await,
        };
        let mut outputs = Vec::with_capacity(calls.len());
        if let Err((failed, reason)) = preflight {
            run.confirmation.revoke("edit");
            for i in 0..calls.len() {
                let output = if i == failed {
                    reason.clone()
                } else {
                    let output = ToolOutput::err(format!(
                        "[Edit group] No files written. Step #{} did not pass preflight.",
                        failed + 1
                    ));
                    if reason.status.is_denied()
                        || matches!(reason.status, ToolStatus::Cancelled | ToolStatus::Skipped)
                    {
                        output.with_status(ToolStatus::Skipped)
                    } else {
                        output.with_issue(crate::EditIssue::GroupAborted)
                    }
                };
                outputs.push(output);
            }
        } else {
            let mut stopped = false;
            for item in &mut pending {
                let result = if stopped {
                    ToolOutput::err("[Edit group] Not applied after an earlier failure. Inspect completed changes before continuing.").with_status(ToolStatus::Skipped)
                } else if let Err(output) = self.edit_allowed(run) {
                    output
                } else {
                    let change = item.edit.take().unwrap().change;
                    item.trace
                        .span
                        .scope(self.apply_change("edit", change, run))
                        .await
                };
                stopped |= result.is_error;
                outputs.push(result);
            }
            if stopped {
                run.confirmation.revoke("edit");
            }
        }
        // Only ask the language server after the group's final filesystem state.
        let mut results = Vec::with_capacity(calls.len());
        for ((call, item), mut output) in calls.iter().zip(pending).zip(outputs) {
            if !output.is_error {
                let path = item.args["path"].as_str().map(str::to_owned);
                output = self.after_change("edit", path, output, run).await;
            }
            let output = self
                .finish_tool(call, "edit", run, item.trace, output, item.hooked)
                .await;
            results.push(output.into_result(&call.id));
        }
        results
    }
}
