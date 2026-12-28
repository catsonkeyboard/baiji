use crate::{
    Approver, ConfirmationDecision as Reply, ConfirmationGate, ConfirmationRequest, FileChange,
    permissions::{Decision, Scope, TaskPermissions},
};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

struct Script(Mutex<std::collections::VecDeque<Reply>>);
#[async_trait]
impl Approver for Script {
    async fn confirm(&self, _: ConfirmationRequest, _: &CancellationToken) -> Reply {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Reply::Deny("denied".into()))
    }
}

fn gate(replies: Vec<Reply>) -> ConfirmationGate {
    ConfirmationGate::new(
        vec!["bash".into(), "edit".into(), "write".into()],
        Arc::new(Script(Mutex::new(replies.into()))),
    )
    .with_escalation(Arc::new(|_, args| {
        (args["command"] == "danger").then(|| "private reason".into())
    }))
    .with_command_class(|args| (args["command"] == "test").then_some("test"))
}
fn bash(command: &str) -> ConfirmationRequest {
    ConfirmationRequest::new(
        "bash",
        serde_json::json!({"command":command,"justification":"not for history"}),
    )
}
fn change(tool: &str, dir: &str) -> ConfirmationRequest {
    let mut req = ConfirmationRequest::new(tool, serde_json::json!({"path":"visible/sub/file"}));
    req.file_change = Some(Arc::new(FileChange {
        path: "visible/sub/file".into(),
        before: None,
        after: "private contents".into(),
        replacements: None,
    }));
    req.directory = Some(dir.into());
    req
}

#[tokio::test]
async fn automatic_continuation_shares_only_the_selected_task_and_never_approval_for_escalation() {
    let base = gate(vec![Reply::AllowTask, Reply::AllowAll]);
    let token = CancellationToken::new();
    let task = TaskPermissions::default();
    let run = base.for_task(Some(&task));
    assert_eq!(
        run.confirm(bash("ordinary"), &token).await,
        Reply::AllowTask
    );
    drop(run);
    let next = base.for_task(Some(&task));
    assert_eq!(next.confirm(bash("other"), &token).await, Reply::Allow);
    assert_eq!(next.confirm(bash("danger"), &token).await, Reply::Allow);
    assert!(matches!(
        next.confirm(bash("danger"), &token).await,
        Reply::Deny(_)
    ));
    let mut bg = bash("ordinary");
    bg.args["run_in_background"] = true.into();
    assert!(matches!(next.confirm(bg, &token).await, Reply::Deny(_)));
    for other in [
        base.for_run(),
        base.for_task(Some(&TaskPermissions::default())),
        base.for_verification(true),
    ] {
        assert!(matches!(
            other.confirm(bash("ordinary"), &token).await,
            Reply::Deny(_)
        ));
    }
    let log = base.permissions();
    let grants = log.grants();
    assert_eq!(grants.len(), 1);
    let events = log.history();
    assert_eq!(events.iter().filter(|e| e.escalated).count(), 2);
    assert!(
        events
            .iter()
            .any(|e| e.escalated && e.decision == Decision::Once)
    );
    let rendered = format!("{events:?}");
    for secret in ["private reason", "not for history", "ordinary", "danger"] {
        assert!(!rendered.contains(secret));
    }
    drop(next);
    drop(task);
    assert!(
        log.grants().is_empty(),
        "a displayed snapshot cannot keep a grant alive"
    );
}

#[tokio::test]
async fn exact_resolved_parent_and_tool_are_both_required_and_conflict_revokes() {
    let task = TaskPermissions::default();
    let run = gate(vec![Reply::AllowDirectory]).for_task(Some(&task));
    let token = CancellationToken::new();
    assert_eq!(
        run.confirm(change("write", "/real/sub"), &token).await,
        Reply::AllowDirectory
    );
    assert_eq!(
        run.confirm(change("write", "/real/sub"), &token).await,
        Reply::Allow
    );
    for request in [
        change("edit", "/real/sub"),
        change("write", "/real/sub/child"),
        change("write", "/real/sub2"),
        change("write", "/retargeted"),
    ] {
        assert!(matches!(run.confirm(request, &token).await, Reply::Deny(_)));
    }
    assert_eq!(
        run.permissions().grants()[0].scope,
        Scope::Directory("/real/sub".into())
    );
    run.revoke("write");
    assert!(matches!(
        run.confirm(change("write", "/real/sub"), &token).await,
        Reply::Deny(_)
    ));
}

#[tokio::test]
async fn command_scope_and_revoke_by_id_do_not_modify_a_parallel_run() {
    let base = gate(vec![Reply::AllowCommand, Reply::AllowAll]);
    let run = base.for_task(Some(&TaskPermissions::default()));
    let parallel = base.for_run();
    let token = CancellationToken::new();
    assert_eq!(run.confirm(bash("test"), &token).await, Reply::AllowCommand);
    assert_eq!(run.confirm(bash("test"), &token).await, Reply::Allow);
    assert_eq!(
        parallel.confirm(bash("test"), &token).await,
        Reply::AllowAll
    );
    assert!(matches!(
        run.confirm(bash("other"), &token).await,
        Reply::Deny(_)
    ));
    let ledger = base.permissions();
    let grants = ledger.grants();
    assert_eq!(grants.len(), 2);
    assert_eq!(ledger.revoke(Some(grants[0].id)), 1);
    assert_eq!(ledger.revoke(Some(grants[0].id)), 0);
    assert!(matches!(
        run.confirm(bash("test"), &token).await,
        Reply::Deny(_)
    ));
    assert_eq!(parallel.confirm(bash("test"), &token).await, Reply::Allow);
    assert_eq!(ledger.revoke(None), 1);
    assert!(matches!(
        parallel.confirm(bash("test"), &token).await,
        Reply::Deny(_)
    ));
    for _ in 0..105 {
        parallel.confirm(bash("test"), &token).await;
    }
    assert_eq!(ledger.history().len(), 100);
}

#[tokio::test]
async fn cancel_or_escalation_cannot_create_a_grant_even_without_normal_bash_prompts() {
    let token = CancellationToken::new();
    let gate = ConfirmationGate::new(Vec::new(), Arc::new(crate::DenyAllApprover))
        .with_mandatory_escalation(
            "bash",
            Arc::new(|_, args| (args["command"] == "danger").then(|| "always ask".into())),
        );
    assert!(matches!(
        gate.confirm(bash("danger"), &token).await,
        Reply::Deny(_)
    ));
    assert_eq!(gate.confirm(bash("ordinary"), &token).await, Reply::Allow);
    let run = self::gate(vec![Reply::AllowTask]).for_task(Some(&TaskPermissions::default()));
    token.cancel();
    assert!(matches!(
        run.confirm(bash("ordinary"), &token).await,
        Reply::Deny(_)
    ));
    assert!(run.permissions().grants().is_empty());
}
