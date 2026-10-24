//! 通过协议向桌宠索要审批：登记挂起的问题，等桌宠回答，或在运行被取消时放弃。
//!
//! baiji 的确认门控需要人工裁决时，`serve` 不弹终端对话框，而是往标准输出发一条
//! `approval/request`，再等桌宠用同一个 id 回应。回应由读标准输入的循环交给 [`Approvals::resolve`]。

use super::events::tool_summary;
use super::wire::{self, Outbox};
use async_trait::async_trait;
use baiji_agent::{Approver, ConfirmationDecision, ConfirmationRequest};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// 桌宠拒绝（或回答无法识别、回了 error）时回传给模型的理由
pub const DENIED_BY_PET: &str = "denied by the user in the desktop pet";
/// 等待期间整个运行被取消时回传的理由
pub const RUN_CANCELLED: &str = "the run was cancelled";

/// 挂起的审批：id 是 baiji 自己的编号（从 1 开始递增），进程内唯一
pub struct Approvals {
    next_id: AtomicU64,
    /// id → 等回答的一端；回答 `Some(decision)`，桌宠回了 error 时为 `None`
    pending: Mutex<HashMap<u64, oneshot::Sender<Option<String>>>>,
}

impl Approvals {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        })
    }

    /// 桌宠的回答到了：`Some(decision 字符串)` 或 `None`（桌宠回了 error）。
    ///
    /// 找不到这个 id（已取消、已回答过、编号不认识）返回 false。
    pub fn resolve(&self, id: u64, decision: Option<String>) -> bool {
        let sender = self.pending.lock().unwrap().remove(&id);
        // 等待方已经走掉（接收端被丢弃）时发送会失败，也算没有人在等
        sender.is_some_and(|sender| sender.send(decision).is_ok())
    }

    /// 取新 id 并登记一个等回答的通道；返回的守卫在离开作用域时撤销登记
    fn register(&self) -> (PendingGuard<'_>, oneshot::Receiver<Option<String>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        (
            PendingGuard {
                approvals: self,
                id,
            },
            rx,
        )
    }
}

/// 离开作用域时撤销登记，让迟到的回答找不到这个 id。
///
/// 发送失败、取消、已回答、等待中的 future 被直接丢弃（例如运行任务被 abort），
/// 无论哪条路径都不会在 `pending` 里留下条目；已回答时条目早被 `resolve` 取走，撤销是空操作。
struct PendingGuard<'a> {
    approvals: &'a Approvals,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.approvals.pending.lock().unwrap().remove(&self.id);
    }
}

/// 把确认请求发给桌宠的审批人，每个运行一个
pub struct RemoteApprover {
    run_id: String,
    out: Outbox,
    approvals: Arc<Approvals>,
}

impl RemoteApprover {
    pub fn new(run_id: String, out: Outbox, approvals: Arc<Approvals>) -> Self {
        Self {
            run_id,
            out,
            approvals,
        }
    }
}

#[async_trait]
impl Approver for RemoteApprover {
    async fn confirm(
        &self,
        request: ConfirmationRequest,
        cancel: &CancellationToken,
    ) -> ConfirmationDecision {
        let (pending, reply) = self.approvals.register();
        let id = pending.id;

        let mut params = Map::new();
        params.insert("runId".to_string(), json!(self.run_id));
        params.insert("tool".to_string(), json!(request.tool_name));
        params.insert(
            "summary".to_string(),
            json!(tool_summary(&request.tool_name, &request.args)),
        );
        if let Some(reason) = &request.reason {
            params.insert("reason".to_string(), json!(reason));
        }

        let line = wire::request(id, "approval/request", Value::Object(params));
        if self.out.send(line).is_err() {
            // 标准输出的写线程已经没了，不会有人回答（守卫随返回撤销登记）
            return ConfirmationDecision::Deny(DENIED_BY_PET.to_string());
        }

        tokio::select! {
            // 已经取消的令牌优先，不被同时到达的回答抢走
            biased;
            _ = cancel.cancelled() => ConfirmationDecision::Deny(RUN_CANCELLED.to_string()),
            // 发送端被丢弃（登记被清掉）按没有回答处理，同样拒绝
            answer = reply => decision_from(answer.ok().flatten().as_deref()),
        }
    }
}

/// `"allow"` → Allow，`"allow_all"` → AllowAll，其余（含 `None`）→ Deny
pub fn decision_from(answer: Option<&str>) -> ConfirmationDecision {
    match answer {
        Some("allow") => ConfirmationDecision::Allow,
        Some("allow_all") => ConfirmationDecision::AllowAll,
        _ => ConfirmationDecision::Deny(DENIED_BY_PET.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 挂起的登记条数：用来确认没有泄漏
    fn pending_count(approvals: &Approvals) -> usize {
        approvals.pending.lock().unwrap().len()
    }

    fn bash_request(reason: Option<&str>) -> ConfirmationRequest {
        let mut r = ConfirmationRequest::new("bash", json!({"command": "rm -rf build"}));
        r.reason = reason.map(str::to_string);
        r
    }

    #[tokio::test]
    async fn test_round_trip_sends_the_request_and_returns_allow_all() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        let task = tokio::spawn(async move {
            approver
                .confirm(bash_request(Some("删除目录")), &CancellationToken::new())
                .await
        });
        let line: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(
            line,
            json!({"id": 1, "method": "approval/request",
                "params": {"runId": "r1", "tool": "bash", "summary": "rm -rf build", "reason": "删除目录"}})
        );
        assert!(approvals.resolve(1, Some("allow_all".into())));
        assert_eq!(task.await.unwrap(), ConfirmationDecision::AllowAll);
        assert_eq!(pending_count(&approvals), 0);
    }

    #[tokio::test]
    async fn test_reason_is_omitted_when_absent() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        let task = tokio::spawn(async move {
            approver
                .confirm(bash_request(None), &CancellationToken::new())
                .await
        });
        let line: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        let params = line["params"].as_object().unwrap();
        assert!(!params.contains_key("reason"));
        assert_eq!(params["runId"], "r1");
        assert_eq!(params["tool"], "bash");
        assert_eq!(params["summary"], "rm -rf build");
        assert!(approvals.resolve(1, Some("allow".into())));
        assert_eq!(task.await.unwrap(), ConfirmationDecision::Allow);
        assert_eq!(pending_count(&approvals), 0);
    }

    #[test]
    fn test_unknown_or_error_answers_deny() {
        assert_eq!(decision_from(Some("allow")), ConfirmationDecision::Allow);
        assert_eq!(
            decision_from(Some("allow_all")),
            ConfirmationDecision::AllowAll
        );
        assert_eq!(
            decision_from(Some("maybe")),
            ConfirmationDecision::Deny(DENIED_BY_PET.into())
        );
        assert_eq!(
            decision_from(None),
            ConfirmationDecision::Deny(DENIED_BY_PET.into())
        );
    }

    #[tokio::test]
    async fn test_cancel_while_waiting_denies_and_forgets() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task =
            tokio::spawn(async move { approver.confirm(bash_request(None), &task_cancel).await });
        // 请求已发出，说明 confirm 已登记并在等回答
        rx.recv().await.unwrap();
        assert_eq!(pending_count(&approvals), 1);
        cancel.cancel();
        assert_eq!(
            task.await.unwrap(),
            ConfirmationDecision::Deny(RUN_CANCELLED.into())
        );
        // 登记已撤销：迟到的回答找不到这个 id
        assert_eq!(pending_count(&approvals), 0);
        assert!(!approvals.resolve(1, Some("allow".into())));
    }

    #[tokio::test]
    async fn test_dropped_future_forgets() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        let task = tokio::spawn(async move {
            approver
                .confirm(bash_request(None), &CancellationToken::new())
                .await
        });
        rx.recv().await.unwrap();
        assert_eq!(pending_count(&approvals), 1);
        // 运行任务被直接中止（没有 cancel），等待中的 confirm 随之被丢弃
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(pending_count(&approvals), 0);
        assert!(!approvals.resolve(1, Some("allow".into())));
    }

    #[tokio::test]
    async fn test_closed_outbox_denies_at_once() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        assert_eq!(
            approver
                .confirm(bash_request(None), &CancellationToken::new())
                .await,
            ConfirmationDecision::Deny(DENIED_BY_PET.into())
        );
        // 发送失败时也不留挂起的登记
        assert_eq!(pending_count(&approvals), 0);
        assert!(!approvals.resolve(1, Some("allow".into())));
    }
}
