//! 连续独立工具可并发，写操作、审批和参数错误按原顺序单独处理。
//! 等待共享配额的任务不占用本轮的执行名额。各工具结果始终按调用顺序交付。
use super::helpers::{CANCELLED_BY_USER, SKIPPED_BY_STEERING, invalid_args_message};
use super::repair::resolve_tool_name;
use super::{AgentRuntime, RunContext};
use crate::{ToolOutput, ToolStatus, subagent::runs::Ticket};
use baiji_ai::{StopReason, ToolCall, ToolResult};
use futures::{StreamExt, stream};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

type Admission = Result<Option<OwnedSemaphorePermit>, ToolOutput>;

struct PlannedCall<'a> {
    call: &'a ToolCall,
    slots: Option<Arc<Semaphore>>,
    job: Option<Ticket>,
}

impl RunContext<'_> {
    pub(super) fn skipped(&self) -> Option<ToolOutput> {
        if self.cancel.is_cancelled() {
            Some(ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled))
        } else if !self.steering.is_empty() {
            Some(ToolOutput::err(SKIPPED_BY_STEERING).with_status(ToolStatus::Skipped))
        } else {
            None
        }
    }

    async fn acquire(
        &self,
        (index, slots, job): (usize, Arc<Semaphore>, Option<&Ticket>),
    ) -> (usize, Admission) {
        let stopped = async {
            if let Some(ticket) = job {
                ticket.cancel.cancelled().await
            } else {
                std::future::pending().await
            }
        };
        let permit = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled)),
            _ = stopped => Err(Ticket::cancelled()),
            _ = self.steering.pending() => Err(ToolOutput::err(SKIPPED_BY_STEERING).with_status(ToolStatus::Skipped)),
            permit = slots.acquire_owned() => permit.map_err(|_| ToolOutput::err("[Tool unavailable] scheduler closed")),
        };
        (index, permit.map(Some))
    }
}

impl AgentRuntime {
    pub(super) async fn schedule_tools(
        &self,
        calls: &[ToolCall],
        invalid_args: &HashSet<String>,
        stop: Option<&StopReason>,
        run: &RunContext<'_>,
    ) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(calls.len());
        let mut group = Vec::new();
        let mut batch = None;
        let mut next = 0;
        let mut single_file_until = 0;
        while next < calls.len() {
            let call = &calls[next];
            next += 1;
            let invalid = invalid_args.contains(&call.id);
            let resolved = resolve_tool_name(&call.name, &self.tools).ok();
            if !matches!(run.constraint, Some(super::Constraint::Draft(_)))
                && next > single_file_until
                && resolved.as_deref() == Some("edit")
                && let Some(editor) = self.tools.get("edit").and_then(|t| t.batch_editor())
            {
                let start = next - 1;
                let end = next
                    + calls[next..]
                        .iter()
                        .take_while(|c| {
                            resolve_tool_name(&c.name, &self.tools).as_deref() == Ok("edit")
                        })
                        .count();
                // Existing same-file sequences can depend on the preceding edit.
                // Keep their original order and semantics.
                single_file_until = end;
                let paths = &calls[start..end];
                if paths.windows(2).any(|w| {
                    !w[0].arguments["path"].is_string()
                        || w[0].arguments["path"] != w[1].arguments["path"]
                }) {
                    self.parallel_group(&group, run, &mut results).await;
                    group.clear();
                    results.extend(
                        self.edit_group(paths, invalid_args, stop, run, editor)
                            .await,
                    );
                    next = end;
                    continue;
                }
            }
            let tool = resolved
                .as_ref()
                .filter(|_| !invalid)
                .and_then(|name| self.tools.get(name));
            let job = tool.and_then(|t| t.as_subagent()).map(|child| {
                let ticket = child.runs().enqueue(&call.arguments, batch);
                batch.get_or_insert(ticket.id);
                ticket
            });
            let independent = tool.filter(|t| t.parallel() && !run.confirmation.needs(t.name()));
            if let Some(tool) = independent {
                group.push(PlannedCall {
                    call,
                    slots: tool.parallel_slots(&call.arguments),
                    job,
                });
                if self.policy.parallel_limit == 1 {
                    self.parallel_group(&group, run, &mut results).await;
                    group.clear();
                }
                continue;
            }

            self.parallel_group(&group, run, &mut results).await;
            group.clear();
            let output = if let Some(skipped) = run.skipped() {
                skipped
            } else if job.as_ref().is_some_and(|t| t.cancel.is_cancelled()) {
                Ticket::cancelled()
            } else if invalid {
                run.reject_call(
                    self,
                    call,
                    invalid_args_message(&call.name, stop, self.max_tokens()),
                )
                .await
            } else {
                self.execute_tool_with_hooks(call, run, None, job.as_ref())
                    .await
            };
            if let Some(t) = &job {
                t.finish(&output);
            }
            results.push(output.into_result(&call.id));
        }
        self.parallel_group(&group, run, &mut results).await;
        results
    }

    async fn parallel_group(
        &self,
        calls: &[PlannedCall<'_>],
        run: &RunContext<'_>,
        results: &mut Vec<ToolResult>,
    ) {
        if calls.is_empty() {
            return;
        }
        if let Some(skipped) = run.skipped() {
            for t in calls.iter().filter_map(|c| c.job.as_ref()) {
                t.finish(&skipped);
            }
            results.extend(
                calls
                    .iter()
                    .map(|item| skipped.clone().into_result(&item.call.id)),
            );
            return;
        }
        if let [single] = calls {
            let permit = match &single.slots {
                Some(slots) => run.acquire((0, slots.clone(), single.job.as_ref())).await.1,
                None => Ok(None),
            };
            results.push(self.run_admitted(0, single, run, permit).await.1);
            return;
        }
        let mut ready = Vec::new();
        let mut waiting = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            match &call.slots {
                Some(slots) => waiting.push((index, slots.clone(), call.job.as_ref())),
                None => ready.push(index),
            }
        }
        // 同一批次只在共享信号量排一个等待者，避免一个会话占满其他会话的队列。
        let mut ready = stream::iter(ready);
        let mut waiting = waiting.into_iter().peekable();
        let limit = self
            .subagent_tool()
            .and_then(|t| t.runs().limit())
            .unwrap_or(self.policy.parallel_limit);
        let mut children = 0usize;
        let mut admission = stream::FuturesUnordered::new();
        let mut running = stream::FuturesUnordered::new();
        let mut ordered = vec![None; calls.len()];
        loop {
            if admission.is_empty()
                && (children < limit || waiting.peek().is_some_and(|(_, _, job)| job.is_none()))
                && let Some(next) = waiting.next()
            {
                admission.push(run.acquire(next));
            }
            let has_room = running.len() < self.policy.parallel_limit;
            tokio::select! {
                biased;
                Some((index, permit)) = admission.next(), if has_room && !admission.is_empty() => {
                    if calls[index].job.is_some(){children+=1;}
                    running.push(self.run_admitted(index,&calls[index],run,permit));
                }
                Some(index) = ready.next(), if has_room => {
                    running.push(self.run_admitted(index,&calls[index],run,Ok(None)));
                }
                Some((index, result)) = running.next(), if !running.is_empty() => {
                    if calls[index].job.is_some() && calls[index].slots.is_some(){children-=1;}
                    ordered[index] = Some(result);
                }
                else => break,
            }
        }
        results.extend(
            ordered
                .into_iter()
                .map(|result| result.expect("one result per scheduled tool")),
        );
    }

    async fn run_admitted(
        &self,
        index: usize,
        planned: &PlannedCall<'_>,
        run: &RunContext<'_>,
        permit: Admission,
    ) -> (usize, ToolResult) {
        let call = planned.call;
        let job = planned.job.as_ref();
        let output = match (run.skipped(), permit) {
            (Some(skipped), _) | (None, Err(skipped)) => skipped,
            (None, Ok(_)) if job.is_some_and(|t| t.cancel.is_cancelled()) => Ticket::cancelled(),
            (None, Ok(permit)) => self.execute_tool_with_hooks(call, run, permit, job).await,
        };
        if let Some(t) = job {
            t.finish(&output);
        }
        (index, output.into_result(&call.id))
    }
}
