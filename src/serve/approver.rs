//! 通过协议向桌宠索要审批：登记挂起的问题，等桌宠回答，或在运行被取消时放弃。
//!
//! baiji 的确认门控需要人工裁决时，`serve` 不弹终端对话框，而是往标准输出发一条
//! `approval/request`，再等桌宠用同一个 id 回应。回应由读标准输入的循环交给 [`Approvals::resolve`]。
//!
//! 交给 harness 的是 [`OrderedApprover`]：它先等这次调用的 `tool_started` 写出，再交给
//! [`RemoteApprover`] 发请求，所以桌宠总是先看到 `tool_started`，再看到 `approval/request`。

use super::events::tool_summary;
use super::wire::{self, Outbox};
use async_trait::async_trait;
use baiji_agent::{Approver, ConfirmationDecision, ConfirmationRequest};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::warn;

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
    desktop: bool,
    verifying: Arc<std::sync::atomic::AtomicBool>,
}

impl RemoteApprover {
    pub fn new(run_id: String, out: Outbox, approvals: Arc<Approvals>) -> Self {
        Self {
            run_id,
            out,
            approvals,
            desktop: false,
            verifying: Default::default(),
        }
    }
}

#[async_trait]
impl Approver for RemoteApprover {
    fn interactive(&self) -> bool {
        true
    }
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
        let verification = self.verifying.load(Ordering::Acquire);
        if verification {
            let Some(command) = request.args["command"].as_str() else {
                return ConfirmationDecision::Deny(DENIED_BY_PET.into());
            };
            // The pet may put the summary into an OS timeout notification.
            // Keep the full command inside the one-off approval card instead.
            params.insert("summary".into(), json!("项目验证命令"));
            let reason = request.reason.as_deref().unwrap_or("仅允许本次执行");
            params.insert("reason".into(), json!(format!("{reason}\n{command}")));
        }
        if let Some(change) = &request.file_change {
            if self.desktop {
                let summary = if let Some((index, total)) = request.edit_group {
                    params.insert("editGroup".into(), json!({"index":index,"total":total}));
                    format!(
                        "文件 {index}/{total} · 全部审批通过后写入 · {}",
                        change.path
                    )
                } else {
                    change.path.clone()
                };
                params.insert("summary".into(), json!(summary));
            }
            // 桌面协议只提供改动类型与规模。文件原文留在本地，既有 summary 和审批回复兼容。
            let kind = match (&change.before, change.replacements) {
                (None, _) => "create",
                (Some(_), None) => "overwrite",
                (Some(_), Some(_)) => "edit",
            };
            params.insert(
                "fileChange".into(),
                json!({
                    "kind": kind, "beforeBytes": change.before.as_ref().map(String::len),
                    "afterBytes": change.after.len(), "replacements": change.replacements,
                }),
            );
        }

        let line = wire::request(id, "approval/request", Value::Object(params));
        if self.out.send(line.into()).is_err() {
            // 标准输出的写线程已经没了，不会有人回答（守卫随返回撤销登记）
            return ConfirmationDecision::Deny(DENIED_BY_PET.to_string());
        }

        tokio::select! {
            // 已经取消的令牌优先，不被同时到达的回答抢走
            biased;
            _ = cancel.cancelled() => ConfirmationDecision::Deny(RUN_CANCELLED.to_string()),
            // 发送端被丢弃（登记被清掉）按没有回答处理，同样拒绝
            answer = reply => match decision_from(answer.ok().flatten().as_deref()) {
                ConfirmationDecision::AllowAll if verification => ConfirmationDecision::Allow,
                decision => decision,
            },
        }
    }
}

/// 一次运行里 `tool_started` 已经写往输出、还没被审批取走的调用 id。
///
/// runtime 先把 `ToolStarted` 交给 harness，再问确认门控；但 harness 经自己的转发任务把事件
/// 交给 serve，审批请求却是门控直接发的，不等一下就可能抢在 `tool_started` 前面
#[derive(Default)]
pub struct StartedCalls {
    ids: Mutex<HashSet<String>>,
    changed: Notify,
}

impl StartedCalls {
    /// 这次调用的 `tool_started` 已经交给 outbox（转发方发出那一行之后调用）
    pub fn started(&self, call_id: &str) {
        self.ids.lock().unwrap().insert(call_id.to_string());
        self.changed.notify_waiters();
    }

    /// 这次调用的 `tool_finished` 已经发出：同一个 id 以后再出现，要重新等它的 `tool_started`
    pub fn finished(&self, call_id: &str) {
        self.ids.lock().unwrap().remove(call_id);
    }

    /// 等到这次调用的 `tool_started` 写出并取走登记；超过 `limit` 返回 false
    async fn wait(&self, call_id: &str, limit: Duration) -> bool {
        let written = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                // 先登记等待再查表：查表之后、开始等之前写进来的，也会把这里叫醒
                changed.as_mut().enable();
                if self.ids.lock().unwrap().remove(call_id) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(limit, written).await.is_ok()
    }
}

/// 交给 harness 的审批人：请求带着调用 id 时，先等这次调用的 `tool_started` 写出，
/// 再交给 [`RemoteApprover`]。等待期间运行被取消就直接拒绝；等满 `limit` 还没等到
/// （少了一条事件）就照样发出，运行不会因此卡住
pub struct OrderedApprover {
    inner: RemoteApprover,
    started: Arc<StartedCalls>,
    limit: Duration,
}

impl OrderedApprover {
    pub fn with_desktop(
        mut self,
        enabled: bool,
        verifying: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.inner.desktop = enabled;
        self.inner.verifying = verifying;
        self
    }

    pub fn new(inner: RemoteApprover, started: Arc<StartedCalls>, limit: Duration) -> Self {
        Self {
            inner,
            started,
            limit,
        }
    }
}

#[async_trait]
impl Approver for OrderedApprover {
    fn interactive(&self) -> bool {
        self.inner.interactive()
    }
    async fn confirm(
        &self,
        request: ConfirmationRequest,
        cancel: &CancellationToken,
    ) -> ConfirmationDecision {
        if !self.inner.verifying.load(Ordering::Acquire)
            && let Some(call_id) = request.call_id.as_deref()
        {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return ConfirmationDecision::Deny(RUN_CANCELLED.to_string());
                }
                written = self.started.wait(call_id, self.limit) => {
                    if !written {
                        warn!(
                            "tool_started for call {call_id} was not written within {:?}; \
                             sending the approval request anyway",
                            self.limit
                        );
                    }
                }
            }
        }
        self.inner.confirm(request, cancel).await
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
    async fn file_approval_reports_kind_and_size_without_sending_file_contents() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let approver = RemoteApprover::new("r1".into(), tx, approvals.clone());
        let mut req =
            ConfirmationRequest::new("write", json!({"path":"test.txt","content":"private-new"}));
        req.file_change = Some(Arc::new(baiji_agent::FileChange {
            path: "test.txt".into(),
            before: Some("private-old".into()),
            after: "private-new".into(),
            replacements: None,
        }));
        let task =
            tokio::spawn(async move { approver.confirm(req, &CancellationToken::new()).await });
        let raw = rx.recv().await.unwrap().text;
        assert!(!raw.contains("private-"));
        let message: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(message["params"]["summary"], "test.txt");
        assert_eq!(
            message["params"]["fileChange"],
            json!({
                "kind":"overwrite","beforeBytes":11,"afterBytes":11,"replacements":null
            })
        );
        assert!(approvals.resolve(message["id"].as_u64().unwrap(), Some("allow".into())));
        assert_eq!(task.await.unwrap(), ConfirmationDecision::Allow);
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
        let line: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap().text).unwrap();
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
        let line: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap().text).unwrap();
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

    /// 等待中的 OrderedApprover：调用 id 为 c1，等待上限由测试给出
    fn ordered(
        limit: Duration,
    ) -> (
        Arc<OrderedApprover>,
        Arc<StartedCalls>,
        Arc<Approvals>,
        tokio::sync::mpsc::UnboundedReceiver<wire::OutputLine>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Approvals::new();
        let started = Arc::new(StartedCalls::default());
        let approver = Arc::new(OrderedApprover::new(
            RemoteApprover::new("r1".into(), tx, approvals.clone()),
            started.clone(),
            limit,
        ));
        (approver, started, approvals, rx)
    }

    fn c1_request() -> ConfirmationRequest {
        ConfirmationRequest {
            call_id: Some("c1".into()),
            ..bash_request(None)
        }
    }

    #[tokio::test]
    async fn test_ordered_approver_waits_for_the_tool_started() {
        let (approver, started, approvals, mut rx) = ordered(Duration::from_secs(30));
        let task = tokio::spawn({
            let approver = approver.clone();
            async move {
                approver
                    .confirm(c1_request(), &CancellationToken::new())
                    .await
            }
        });
        // tool_started 还没写出：审批请求不发
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(rx.try_recv().is_err());
        // 写出之后才发，并且登记被取走（同一个 id 再来要重新等）
        started.started("c1");
        let line: Value = serde_json::from_str(&rx.recv().await.unwrap().text).unwrap();
        assert_eq!(line["method"], "approval/request");
        assert!(approvals.resolve(1, Some("allow".into())));
        assert_eq!(task.await.unwrap(), ConfirmationDecision::Allow);
        assert!(!started.ids.lock().unwrap().contains("c1"));
    }

    #[tokio::test]
    async fn test_ordered_approver_without_call_id_does_not_wait() {
        let (approver, _started, approvals, mut rx) = ordered(Duration::from_secs(30));
        let task = tokio::spawn(async move {
            approver
                .confirm(bash_request(None), &CancellationToken::new())
                .await
        });
        let line = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a request without call_id is sent at once")
            .unwrap();
        assert!(line.text.contains("approval/request"));
        assert!(approvals.resolve(1, Some("deny".into())));
        assert_eq!(
            task.await.unwrap(),
            ConfirmationDecision::Deny(DENIED_BY_PET.into())
        );
    }

    #[tokio::test]
    async fn test_ordered_approver_sends_anyway_after_the_limit() {
        // tool_started 永远不来：等满上限后照样发出，运行不会卡住
        let (approver, _started, approvals, mut rx) = ordered(Duration::from_millis(50));
        let task = tokio::spawn(async move {
            approver
                .confirm(c1_request(), &CancellationToken::new())
                .await
        });
        let line = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the request is sent after the limit")
            .unwrap();
        assert!(line.text.contains("approval/request"));
        assert!(approvals.resolve(1, Some("allow".into())));
        assert_eq!(task.await.unwrap(), ConfirmationDecision::Allow);
    }

    #[tokio::test]
    async fn test_ordered_approver_cancel_while_waiting_denies() {
        let (approver, _started, approvals, mut rx) = ordered(Duration::from_secs(30));
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { approver.confirm(c1_request(), &cancel).await }
        });
        tokio::task::yield_now().await;
        cancel.cancel();
        assert_eq!(
            task.await.unwrap(),
            ConfirmationDecision::Deny(RUN_CANCELLED.into())
        );
        // 没有发出请求，也没有留下挂起的登记
        assert!(rx.try_recv().is_err());
        assert_eq!(pending_count(&approvals), 0);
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
