//! Task state is appended to the same revision-checked stream as the dialogue.
//! No credentials, tool grants, file snapshots or command output are stored here.
use crate::{AgentHarness, Record, SpecPhase, TodoItem, TodoStatus, Workflow};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Idle,
    Pending,
    Running,
    Paused,
    Cancelled,
    Verifying,
    AwaitingApproval,
    Blocked,
    Interrupted,
    Failed,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskBlock {
    Denied,
    Policy,
    Hook,
    TurnLimit,
    TokenLimit,
    RepeatedTools,
    NoProgress,
    RunError,
    ModelTimeout,
    InvalidDraft,
    SpecChanged,
    OutputChanged,
    MissingTodo,
    UnresolvedEdits,
    Verification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Checking,
    Passed,
    Unverified,
    Failed,
    Blocked,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Environment,
    Build,
    Test,
    Lint,
    Timeout,
    Policy,
    Interrupted,
    Configuration,
    Behavior,
    Runtime,
    Command,
}

impl FailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Build => "build",
            Self::Test => "test",
            Self::Lint => "lint",
            Self::Timeout => "timeout",
            Self::Policy => "policy",
            Self::Interrupted => "interrupted",
            Self::Configuration => "configuration",
            Self::Behavior => "behavior",
            Self::Runtime => "runtime",
            Self::Command => "command",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationSummary {
    pub status: VerificationStatus,
    pub passed: usize,
    pub planned: usize,
    #[serde(default)]
    pub behavior_planned: usize,
    #[serde(default)]
    pub behavior_passed: usize,
    #[serde(default)]
    pub cases_planned: usize,
    #[serde(default)]
    pub cases_passed: usize,
    pub files: usize,
    pub lines: Option<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureKind>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskProgress {
    pub status: TaskStatus,
    pub turns: u32,
    pub tokens: u64,
    pub estimated: bool,
    pub stagnant_runs: u32,
    pub unresolved_edits: usize,
    pub open_questions: usize,
    pub blocker: Option<TaskBlock>,
    pub goal: Option<String>,
    pub spec: Option<String>,
    pub phase: Option<SpecPhase>,
    pub experts: bool,
    pub done: usize,
    pub total: usize,
    /// Stable Todo ID, even when the approved task list is a subset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_id: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::delivery::Progress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_parent_id: Option<usize>,
    pub next: Option<String>,
    pub next_note: Option<String>,
    pub verification: Option<VerificationSummary>,
    pub paused: bool,
    pub can_continue: bool,
}

impl TaskProgress {
    /// A file may be present after interruption without being reviewable.
    /// Derive the next action from the current draft, never from a stale digest.
    pub(crate) fn assess_draft(&mut self, review: Result<crate::design::Review>, staged: bool) {
        let ready = review
            .as_ref()
            .is_ok_and(|r| !staged || !r.stages.is_empty());
        self.open_questions = crate::design::question_count(review);
        if ready || self.open_questions > 0 {
            self.can_continue = false;
            if matches!(
                self.status,
                TaskStatus::Pending | TaskStatus::Interrupted | TaskStatus::Failed
            ) && self.unresolved_edits == 0
            {
                self.status = TaskStatus::AwaitingApproval;
            }
        } else if matches!(
            self.status,
            TaskStatus::AwaitingApproval | TaskStatus::Pending
        ) {
            self.status = TaskStatus::Blocked;
            self.blocker = Some(TaskBlock::InvalidDraft);
            self.can_continue = true;
        }
    }

    /// Evidence-based outcome, separate from the transport's completion.
    /// Deliberately derived at read time so replay and live overlays agree.
    pub fn assessment(&self) -> (&'static str, &'static str) {
        use TaskBlock as B;
        use TaskStatus as S;
        use VerificationStatus as V;
        match self.status {
            S::Cancelled => ("cancelled", "none"),
            S::Running | S::Verifying => ("in_progress", "wait"),
            S::AwaitingApproval if self.open_questions > 0 => {
                ("awaiting_approval", "answer_questions")
            }
            S::AwaitingApproval => ("awaiting_approval", "review"),
            _ if matches!(self.blocker, Some(B::MissingTodo | B::SpecChanged)) => {
                ("blocked", "review_spec")
            }
            _ if matches!(self.blocker, Some(B::Denied | B::Policy | B::Hook)) => {
                ("blocked", "review_permissions")
            }
            _ if self.blocker == Some(B::OutputChanged) => ("blocked", "inspect_edits"),
            _ if self.unresolved_edits > 0 => ("incomplete", "inspect_edits"),
            _ if self.blocker == Some(B::InvalidDraft) => ("incomplete", "repair_draft"),
            _ if self.blocker == Some(B::Verification) => ("incomplete", "verify"),
            _ if matches!(self.blocker, Some(B::RepeatedTools | B::NoProgress)) => {
                ("blocked", "replan")
            }
            _ if matches!(self.blocker, Some(B::TokenLimit | B::TurnLimit)) => {
                ("blocked", "review_budget")
            }
            S::Failed | S::Interrupted | S::Paused => ("incomplete", "inspect_checkpoint"),
            S::Blocked => ("blocked", "review"),
            S::Pending => ("incomplete", "continue"),
            S::Completed
                if self.done == self.total
                    && self.delivery.as_ref().is_none_or(|d| {
                        d.completed == d.total && d.planned_files == d.reviewed_files
                    })
                    && self.verification.as_ref().is_some_and(|v| {
                        v.status == V::Passed
                            && v.planned > 0
                            && v.passed == v.planned
                            && v.cases_planned == v.cases_passed
                            && v.behavior_passed == v.behavior_planned
                            && v.behavior_planned <= v.planned
                    }) =>
            {
                ("verified", "none")
            }
            S::Completed => ("unverified", "verify"),
            S::Idle => ("idle", "none"),
        }
    }
}

impl Workflow {
    pub fn verification_history(&self) -> &[VerificationSummary] {
        if self.verification_history.is_empty() {
            self.verification.as_slice()
        } else {
            &self.verification_history
        }
    }

    /// A new task cannot inherit another task's result. Older logs only
    /// stored the latest check, so retain that entry before replacing it.
    pub(crate) fn retire_verification(&mut self) {
        if let Some(previous) = self.verification.take()
            && self.verification_history.is_empty()
            && previous.status != VerificationStatus::Checking
        {
            self.verification_history.push(previous);
        }
    }

    fn remember_check(&mut self, result: VerificationSummary) {
        self.verification_history.push(result);
        let trim = self.verification_history.len().saturating_sub(12);
        self.verification_history.drain(..trim);
    }

    pub(crate) fn record(&self) -> Record {
        let mut state = Box::new(self.clone());
        if state
            .verification
            .as_ref()
            .is_some_and(|v| v.status == VerificationStatus::Checking)
        {
            state.status = TaskStatus::Verifying;
        }
        Record::Task { state }
    }

    pub(crate) fn on_replay(&mut self, todos: &[TodoItem]) {
        if self.status == TaskStatus::Verifying {
            self.blocker = Some(TaskBlock::Verification);
        }
        if matches!(self.status, TaskStatus::Running | TaskStatus::Verifying) {
            self.status = TaskStatus::Interrupted;
        }
        if let Some(check) = self.verification.as_mut()
            && check.status == VerificationStatus::Checking
        {
            check.status = VerificationStatus::Interrupted;
            let interrupted = check.clone();
            self.remember_check(interrupted);
        }
        // Historical goals and specifications remain inspectable without
        // becoming instructions for the user's next ordinary message.
        self.paused = matches!(self.status, TaskStatus::Paused | TaskStatus::Cancelled)
            || self.spec.is_some()
            || self.goal.is_some()
            || todos.iter().any(|t| t.status != TodoStatus::Done);
    }

    pub(crate) fn tracks_todo(&self, id: usize) -> bool {
        match self.spec.as_ref().map(|s| s.phase) {
            None => true,
            Some(SpecPhase::Draft) => false,
            Some(SpecPhase::Implement) => self.spec_tasks.contains(&id),
        }
    }

    pub(crate) fn next_open<'a>(&self, todos: &'a [TodoItem]) -> Option<&'a TodoItem> {
        let stage = self
            .spec
            .as_ref()
            .and_then(|s| s.delivery.as_ref())
            .map(|d| d.active_ids(todos));
        let waiting = todos
            .iter()
            .filter(|t| t.status != TodoStatus::Done)
            .filter_map(|t| t.parent_id)
            .collect::<std::collections::HashSet<_>>();
        todos
            .iter()
            .filter(|t| {
                self.tracks_todo(t.id)
                    && stage.is_none_or(|ids| ids.contains(&t.id))
                    && t.status != TodoStatus::Done
                    && !waiting.contains(&t.id)
            })
            .min_by_key(|t| t.status != TodoStatus::InProgress)
    }

    pub(crate) fn progress(&self, todos: &[TodoItem]) -> Option<TaskProgress> {
        let phase = self.spec.as_ref().map(|s| s.phase);
        let tracked = todos.iter().filter(|item| self.tracks_todo(item.id));
        let total = tracked.clone().count();
        let done = tracked.filter(|t| t.status == TodoStatus::Done).count();
        let next = self.next_open(todos);
        let mut status = self.status;
        let mut blocker = self.blocker;
        if status != TaskStatus::Cancelled
            && phase == Some(SpecPhase::Implement)
            && total != self.spec_tasks.len()
        {
            status = TaskStatus::Blocked;
            blocker = Some(TaskBlock::MissingTodo);
        } else if done < total && matches!(status, TaskStatus::Idle | TaskStatus::Completed) {
            status = TaskStatus::Pending;
        }
        let verification = self.verification.clone();
        let can_continue = matches!(
            status,
            TaskStatus::Pending
                | TaskStatus::Paused
                | TaskStatus::Interrupted
                | TaskStatus::Failed
                | TaskStatus::Blocked
        ) && !matches!(
            blocker,
            Some(TaskBlock::MissingTodo | TaskBlock::SpecChanged)
        );
        if self.goal.is_none()
            && phase.is_none()
            && !self.experts
            && total == 0
            && verification.is_none()
            && self.turns == 0
            && matches!(status, TaskStatus::Idle | TaskStatus::Completed)
        {
            return None;
        }
        Some(TaskProgress {
            status,
            turns: self.turns,
            tokens: self.tokens,
            estimated: self.estimated,
            stagnant_runs: self.stagnant_runs,
            unresolved_edits: self.unresolved_edits.len(),
            open_questions: 0,
            blocker,
            goal: self.goal.clone(),
            spec: self.spec.as_ref().map(|s| s.slug.clone()),
            phase,
            experts: self.experts,
            done,
            total,
            next_id: next.map(|t| t.id),
            delivery: self
                .spec
                .as_ref()
                .and_then(|s| s.delivery.as_ref())
                .map(|d| d.progress(todos)),
            next_parent_id: next.and_then(|t| t.parent_id),
            next: next.map(|t| t.content.clone()),
            next_note: next.and_then(|t| t.note.clone()),
            verification,
            paused: self.paused
                && !matches!(
                    status,
                    TaskStatus::Idle | TaskStatus::Completed | TaskStatus::Cancelled
                ),
            can_continue,
        })
    }
}

/// A check owns one session revision from its first marker through its
/// final report. Other processes can inspect it, but cannot take it over.
pub struct VerificationLease<'a> {
    harness: &'a mut AgentHarness,
    _lock: crate::persist::SessionLock,
}

impl std::ops::Deref for VerificationLease<'_> {
    type Target = AgentHarness;
    fn deref(&self) -> &Self::Target {
        self.harness
    }
}

impl VerificationLease<'_> {
    pub fn save_verification(&mut self, result: VerificationSummary) -> Result<()> {
        self.harness.save_verification_locked(result)
    }
}

impl AgentHarness {
    pub fn verification_lease(&mut self) -> Result<VerificationLease<'_>> {
        self.ensure_writable()?;
        let lock = self
            .store
            .lock(&self.session.meta.id, Some(self.log_revision))?;
        Ok(VerificationLease {
            harness: self,
            _lock: lock,
        })
    }

    pub(crate) fn restore_workflow(&mut self, mut state: Workflow) {
        state.on_replay(&self.session.todos);
        self.workflow = state;
        if let Some(todos) = &self.todos {
            todos.restore(self.session.todos.clone(), self.workflow.last_todo_id);
        }
        self.rebind_spec();
    }

    /// Do not let a normal model answer hide a denied tool or restart
    /// paused work through the automatic continuation queue.
    pub fn may_auto_continue(&self) -> bool {
        !self.workflow.paused
            && !matches!(
                self.workflow.status,
                TaskStatus::Blocked
                    | TaskStatus::Paused
                    | TaskStatus::Cancelled
                    | TaskStatus::Interrupted
                    | TaskStatus::Failed
                    | TaskStatus::AwaitingApproval
            )
    }

    pub fn record_turn_limit(&mut self) -> Result<()> {
        if !self.may_auto_continue() || !self.has_continuation_work() {
            return Ok(());
        }
        let mut next = self.workflow.clone();
        next.status = TaskStatus::Blocked;
        next.paused = true;
        next.blocker = Some(TaskBlock::TurnLimit);
        self.save_workflow(next, None)
    }

    pub fn task_progress(&self) -> Option<TaskProgress> {
        let mut info = self.workflow.progress(&self.todos_snapshot())?;
        if info.status == TaskStatus::Cancelled {
            return Some(info);
        }
        if info.phase == Some(SpecPhase::Draft)
            && self
                .spec_active()
                .is_some_and(|spec| spec.path.as_os_str().is_empty())
        {
            info.status = TaskStatus::Blocked;
            info.blocker = Some(TaskBlock::SpecChanged);
            info.can_continue = false;
        } else if let Some(spec) = self.spec_active().filter(|s| s.phase == SpecPhase::Draft) {
            if spec.structured {
                info.assess_draft(
                    self.spec_content()
                        .and_then(|text| crate::design::parse(&text, true).map(|d| d.review)),
                    spec.staged,
                );
            } else if self.spec_content().is_ok() {
                info.can_continue = false;
                if info.status == TaskStatus::Pending {
                    info.status = TaskStatus::AwaitingApproval;
                }
            }
        }
        if info.phase == Some(SpecPhase::Implement) && self.checked_spec().is_err() {
            info.status = TaskStatus::Blocked;
            info.blocker = Some(TaskBlock::SpecChanged);
            info.can_continue = false;
        }
        if info.delivery.is_some() && info.blocker.is_none() && self.delivery_files(false).is_err()
        {
            info.status = TaskStatus::Blocked;
            info.blocker = Some(TaskBlock::OutputChanged);
            info.can_continue = false;
        }
        Some(info)
    }

    /// A state change is visible only after the log append and sync succeed.
    pub(crate) fn save_workflow(
        &mut self,
        next: Workflow,
        todos: Option<Vec<TodoItem>>,
    ) -> Result<()> {
        self.ensure_writable()?;
        let id = &self.session.meta.id;
        let _lock = self.store.lock(id, Some(self.log_revision))?;
        self.save_workflow_locked(next, todos)
    }

    fn save_workflow_locked(&mut self, next: Workflow, todos: Option<Vec<TodoItem>>) -> Result<()> {
        self.ensure_writable()?;
        let id = &self.session.meta.id;
        anyhow::ensure!(
            self.store.revision(id)? == self.log_revision,
            crate::persist::SessionConflict::Changed
        );
        let dirty = self
            .todos
            .as_ref()
            .filter(|store| todos.is_none() && store.take_dirty());
        let todos = todos.or_else(|| dirty.map(|store| store.items()));
        let mut batch = Vec::with_capacity(2);
        if let Some(items) = &todos {
            // Keep legacy Todo readers working. A torn approval can leave a
            // draft with merged items, never implementation without its tasks.
            batch.push(Record::Todo {
                items: items.clone(),
            });
        }
        batch.push(next.record());
        let result = self
            .store
            .append_batch(id, &batch)
            .and_then(|_| self.store.revision(id));
        self.log_revision = result.inspect_err(|_| {
            self.requires_resume = true;
            if let Some(store) = dirty {
                store.mark_dirty();
            }
        })?;
        self.workflow = next;
        if let Some(items) = todos {
            self.session.todos = items;
            if let Some(store) = &self.todos {
                store.restore(self.session.todos.clone(), self.workflow.last_todo_id);
            }
        }
        Ok(())
    }

    /// Built-in undo, redo and branch switching can change the checked files
    /// without a model run. Keep the audit history, retire the current result.
    pub fn invalidate_verification(&mut self) -> Result<()> {
        if self.workflow.verification.is_none() {
            return Ok(());
        }
        let mut next = self.workflow.clone();
        next.retire_verification();
        self.save_workflow(next, None)
    }

    pub fn save_verification(&mut self, result: VerificationSummary) -> Result<()> {
        self.verification_lease()?.save_verification(result)
    }

    fn save_verification_locked(&mut self, result: VerificationSummary) -> Result<()> {
        let mut next = self.workflow.clone();
        next.retire_verification();
        if matches!(next.status, TaskStatus::Paused | TaskStatus::Interrupted)
            && next.blocker == Some(TaskBlock::Verification)
            && result.status != VerificationStatus::Checking
        {
            next.status = match result.status {
                VerificationStatus::Passed => TaskStatus::Completed,
                VerificationStatus::Interrupted => TaskStatus::Interrupted,
                _ => TaskStatus::Blocked,
            };
            // Resume only the checks. Historical goals, specs and pending
            // todos must stay dormant until explicitly continued.
            next.paused = next.goal.is_some()
                || next.spec.is_some()
                || self
                    .todos_snapshot()
                    .iter()
                    .any(|item| item.status != TodoStatus::Done);
        }
        if matches!(
            result.status,
            VerificationStatus::Failed | VerificationStatus::Blocked
        ) && !next.paused
            && next.status == TaskStatus::Completed
        {
            next.status = TaskStatus::Blocked;
            next.blocker = Some(TaskBlock::Verification);
        } else if result.status == VerificationStatus::Passed
            && next.blocker == Some(TaskBlock::Verification)
        {
            next.blocker = None;
            next.status = TaskStatus::Completed;
        }
        if result.status != VerificationStatus::Checking {
            next.remember_check(result.clone());
        }
        next.verification = Some(result);
        self.save_workflow_locked(next, None)
    }

    /// Activation is explicit. It never invokes a tool or replays an old call.
    pub fn continue_task(&mut self) -> Result<&'static str> {
        self.ensure_writable()?;
        ensure!(
            !self.plan_mode(),
            "leave plan mode before continuing a task"
        );
        self.session
            .meta
            .check_project(self.workspace_project.as_deref())?;
        let info = self
            .task_progress()
            .ok_or_else(|| anyhow::anyhow!("no unfinished task"))?;
        ensure!(
            info.status != TaskStatus::AwaitingApproval
                && !(info.phase == Some(SpecPhase::Draft) && !info.can_continue),
            "review the draft with /spec show, then use /spec approve"
        );
        ensure!(
            info.blocker != Some(TaskBlock::SpecChanged),
            "approved specification is missing or changed; review it before continuing"
        );
        ensure!(
            info.blocker != Some(TaskBlock::MissingTodo),
            "the specification task list is incomplete"
        );
        ensure!(
            !(matches!(info.status, TaskStatus::Paused | TaskStatus::Interrupted)
                && info.blocker == Some(TaskBlock::Verification)),
            "use /verify to restart checks"
        );
        if info.delivery.is_some() {
            self.delivery_files(false)?;
        }
        ensure!(info.can_continue, "no unfinished task");
        let _lock = self
            .store
            .lock(&self.session.meta.id, Some(self.log_revision))?;
        self.workflow.paused = false;
        self.workflow.resuming = true;
        self.workflow.status = TaskStatus::Pending;
        self.workflow.blocker = None;
        if info.blocker == Some(TaskBlock::InvalidDraft) {
            return Ok(
                "Repair only the current incomplete design draft. Inspect the existing draft if present. Preserve user decisions, fix missing sections and case data, and write the corrected draft. Do not implement or approve it.",
            );
        }
        if info.blocker == Some(TaskBlock::ModelTimeout) {
            return Ok(
                "Continue the saved task after a model timeout. Inspect the last completed tool results and the actual files first. A partial model response was discarded. Never assume a pending change landed. Resolve remaining edits with fresh approvals and avoid repeating completed steps.",
            );
        }
        if info.unresolved_edits > 0 {
            return Ok(
                "Continue the saved task from the last durable progress. Some requested file edits failed. Inspect the failed targets and actual files before correcting only the remaining changes. Preserve unrelated edits, request fresh approvals and verify the result. Never replay the whole batch blindly.",
            );
        }
        Ok(
            "Continue the saved task from the last durable progress. Inspect existing work and any interrupted tool effects first. Do not repeat completed actions or assume prior approvals. Only address the outstanding work.",
        )
    }

    pub(crate) fn finish_task_locked(
        &mut self,
        interrupted: bool,
        error: Option<&anyhow::Error>,
        denied: Option<TaskBlock>,
        ledger: Option<Record>,
    ) -> Result<()> {
        if self.workflow.status != TaskStatus::Running {
            if let Some(record) = ledger {
                self.store
                    .append_locked(&self.session.meta.id, &record)
                    .inspect_err(|_| self.requires_resume = true)?;
            }
            return Ok(());
        }
        let mut next = self.workflow.clone();
        if let Some(todos) = &self.todos {
            next.last_todo_id = next.last_todo_id.max(todos.last_id());
        }
        next.blocker = denied;
        next.status = if interrupted {
            next.blocker = None;
            TaskStatus::Interrupted
        } else if let Some(err) = error {
            next.blocker = Some(match err.downcast_ref::<baiji_agent::RunError>() {
                Some(baiji_agent::RunError::TurnLimit(_) | baiji_agent::RunError::NoBudget) => {
                    TaskBlock::TurnLimit
                }
                Some(baiji_agent::RunError::TokenLimit(_)) => TaskBlock::TokenLimit,
                Some(baiji_agent::RunError::RepeatedTools(_)) => TaskBlock::RepeatedTools,
                Some(baiji_agent::RunError::NoProgress(_)) => TaskBlock::NoProgress,
                _ if baiji_agent::error_kind(err) == "timeout" => TaskBlock::ModelTimeout,
                _ => TaskBlock::RunError,
            });
            if matches!(
                next.blocker,
                Some(TaskBlock::RunError | TaskBlock::ModelTimeout)
            ) {
                TaskStatus::Failed
            } else {
                TaskStatus::Blocked
            }
        } else if denied.is_some() {
            TaskStatus::Blocked
        } else if !next.unresolved_edits.is_empty() {
            next.blocker = Some(TaskBlock::UnresolvedEdits);
            TaskStatus::Blocked
        } else if next
            .spec
            .as_ref()
            .is_some_and(|s| s.phase == SpecPhase::Draft)
        {
            TaskStatus::AwaitingApproval
        } else if self.has_continuation_work() {
            TaskStatus::Pending
        } else {
            TaskStatus::Completed
        };
        if matches!(
            next.blocker,
            Some(
                TaskBlock::TokenLimit
                    | TaskBlock::NoProgress
                    | TaskBlock::RepeatedTools
                    | TaskBlock::TurnLimit
            )
        ) {
            next.paused = true;
        }
        let mut batch = vec![next.record()];
        batch.extend(ledger);
        self.store
            .append_batch(&self.session.meta.id, &batch)
            .inspect_err(|_| self.requires_resume = true)?;
        self.workflow = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JsonlStore, SpecApproval, TodoStore};
    use baiji_agent::{AgentRuntime, SteeringQueue};
    use baiji_ai::{Protocol, ProviderConfig, build_provider};
    use std::{fs, sync::Arc};
    use tokio_util::sync::CancellationToken;

    fn runtime() -> Arc<AgentRuntime> {
        let provider = build_provider(ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "unused",
            "mock",
        ))
        .unwrap();
        Arc::new(AgentRuntime::new(provider))
    }
    fn open(root: &std::path::Path, id: Option<&str>) -> AgentHarness {
        let mut h = if let Some(id) = id {
            AgentHarness::load(runtime(), root.join("sessions"), id).unwrap()
        } else {
            AgentHarness::new_with_project(
                runtime(),
                root.join("sessions"),
                Some(crate::project_key(root)),
            )
            .unwrap()
        };
        h.set_workdir(root);
        h.set_spec_dir(root.join(".baiji/specs"));
        h.set_todos(Arc::new(TodoStore::new()));
        h
    }

    fn check(status: VerificationStatus) -> VerificationSummary {
        VerificationSummary {
            status,
            passed: usize::from(status == VerificationStatus::Passed),
            planned: 1,
            behavior_planned: 0,
            behavior_passed: 0,
            cases_planned: 0,
            cases_passed: 0,
            files: 1,
            lines: None,
            failure: None,
            duration_ms: 12,
            plan_id: Some(7),
        }
    }

    #[test]
    fn quality_requires_a_complete_task_and_nonempty_successful_checks() {
        let mut workflow = Workflow {
            status: TaskStatus::Completed,
            turns: 1,
            ..Default::default()
        };
        let assess = |w: &Workflow| w.progress(&[]).unwrap().assessment();
        assert_eq!(assess(&workflow), ("unverified", "verify"));
        for (passed, planned) in [(0, 0), (1, 2), (2, 1)] {
            workflow.verification = Some(VerificationSummary {
                passed,
                planned,
                ..check(VerificationStatus::Passed)
            });
            assert_eq!(assess(&workflow), ("unverified", "verify"));
        }
        workflow.verification = Some(check(VerificationStatus::Passed));
        assert_eq!(assess(&workflow), ("verified", "none"));
        let open = TodoItem {
            parent_id: None,
            id: 2,
            content: "Review tests".into(),
            status: TodoStatus::Pending,
            note: None,
        };
        assert_eq!(
            workflow.progress(&[open]).unwrap().assessment(),
            ("incomplete", "continue")
        );
        workflow.status = TaskStatus::Blocked;
        workflow.blocker = Some(TaskBlock::NoProgress);
        assert_eq!(assess(&workflow), ("blocked", "replan"));
        workflow.unresolved_edits.insert("key".into());
        assert_eq!(assess(&workflow), ("incomplete", "inspect_edits"));
        workflow.blocker = Some(TaskBlock::Denied);
        assert_eq!(assess(&workflow), ("blocked", "review_permissions"));
    }

    #[test]
    fn legacy_check_is_retained_only_as_history_on_task_change() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let old = check(VerificationStatus::Passed);
        h.workflow.verification = Some(old.clone());
        h.intervene(crate::Intervention::Add("next".into()), false)
            .unwrap();
        let restored = open(tmp.path(), Some(&id));
        assert_eq!(restored.workflow.verification_history(), &[old]);
        assert!(restored.task_progress().unwrap().verification.is_none());
    }

    #[test]
    fn check_restart_releases_the_pause_without_reactivating_an_old_goal() {
        for goal in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let mut h = open(tmp.path(), None);
            if goal {
                h.goal_set("DormantGoal").unwrap();
            }
            h.intervene(crate::Intervention::PauseVerification, true)
                .unwrap();
            h.save_verification(check(VerificationStatus::Checking))
                .unwrap();
            h.save_verification(check(VerificationStatus::Passed))
                .unwrap();
            assert_eq!(h.workflow.status, TaskStatus::Completed);
            assert_eq!(h.workflow.paused, goal);
            assert!(!h.system_prompt().contains("DormantGoal"));
            assert_eq!(h.may_auto_continue(), !goal);
        }
    }

    #[test]
    fn a_crashed_check_supersedes_previous_success_even_after_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        h.save_verification(check(VerificationStatus::Passed))
            .unwrap();
        h.save_verification(check(VerificationStatus::Checking))
            .unwrap();
        let mut restored = open(tmp.path(), Some(&id));
        let past = restored.workflow.verification_history();
        assert_eq!(past.len(), 2);
        assert_eq!(past.last().unwrap().status, VerificationStatus::Interrupted);
        assert!(restored.continue_task().is_err());
        restored
            .save_verification(check(VerificationStatus::Passed))
            .unwrap();
        let reopened = open(tmp.path(), Some(&id));
        assert_eq!(reopened.workflow.verification_history().len(), 3);
    }

    #[test]
    fn restored_workflows_are_dormant_until_user_continues_and_off_is_durable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        h.goal_set("Fix ApiServer").unwrap();
        h.experts_set(true).unwrap();
        let path = h.store.file_path(&id).unwrap();
        let before = fs::read(&path).unwrap();
        let mut restored = open(tmp.path(), Some(&id));
        assert_eq!(restored.goal_objective(), Some("Fix ApiServer"));
        assert!(restored.experts_active());
        assert!(restored.task_progress().unwrap().paused);
        assert!(!restored.system_prompt().contains("## Goal"));
        assert!(!restored.system_prompt().contains("## Experts mode"));
        restored.set_plan_mode(true);
        assert!(restored.continue_task().is_err());
        restored.set_plan_mode(false);
        restored.continue_task().unwrap();
        assert!(restored.system_prompt().contains("Fix ApiServer"));
        assert!(restored.system_prompt().contains("## Experts mode"));
        assert_eq!(fs::read(&path).unwrap(), before);
        restored.experts_set(false).unwrap();
        restored.goal_end().unwrap();
        let mut next = open(tmp.path(), Some(&id));
        assert!(!next.goal_active() && !next.experts_active());
        assert!(next.continue_task().is_err());
    }

    #[test]
    fn approved_spec_recovers_its_own_ids_without_reseeding_or_inheriting_on_fork() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let todos = h.todo_store().unwrap();
        todos.add("unrelated".into());
        let path = h.spec_start("review", "Review OAuth").unwrap();
        fs::write(&path, "- [ ] A\n- [ ] B\n").unwrap();
        h.spec_approve().unwrap();
        assert!(h.system_prompt().contains("focus on todo #2 first"));
        assert!(!h.system_prompt().contains("1. unrelated"));
        assert_eq!(todos.items().len(), 3);
        h.set_plan_mode(true);
        assert!(!h.system_prompt().contains("focus on todo"));
        h.set_plan_mode(false);
        todos.update(2, Some(TodoStatus::Done), None, None).unwrap();
        assert!(h.system_prompt().contains("focus on todo #3 first"));
        assert_eq!(h.task_progress().unwrap().next_id, Some(3));
        todos
            .update(
                3,
                Some(TodoStatus::InProgress),
                None,
                Some(Some("blocked by fixture".into())),
            )
            .unwrap();
        crate::run_events::checkpoint_todos(&h.store, &id, &todos).unwrap();
        h.store
            .append(
                &id,
                &Record::Summary {
                    content: "compacted".into(),
                    kept_messages: Some(0),
                },
            )
            .unwrap();
        let mut h = open(tmp.path(), Some(&id));
        let info = h.task_progress().unwrap();
        assert_eq!((info.done, info.total), (1, 2));
        assert_eq!(info.next.as_deref(), Some("B"));
        assert_eq!(h.spec_active().unwrap().path, path);
        assert_eq!(h.spec_active().unwrap().description, "Review OAuth");
        assert!(!h.has_continuation_work());
        assert!(!h.system_prompt().contains("## Active spec"));
        let revision = h.log_revision;
        assert_eq!(h.spec_approval().unwrap(), SpecApproval::AlreadyApproved);
        assert_eq!(revision, h.log_revision);
        h.continue_task().unwrap();
        assert!(h.has_continuation_work());
        assert!(h.system_prompt().contains("## Active spec: review"));
        h.todo_store()
            .unwrap()
            .update(3, Some(TodoStatus::Done), None, None)
            .unwrap();
        assert!(!h.has_continuation_work());
        h.branch().unwrap();
        assert!(h.spec_active().is_none() && !h.goal_active());
        h.switch_session(&id).unwrap();
        assert_eq!(
            h.todos_snapshot()[2].note.as_deref(),
            Some("blocked by fixture")
        );
        assert!(h.task_progress().unwrap().paused);
        h.spec_end().unwrap();
        assert!(open(tmp.path(), Some(&id)).spec_active().is_none());
    }

    #[test]
    fn missing_or_changed_approved_spec_cannot_reuse_old_authorization() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let path = h.spec_start("feature", "description").unwrap();
        fs::write(&path, "- [ ] first").unwrap();
        h.spec_approve().unwrap();
        fs::rename(&path, path.with_extension("saved")).unwrap();
        let mut h = open(tmp.path(), Some(&id));
        assert!(h.continue_task().is_err());
        fs::write(&path, "- [ ] second").unwrap();
        assert_eq!(
            h.task_progress().unwrap().blocker,
            Some(TaskBlock::SpecChanged)
        );
        assert!(h.continue_task().is_err());
        assert!(!h.system_prompt().contains("second"));
        assert!(h.spec_approve().unwrap());
        assert_eq!(h.task_progress().unwrap().total, 1);
        assert_eq!(h.task_progress().unwrap().next.as_deref(), Some("second"));
        assert_eq!(h.todos_snapshot().len(), 2);
        assert!(h.system_prompt().contains("second"));
        let log = fs::read_to_string(h.store.file_path(&id).unwrap()).unwrap();
        assert!(!log.contains(&tmp.path().display().to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_replacement_is_never_read_on_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let path = h.spec_start("link", "description").unwrap();
        fs::write(&path, "- [ ] first").unwrap();
        h.spec_approve().unwrap();
        fs::rename(&path, path.with_extension("saved")).unwrap();
        let secret = outside.path().join("secret");
        fs::write(&secret, "- [ ] never inject").unwrap();
        std::os::unix::fs::symlink(secret, path).unwrap();
        let mut h = open(tmp.path(), Some(&id));
        assert!(h.spec_content().is_err());
        assert!(h.continue_task().is_err());
        assert!(h.spec_approval().is_err());
        assert!(!h.system_prompt().contains("never inject"));
    }

    #[tokio::test]
    async fn cancellation_and_torn_tail_restore_interrupted_without_replaying_work() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        h.goal_set("recover").unwrap();
        let id = h.session.meta.id.clone();
        let token = CancellationToken::new();
        token.cancel();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        h.run("start", &tx, &token, &SteeringQueue::new())
            .await
            .unwrap();
        assert_eq!(
            open(tmp.path(), Some(&id)).task_progress().unwrap().status,
            TaskStatus::Interrupted
        );
        h.workflow.status = TaskStatus::Running;
        h.store.append(&id, &h.workflow.record()).unwrap();
        let path = h.store.file_path(&id).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"record\":\"task\",\"state\":")
            .unwrap();
        let before = fs::read(&path).unwrap();
        let mut restored = open(tmp.path(), Some(&id));
        let info = restored.task_progress().unwrap();
        assert!(info.can_continue && info.paused);
        assert_eq!(info.status, TaskStatus::Interrupted);
        assert_eq!(restored.session.messages.len(), 1);
        assert_eq!(fs::read(&path).unwrap(), before);
        restored.goal_end().unwrap();
        assert!(fs::read(&path).unwrap().starts_with(&before));
        assert!(!open(tmp.path(), Some(&id)).goal_active());
    }

    #[test]
    fn blocked_work_does_not_auto_continue_and_preserves_the_last_note() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let todos = h.todo_store().unwrap();
        todos.add("pending work".into());
        todos
            .update(
                1,
                Some(TodoStatus::InProgress),
                None,
                Some(Some("awaiting permission".into())),
            )
            .unwrap();
        h.goal_set("long task").unwrap();
        h.record_turn_limit().unwrap();
        let state = open(tmp.path(), Some(&id)).task_progress().unwrap();
        assert_eq!(state.blocker, Some(TaskBlock::TurnLimit));
        assert_eq!(state.next_note.as_deref(), Some("awaiting permission"));
        assert!(!h.may_auto_continue());
        h.continue_task().unwrap();
        let lock = h.store.lock(&id, Some(h.log_revision)).unwrap();
        h.workflow.status = TaskStatus::Running;
        h.finish_task_locked(false, None, Some(TaskBlock::Denied), None)
            .unwrap();
        drop(lock);
        assert!(!h.may_auto_continue());
        let restored = open(tmp.path(), Some(&id));
        assert_eq!(
            restored.task_progress().unwrap().blocker,
            Some(TaskBlock::Denied)
        );
        assert!(!restored.may_auto_continue());
    }

    #[test]
    fn draft_restoration_requires_explicit_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let path = h.spec_start("draft", "write a spec").unwrap();
        fs::write(path, "- [ ] first").unwrap();
        let mut restored = open(tmp.path(), Some(&id));
        let info = restored.task_progress().unwrap();
        assert_eq!(info.phase, Some(SpecPhase::Draft));
        assert_eq!(info.status, TaskStatus::AwaitingApproval);
        assert!(restored.continue_task().is_err());
        assert!(restored.todos_snapshot().is_empty());
        assert!(restored.spec_approve().unwrap());
        assert_eq!(restored.todos_snapshot().len(), 1);
        assert!(restored.has_continuation_work());
    }

    #[test]
    fn writer_contention_and_stale_revisions_do_not_change_live_workflow() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let store = JsonlStore::new(tmp.path().join("sessions"));
        let lock = store.lock(&id, None).unwrap();
        assert!(h.goal_set("blocked").is_err());
        assert!(!h.goal_active());
        drop(lock);
        let mut other = open(tmp.path(), Some(&id));
        other.goal_set("other writer").unwrap();
        assert!(h.experts_set(true).is_err());
        assert!(!h.experts_active());
        h.switch_session(&id).unwrap();
        assert_eq!(h.goal_objective(), Some("other writer"));
    }

    #[test]
    fn legacy_todos_are_recoverable_and_lost_spec_ids_do_not_expand_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = open(tmp.path(), None);
        let id = h.session.meta.id.clone();
        let todo = h.todo_store().unwrap().add("legacy".into());
        h.store
            .append(
                &id,
                &Record::Todo {
                    items: vec![todo.clone()],
                },
            )
            .unwrap();
        h.switch_session(&id).unwrap();
        assert_eq!(h.task_progress().unwrap().total, 1);
        assert!(!h.has_continuation_work());
        h.continue_task().unwrap();
        assert!(h.has_continuation_work());
        let path = h.spec_start("legacy", "legacy").unwrap();
        fs::write(path, "- [ ] another").unwrap();
        h.spec_approve().unwrap();
        h.store
            .append(&id, &Record::Todo { items: vec![todo] })
            .unwrap();
        let mut h = open(tmp.path(), Some(&id));
        assert_eq!(
            h.task_progress().unwrap().blocker,
            Some(TaskBlock::MissingTodo)
        );
        assert!(h.continue_task().is_err());
    }
}
