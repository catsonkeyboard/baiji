//! HITL（human-in-the-loop）确认
//!
//! 高危工具执行前先经 [`Approver`] 审批：
//! - 默认 [`AutoApprover`] 全部放行（无 UI 依赖时保持自动行为）
//! - 交互式实现（如 TUI 的对话框）在 `baiji-tui` 侧提供
//! - [`ConfirmationDecision::AllowAll`] 对本次运行内同名工具持续放行
//! - 可注入两个判定闭包（main.rs 用 baiji-command-risk 实现，agent 不依赖它）：
//!   `auto_approve`（只读 bash 等免弹窗）与 `escalate`（不可逆命令：无视 AllowAll
//!   必弹，并把原因展示给用户）

use crate::permissions::{Access, Decision, Permissions, Scope, TaskPermissions};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// 仅交给本地审批人。文件原文不放入工具参数、事件、调试输出或会话。
pub struct FileChange {
    pub path: String,
    /// None 为新建，Some("") 为覆盖已有空文件。
    pub before: Option<String>,
    pub after: String,
    pub replacements: Option<usize>,
}

impl std::fmt::Debug for FileChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileChange")
            .field("before_bytes", &self.before.as_ref().map(String::len))
            .field("after_bytes", &self.after.len())
            .finish_non_exhaustive()
    }
}

/// 审批后的执行与预览共享同一份快照。拒绝或取消时丢弃未轮询的写入操作。
pub struct PreparedFileChange {
    /// Effective target captured with the exact before-image.
    pub target: PathBuf,
    pub directory: PathBuf,
    pub preview: Arc<FileChange>,
    pub apply: futures::future::BoxFuture<'static, crate::ToolOutput>,
}

/// 一次确认请求
#[derive(Debug, Clone, Default)]
pub struct ConfirmationRequest {
    pub tool_name: String,
    pub args: Value,
    /// 升级原因（不可逆/高危命令为何必须人工确认）；None = 普通确认
    pub reason: Option<String>,
    /// 正在确认的那次工具调用的 id（与 `AgentEvent::ToolStarted` 的 id 相同）。
    /// runtime 确认工具调用时总会填上；其他来源的请求为 None。
    /// `baiji serve` 据此等这次调用的 tool_started 写出之后，才把审批请求发给桌宠
    pub call_id: Option<String>,
    pub file_change: Option<Arc<FileChange>>,
    /// One-based position and total for related edits. Carries no grant.
    pub edit_group: Option<(usize, usize)>,
    /// Offered only for task-bound, ordinary foreground approvals.
    pub task_scope: bool,
    pub directory: Option<PathBuf>,
    pub command_class: Option<&'static str>,
}

impl ConfirmationRequest {
    pub fn new(tool_name: impl Into<String>, args: Value) -> Self {
        Self {
            tool_name: tool_name.into(),
            args,
            reason: None,
            call_id: None,
            ..Default::default()
        }
    }
}

/// 免确认判定：返回 true 时跳过弹窗（如只读 bash 命令）
pub type AutoApproveFn = Arc<dyn Fn(&str, &Value) -> bool + Send + Sync>;
/// 升级判定：返回 Some(原因) 时必须弹窗，且 AllowAll 记忆不生效
pub type EscalateFn = Arc<dyn Fn(&str, &Value) -> Option<String> + Send + Sync>;

/// 确定裁决
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmationDecision {
    /// 允许本次执行
    Allow,
    /// 允许本次，且本次运行内同名工具不再询问
    AllowAll,
    AllowTask,
    AllowDirectory,
    AllowCommand,
    /// 拒绝执行（理由回传给 LLM）
    Deny(String),
}

/// 审批人契约
#[async_trait]
pub trait Approver: Send + Sync {
    /// Only a client that can ask the operator about this exact request.
    fn interactive(&self) -> bool {
        false
    }

    /// 无人值守模式直接裁决，不为被拒绝的请求提前读取文件。
    fn wants_file_preview(&self) -> bool {
        true
    }

    /// `cancel` 触发（用户取消整个运行）时应立即返回 Deny，避免悬挂
    async fn confirm(
        &self,
        request: ConfirmationRequest,
        cancel: &CancellationToken,
    ) -> ConfirmationDecision;
}

/// 自动放行（默认）
pub struct AutoApprover;

#[async_trait]
impl Approver for AutoApprover {
    fn wants_file_preview(&self) -> bool {
        false
    }

    async fn confirm(
        &self,
        _request: ConfirmationRequest,
        _cancel: &CancellationToken,
    ) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }
}

/// 全部拒绝（headless 模式的安全默认：无人值守时高危工具直接拒绝）
pub struct DenyAllApprover;

#[async_trait]
impl Approver for DenyAllApprover {
    fn wants_file_preview(&self) -> bool {
        false
    }

    async fn confirm(
        &self,
        _request: ConfirmationRequest,
        _cancel: &CancellationToken,
    ) -> ConfirmationDecision {
        ConfirmationDecision::Deny(
            "unattended mode: no user to confirm (run with --yes to auto-approve)".to_string(),
        )
    }
}

/// 确认门控：命中名单的工具需要审批；AllowAll 结果在运行期内记忆。
///
/// 判定顺序：escalate 命中 → 必弹（带原因，AllowAll 只算本次）；
/// 否则 auto_approve 命中 → 静默放行；否则已 AllowAll → 静默放行；否则弹窗。
#[derive(Clone)]
pub struct ConfirmationGate {
    required: HashSet<String>,
    pub(crate) verification: bool,
    approver: Arc<dyn Approver>,
    access: Access,
    command_class: Option<fn(&Value) -> Option<&'static str>>,
    auto_approve: Option<AutoApproveFn>,
    escalate: Option<EscalateFn>,
    mandatory: Option<&'static str>,
    individual_actions: Option<fn(&str, &Value) -> usize>,
}

impl Default for ConfirmationGate {
    fn default() -> Self {
        Self::new(Vec::new(), Arc::new(AutoApprover))
    }
}

impl ConfirmationGate {
    /// 复用审批策略，授权集合只属于新运行；并发运行不会互相清空或继承授权。
    pub(crate) fn for_run(&self) -> Self {
        self.for_task(None)
    }

    pub(crate) fn for_task(&self, task: Option<&TaskPermissions>) -> Self {
        Self {
            access: self.access.fresh(task),
            ..self.clone()
        }
    }

    /// Verification gets no model-run grants. Configured project commands
    /// always go through the approver, even with a trusted shell prefix.
    pub(crate) fn for_verification(&self, custom: bool) -> Self {
        let mut gate = self.for_run();
        gate.verification = true;
        gate.required.insert("bash".into());
        if custom {
            gate.auto_approve = None;
        }
        gate
    }

    pub fn new(required: Vec<String>, approver: Arc<dyn Approver>) -> Self {
        Self {
            required: required.into_iter().collect(),
            verification: false,
            approver,
            access: Access::default(),
            command_class: None,
            auto_approve: None,
            escalate: None,
            mandatory: None,
            individual_actions: None,
        }
    }

    pub fn with_individual_actions(mut self, count: fn(&str, &Value) -> usize) -> Self {
        self.individual_actions = Some(count);
        self
    }

    pub fn with_command_class(mut self, classifier: fn(&Value) -> Option<&'static str>) -> Self {
        self.command_class = Some(classifier);
        self
    }

    pub fn permissions(&self) -> Permissions {
        self.access.ledger.clone()
    }

    pub fn required_tools(&self) -> Vec<String> {
        let mut names: Vec<_> = self.required.iter().cloned().collect();
        names.sort();
        names
    }

    /// 注入免确认判定（如只读 bash 命令跳过弹窗）
    pub fn with_auto_approve(mut self, f: AutoApproveFn) -> Self {
        self.auto_approve = Some(f);
        self
    }

    /// 注入升级判定（不可逆命令无视 AllowAll 必弹）
    pub fn with_escalation(mut self, f: EscalateFn) -> Self {
        self.escalate = Some(f);
        self.mandatory = None;
        self
    }

    /// An application can explicitly opt a tool into escalation even if
    /// ordinary calls are outside its configured approval list. The generic
    /// with_escalation API retains its original list-scoped contract.
    pub fn with_mandatory_escalation(mut self, tool: &'static str, f: EscalateFn) -> Self {
        self.escalate = Some(f);
        self.mandatory = Some(tool);
        self
    }

    /// Whether to evaluate this tool's gate after hooks.
    pub fn needs(&self, tool_name: &str) -> bool {
        self.required.contains(tool_name) || self.mandatory == Some(tool_name)
    }

    pub(crate) fn wants_file_preview(&self) -> bool {
        self.approver.wants_file_preview()
    }

    /// 文件预览已失效时，后续尝试必须重新裁决。
    pub(crate) fn revoke(&self, tool_name: &str) {
        self.access.revoke_tool(tool_name);
    }

    /// 不可逆命令优先升级。其余命中名单的工具按只读策略、已授权范围、人工询问依次裁决。
    pub async fn confirm(
        &self,
        mut request: ConfirmationRequest,
        cancel: &CancellationToken,
    ) -> ConfirmationDecision {
        let tool_name = request.tool_name.clone();
        if !self.needs(&tool_name) {
            return ConfirmationDecision::Allow;
        }
        let actions = self
            .individual_actions
            .map_or(0, |count| count(&tool_name, &request.args));
        if actions > 1 || (actions == 1 && !self.approver.interactive()) {
            self.access
                .ledger
                .record(&tool_name, true, Decision::Blocked);
            return ConfirmationDecision::Deny(
                "Git mutation requires one separate interactive approval per action".into(),
            );
        }
        if actions == 1 {
            request.reason = Some("This Git change requires individual approval.".into());
        }
        let escalation = self
            .escalate
            .as_ref()
            .and_then(|f| f(&tool_name, &request.args));
        if escalation.is_some() {
            request.reason = escalation;
        }
        let escalated = request.reason.is_some();
        if !escalated && !self.required.contains(&tool_name) {
            return ConfirmationDecision::Allow;
        }
        let background =
            tool_name == "bash" && request.args["run_in_background"].as_bool().unwrap_or(false);
        request.task_scope =
            self.access.has_task() && !self.verification && !escalated && !background;
        if !request.task_scope
            || !matches!(tool_name.as_str(), "write" | "edit")
            || request.file_change.is_none()
        {
            request.directory = None;
        }
        request.command_class = if request.task_scope && tool_name == "bash" {
            self.command_class.and_then(|f| f(&request.args))
        } else {
            None
        };
        if !escalated
            && (self
                .auto_approve
                .as_ref()
                .is_some_and(|f| f(&tool_name, &request.args))
                || self.access.permits(
                    &tool_name,
                    request.directory.as_deref(),
                    request.command_class,
                    background,
                ))
        {
            return ConfirmationDecision::Allow;
        }
        let task = request.task_scope;
        let directory = request.directory.clone();
        let command = request.command_class;
        let decision = self.approver.confirm(request, cancel).await;
        if cancel.is_cancelled() {
            self.access
                .ledger
                .record(&tool_name, escalated, Decision::Cancelled);
            return ConfirmationDecision::Deny("cancelled".into());
        }
        use ConfirmationDecision::*;
        let scope = match decision {
            Deny(_) => {
                self.access
                    .ledger
                    .record(&tool_name, escalated, Decision::Denied);
                return decision;
            }
            _ if escalated || self.verification => None,
            Allow => None,
            AllowAll => Some(Scope::Run),
            AllowTask if task => Some(Scope::Task),
            AllowDirectory => directory.map(Scope::Directory),
            AllowCommand => command.map(Scope::Command),
            AllowTask => None,
        };
        if let Some(scope) = scope {
            self.access.allow(tool_name, scope);
            decision
        } else {
            self.access
                .ledger
                .record(&tool_name, escalated, Decision::Once);
            Allow
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingApprover {
        calls: AtomicUsize,
        verdict: ConfirmationDecision,
    }

    #[async_trait]
    impl Approver for CountingApprover {
        async fn confirm(
            &self,
            _request: ConfirmationRequest,
            _cancel: &CancellationToken,
        ) -> ConfirmationDecision {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.verdict.clone()
        }
    }

    fn request(name: &str) -> ConfirmationRequest {
        ConfirmationRequest::new(name, serde_json::json!({}))
    }

    fn bash(cmd: &str) -> ConfirmationRequest {
        ConfirmationRequest::new("bash", serde_json::json!({ "command": cmd }))
    }

    /// 记录收到的请求（验证 reason 透传）
    struct RecordingApprover {
        seen: Mutex<Vec<ConfirmationRequest>>,
        verdict: ConfirmationDecision,
    }

    #[async_trait]
    impl Approver for RecordingApprover {
        async fn confirm(
            &self,
            request: ConfirmationRequest,
            _cancel: &CancellationToken,
        ) -> ConfirmationDecision {
            self.seen.lock().unwrap().push(request);
            self.verdict.clone()
        }
    }

    fn command_of(args: &Value) -> &str {
        args["command"].as_str().unwrap_or("")
    }

    #[tokio::test]
    async fn test_auto_approve_skips_prompt() {
        let approver = Arc::new(RecordingApprover {
            seen: Mutex::new(Vec::new()),
            verdict: ConfirmationDecision::Deny("no".into()),
        });
        let gate = ConfirmationGate::new(vec!["bash".into()], approver.clone()).with_auto_approve(
            Arc::new(|tool, args| tool == "bash" && command_of(args) == "ls"),
        );
        let cancel = CancellationToken::new();
        assert_eq!(
            gate.confirm(bash("ls"), &cancel).await,
            ConfirmationDecision::Allow
        );
        assert!(matches!(
            gate.confirm(bash("make"), &cancel).await,
            ConfirmationDecision::Deny(_)
        ));
        assert_eq!(
            approver.seen.lock().unwrap().len(),
            1,
            "only `make` prompted"
        );
    }

    #[tokio::test]
    async fn test_escalation_bypasses_allow_all_and_carries_reason() {
        let approver = Arc::new(RecordingApprover {
            seen: Mutex::new(Vec::new()),
            verdict: ConfirmationDecision::AllowAll,
        });
        let gate = ConfirmationGate::new(vec!["bash".into()], approver.clone())
            .with_auto_approve(Arc::new(|_, _| true))
            .with_escalation(Arc::new(|_, args| {
                command_of(args)
                    .contains("reset --hard")
                    .then(|| "discards uncommitted changes".to_string())
            }));
        let cancel = CancellationToken::new();

        // 升级命令：即使 auto_approve 也要弹窗；AllowAll 只算本次
        assert_eq!(
            gate.confirm(bash("git reset --hard"), &cancel).await,
            ConfirmationDecision::Allow
        );
        assert_eq!(
            gate.confirm(bash("git reset --hard"), &cancel).await,
            ConfirmationDecision::Allow
        );
        {
            let seen = approver.seen.lock().unwrap();
            assert_eq!(seen.len(), 2, "escalated commands prompt every time");
            assert_eq!(
                seen[0].reason.as_deref(),
                Some("discards uncommitted changes")
            );
        }
        // 普通命令走 auto_approve，不弹窗
        assert_eq!(
            gate.confirm(bash("ls"), &cancel).await,
            ConfirmationDecision::Allow
        );
        assert_eq!(approver.seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn test_escalation_only_applies_to_required_tools() {
        let approver = Arc::new(CountingApprover {
            calls: AtomicUsize::new(0),
            verdict: ConfirmationDecision::Deny("no".into()),
        });
        // bash 不在名单内：用户关闭了 HITL，升级判定也不弹窗（反思门在 hook 层兜底）
        let gate = ConfirmationGate::new(vec!["write".into()], approver.clone())
            .with_escalation(Arc::new(|_, _| Some("risky".into())));
        assert_eq!(
            gate.confirm(bash("git reset --hard"), &CancellationToken::new())
                .await,
            ConfirmationDecision::Allow
        );
        assert_eq!(approver.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_gate_default_allows_everything() {
        let gate = ConfirmationGate::default();
        assert!(!gate.needs("bash"));
        assert_eq!(
            gate.confirm(request("bash"), &CancellationToken::new())
                .await,
            ConfirmationDecision::Allow
        );
    }

    #[tokio::test]
    async fn test_gate_deny_stops_tool() {
        let approver = Arc::new(CountingApprover {
            calls: AtomicUsize::new(0),
            verdict: ConfirmationDecision::Deny("too risky".to_string()),
        });
        let gate = ConfirmationGate::new(vec!["bash".to_string()], approver.clone());

        assert!(gate.needs("bash"));
        assert_eq!(
            gate.confirm(request("bash"), &CancellationToken::new())
                .await,
            ConfirmationDecision::Deny("too risky".to_string())
        );
        assert!(!gate.needs("read"));
        assert_eq!(approver.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_deny_all_approver() {
        let approver = DenyAllApprover;
        let decision = approver
            .confirm(request("bash"), &CancellationToken::new())
            .await;
        match decision {
            ConfirmationDecision::Deny(reason) => assert!(reason.contains("--yes")),
            other => panic!("expected deny, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_allow_all_remembers_for_run() {
        let approver = Arc::new(CountingApprover {
            calls: AtomicUsize::new(0),
            verdict: ConfirmationDecision::AllowAll,
        });
        let gate = ConfirmationGate::new(vec!["bash".to_string()], approver.clone());

        // 第一次询问 → AllowAll
        assert_eq!(
            gate.confirm(request("bash"), &CancellationToken::new())
                .await,
            ConfirmationDecision::AllowAll
        );
        // 后续同名工具静默放行
        assert_eq!(
            gate.confirm(request("bash"), &CancellationToken::new())
                .await,
            ConfirmationDecision::Allow
        );
        assert_eq!(approver.calls.load(Ordering::SeqCst), 1, "no re-prompt");
    }
}
