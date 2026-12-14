//! 连续独立工具可并发，写操作、审批和参数错误按原顺序单独处理。
//! 等待共享配额的任务不占用本轮的执行名额。各工具结果始终按调用顺序交付。
use super::helpers::{CANCELLED_BY_USER, SKIPPED_BY_STEERING, invalid_args_message};
use super::repair::resolve_tool_name;
use super::{AgentRuntime, RunContext};
use crate::{ToolOutput, ToolStatus};
use baiji_ai::{StopReason, ToolCall, ToolResult};
use futures::{StreamExt, stream};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

type Admission = Result<Option<OwnedSemaphorePermit>, ToolOutput>;

struct PlannedCall<'a> {
    call: &'a ToolCall,
    slots: Option<Arc<Semaphore>>,
}

impl RunContext<'_> {
    fn skipped(&self) -> Option<ToolOutput> {
        if self.cancel.is_cancelled() {
            Some(ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled))
        } else if !self.steering.is_empty() {
            Some(ToolOutput::err(SKIPPED_BY_STEERING).with_status(ToolStatus::Skipped))
        } else {
            None
        }
    }

    async fn acquire(&self, (index, slots): (usize, Arc<Semaphore>)) -> (usize, Admission) {
        let permit = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(ToolOutput::err(CANCELLED_BY_USER).with_status(ToolStatus::Cancelled)),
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
        for call in calls {
            let invalid = invalid_args.contains(&call.id);
            let independent = resolve_tool_name(&call.name, &self.tools)
                .ok()
                .filter(|name| !invalid && !run.confirmation.needs(name))
                .and_then(|name| self.tools.get(&name))
                .filter(|tool| tool.parallel());
            if let Some(tool) = independent {
                group.push(PlannedCall {
                    call,
                    slots: tool.parallel_slots(&call.arguments),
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
            } else if invalid {
                run.reject_call(
                    call,
                    invalid_args_message(&call.name, stop, self.max_tokens()),
                )
                .await
            } else {
                self.execute_tool_with_hooks(call, run, None).await
            };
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
            results.extend(
                calls
                    .iter()
                    .map(|item| skipped.clone().into_result(&item.call.id)),
            );
            return;
        }
        if let [single] = calls {
            let permit = match &single.slots {
                Some(slots) => run.acquire((0, slots.clone())).await.1,
                None => Ok(None),
            };
            results.push(self.run_admitted(0, single.call, run, permit).await.1);
            return;
        }
        let mut ready = Vec::new();
        let mut waiting = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            match &call.slots {
                Some(slots) => waiting.push((index, slots.clone())),
                None => ready.push(index),
            }
        }
        // 同一批次只在共享信号量排一个等待者，避免一个会话占满其他会话的队列。
        let mut ready = stream::iter(ready);
        let mut waiting = waiting.into_iter();
        let mut admission = stream::FuturesUnordered::new();
        let mut running = stream::FuturesUnordered::new();
        let mut ordered = vec![None; calls.len()];
        loop {
            if admission.is_empty()
                && let Some(next) = waiting.next()
            {
                admission.push(run.acquire(next));
            }
            let has_room = running.len() < self.policy.parallel_limit;
            tokio::select! {
                biased;
                Some((index, permit)) = admission.next(), if has_room && !admission.is_empty() => {
                    running.push(self.run_admitted(index,calls[index].call,run,permit));
                }
                Some(index) = ready.next(), if has_room => {
                    running.push(self.run_admitted(index,calls[index].call,run,Ok(None)));
                }
                Some((index, result)) = running.next(), if !running.is_empty() => {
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
        call: &ToolCall,
        run: &RunContext<'_>,
        permit: Admission,
    ) -> (usize, ToolResult) {
        let output = match (run.skipped(), permit) {
            (Some(skipped), _) | (None, Err(skipped)) => skipped,
            (None, Ok(permit)) => self.execute_tool_with_hooks(call, run, permit).await,
        };
        (index, output.into_result(&call.id))
    }
}
