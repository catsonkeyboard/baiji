//! Local task edits are computed on a copy. Publish only after the session
//! revision and the JSONL checkpoint have both been checked.
use crate::{AgentHarness, SpecPhase, TaskStatus, TodoItem, TodoStatus, Workflow};
use anyhow::{Result, ensure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intervention {
    Pause,
    PauseVerification,
    Stop,
    Goal(String),
    Add(String),
    Edit(usize, String),
    Done(usize),
    Next(usize),
    Split(usize, Vec<String>),
    Remove(usize),
}

impl Intervention {
    pub fn validate(&self, items: &[TodoItem]) -> Result<()> {
        if let Self::Next(id) | Self::Done(id) = self {
            ensure!(
                !items
                    .iter()
                    .any(|t| t.parent_id == Some(*id) && t.status != TodoStatus::Done),
                "finish the open steps of #{id} first"
            );
        }
        match self {
            Self::Split(id, steps) => {
                crate::TodoStore::split_items(&mut items.to_vec(), 0, *id, steps)
                    .map_err(anyhow::Error::msg)?;
            }
            Self::Next(id) => ensure!(
                items
                    .iter()
                    .any(|t| t.id == *id && t.status != TodoStatus::Done),
                "choose an open todo ID"
            ),
            Self::Edit(id, _) | Self::Done(id) | Self::Remove(id) => {
                ensure!(
                    items.iter().any(|item| item.id == *id),
                    "unknown todo #{id}"
                );
            }
            _ => {}
        }
        if let Self::Add(text) | Self::Edit(_, text) | Self::Goal(text) = self {
            ensure!(
                !text.trim().is_empty()
                    && !text
                        .chars()
                        .any(|c| c.is_control() && c != '\n' && c != '\t'),
                "missing or invalid task text"
            );
        }
        Ok(())
    }
}

impl Workflow {
    pub fn allows_split(&self) -> bool {
        self.spec.is_none() && self.status != TaskStatus::Cancelled
    }

    pub fn structured_draft(&self) -> bool {
        self.spec
            .as_ref()
            .is_some_and(|s| s.structured && s.phase == SpecPhase::Draft)
    }

    pub fn stages_active(&self) -> bool {
        self.spec.as_ref().is_some_and(|s| s.delivery.is_some())
    }

    pub fn can_prioritize(&self, id: usize) -> bool {
        !self.stages_active() && self.status != TaskStatus::Cancelled && self.tracks_todo(id)
    }

    pub fn live_progress(
        &self,
        todos: &[TodoItem],
        status: TaskStatus,
        usage: baiji_agent::TaskUsage,
    ) -> crate::TaskProgress {
        let mut current = self.clone();
        current.status = status;
        current.paused = false;
        current.blocker = None;
        current.verification = None;
        current.update_usage(usage);
        let mut view = current
            .progress(todos)
            .expect("active task always has progress");
        view.status = status;
        view.can_continue = false;
        view
    }

    pub(crate) fn update_usage(&mut self, usage: baiji_agent::TaskUsage) {
        self.turns = usage.turns;
        self.tokens = usage.tokens;
        self.estimated = usage.estimated;
        self.stagnant_runs = usage.stagnant_runs;
    }
}

impl AgentHarness {
    pub fn workflow_snapshot(&self) -> Workflow {
        self.workflow.clone()
    }

    pub fn intervene(&mut self, action: Intervention, running: bool) -> Result<()> {
        use Intervention::*;
        let mut items = self.todos_snapshot();
        action.validate(&items)?;
        ensure!(
            !self.workflow.stages_active() || matches!(action, Pause | PauseVerification | Stop),
            "review the approved stages before modifying the task list; end the spec first"
        );
        let mut next = self.workflow.clone();
        let mut changed = false;
        let cancelled = next.status == TaskStatus::Cancelled;
        let mut pause = running || next.paused;
        let spec = next
            .spec
            .as_ref()
            .is_some_and(|s| s.phase == SpecPhase::Implement);
        match action {
            Pause | PauseVerification | Stop => {
                let unfinished = self.task_progress().is_some_and(|p| {
                    p.can_continue
                        || matches!(p.status, TaskStatus::AwaitingApproval | TaskStatus::Blocked)
                });
                ensure!(running || (!cancelled && unfinished), "no unfinished task");
                next.status = if matches!(action, Stop) {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Paused
                };
                next.paused = true;
                next.blocker =
                    (action == PauseVerification).then_some(crate::TaskBlock::Verification);
                return self.save_workflow(next, None);
            }
            Goal(text) => {
                ensure!(!cancelled, "start a new goal with /goal");
                next.goal = Some(text.trim().to_owned());
                pause = true;
            }
            Add(text) => {
                let id = items
                    .iter()
                    .map(|t| t.id)
                    .max()
                    .unwrap_or_default()
                    .max(next.last_todo_id)
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("todo ID overflow"))?;
                next.last_todo_id = id;
                items.push(TodoItem {
                    parent_id: None,
                    id,
                    content: text.trim().to_owned(),
                    status: TodoStatus::Pending,
                    note: None,
                });
                if spec {
                    next.spec_tasks.insert(id);
                }
                changed = true;
            }
            Edit(id, text) => {
                items.iter_mut().find(|t| t.id == id).unwrap().content = text.trim().to_owned();
                changed = true;
            }
            Split(id, steps) => {
                ensure!(
                    next.allows_split() && !self.plan_mode(),
                    "cannot split a spec, cancelled task or read-only plan"
                );
                if let Some(last) =
                    crate::TodoStore::split_items(&mut items, next.last_todo_id, id, &steps)
                        .map_err(anyhow::Error::msg)?
                {
                    next.last_todo_id = last;
                    changed = true;
                }
                pause = true;
            }
            Next(id) => {
                ensure!(next.can_prioritize(id), "not an active task");
                let positions: Vec<_> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        (t.status != TodoStatus::Done && next.tracks_todo(t.id)).then_some(i)
                    })
                    .collect();
                let to = positions
                    .iter()
                    .position(|&i| items[i].id == id)
                    .expect("validated todo");
                for i in (1..=to).rev() {
                    items.swap(positions[i - 1], positions[i]);
                }
                for &i in positions.iter().skip(1) {
                    items[i].status = TodoStatus::Pending;
                }
                changed = true;
                pause = true;
            }
            Done(id) => {
                items.iter_mut().find(|t| t.id == id).unwrap().status = TodoStatus::Done;
                changed = true;
            }
            Remove(id) => {
                next.last_todo_id = next.last_todo_id.max(id);
                items.retain(|t| t.id != id);
                for child in items.iter_mut().filter(|t| t.parent_id == Some(id)) {
                    child.parent_id = None;
                }
                next.spec_tasks.remove(&id);
                changed = true;
            }
        }
        next.retire_verification();
        if !cancelled {
            next.paused = pause;
            next.blocker = None;
            let open = items.iter().any(|t| {
                (!spec || next.spec_tasks.contains(&t.id)) && t.status != TodoStatus::Done
            });
            next.status = if next
                .spec
                .as_ref()
                .is_some_and(|s| s.phase == SpecPhase::Draft)
            {
                TaskStatus::AwaitingApproval
            } else if !next.unresolved_edits.is_empty() {
                next.blocker = Some(crate::TaskBlock::UnresolvedEdits);
                TaskStatus::Blocked
            } else if !open && changed && !running {
                TaskStatus::Completed
            } else if pause {
                TaskStatus::Paused
            } else {
                TaskStatus::Pending
            };
        }
        self.save_workflow(next, changed.then_some(items))
    }
}

#[cfg(test)]
mod tests {
    use super::Intervention::*;
    use super::*;
    use crate::{TaskBlock, TodoStore};
    use baiji_agent::AgentRuntime;
    use baiji_ai::{Protocol, ProviderConfig, build_provider};
    use std::{fs, sync::Arc};

    fn harness(tmp: &tempfile::TempDir) -> AgentHarness {
        let provider = build_provider(ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "unused",
            "mock",
        ))
        .unwrap();
        let mut h = AgentHarness::new(
            Arc::new(AgentRuntime::new(provider)),
            tmp.path().join("sessions"),
        )
        .unwrap();
        h.set_todos(Arc::new(TodoStore::new()));
        h.set_workdir(tmp.path());
        h
    }

    #[test]
    fn split_intervention_waits_for_children_and_detaches_them_on_explicit_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = harness(&tmp);
        h.intervene(Add("implementation".into()), false).unwrap();
        h.intervene(Split(1, vec!["contract".into(), "consumers".into()]), false)
            .unwrap();
        assert_eq!(h.task_progress().unwrap().next_parent_id, Some(1));
        assert!(h.intervene(Next(1), false).is_err());
        assert!(h.intervene(Done(1), false).is_err());
        h.intervene(Done(2), false).unwrap();
        h.intervene(Remove(1), false).unwrap();
        let p = h.task_progress().unwrap();
        assert_eq!((p.next_id, p.next_parent_id), (Some(3), None));
    }

    #[test]
    fn manual_priority_is_durable_and_does_not_reopen_completed_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        h.intervene(Add("first".into()), false).unwrap();
        h.intervene(Add("finished".into()), false).unwrap();
        h.intervene(Add("dependency".into()), false).unwrap();
        h.intervene(Done(2), false).unwrap();
        assert!(h.intervene(Next(2), false).is_err());
        h.intervene(Next(3), false).unwrap();
        let progress = h
            .session_library()
            .summary(&h.session().meta.id)
            .unwrap()
            .task
            .unwrap();
        assert_eq!(
            (progress.next_id, progress.done, progress.paused),
            (Some(3), 1, true)
        );
        assert_eq!(progress.assessment(), ("incomplete", "inspect_checkpoint"));
    }

    #[test]
    fn pause_and_stop_are_durable_and_different() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        let id = h.session().meta.id.clone();
        h.goal_set("initial").unwrap();
        h.intervene(Add("open".into()), false).unwrap();
        h.intervene(Pause, true).unwrap();
        h.switch_session(&id).unwrap();
        let info = h.task_progress().unwrap();
        assert_eq!(info.status, TaskStatus::Paused);
        assert!(info.can_continue && !h.may_auto_continue());
        h.continue_task().unwrap();
        h.intervene(Goal("Update CaseAPI".into()), true).unwrap();
        assert_eq!(h.goal_objective(), Some("Update CaseAPI"));
        assert!(!h.may_auto_continue());
        h.intervene(Stop, false).unwrap();
        h.goal_end().unwrap();
        h.switch_session(&id).unwrap();
        let info = h.task_progress().unwrap();
        assert_eq!(info.status, TaskStatus::Cancelled);
        assert_eq!(info.next.as_deref(), Some("open"));
        assert!(!info.can_continue && !h.may_auto_continue() && h.continue_task().is_err());
        assert!(!h.system_prompt().contains("Drive autonomously"));
    }

    #[test]
    fn manual_edits_keep_ids_notes_and_the_spec_subset() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        let id = h.session().meta.id.clone();
        h.intervene(Add("unrelated".into()), false).unwrap();
        let path = h.spec_start("one", "a").unwrap();
        fs::write(path, "- [ ] check API").unwrap();
        h.spec_approve().unwrap();
        h.todo_store()
            .unwrap()
            .update(
                2,
                Some(TodoStatus::InProgress),
                None,
                Some(Some("note".into())),
            )
            .unwrap();
        h.intervene(Edit(2, "Check 新 API".into()), true).unwrap();
        h.intervene(Add("third".into()), false).unwrap();
        h.intervene(Remove(3), false).unwrap();
        h.switch_session(&id).unwrap();
        h.intervene(Add("fourth".into()), false).unwrap();
        let items = h.todos_snapshot();
        assert_eq!(items.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2, 4]);
        assert_eq!(items[1].note.as_deref(), Some("note"));
        assert_eq!(items[1].status, TodoStatus::InProgress);
        assert_eq!(items[1].content, "Check 新 API");
        let p = h.task_progress().unwrap();
        assert_eq!((p.done, p.total), (0, 2));
        h.intervene(Done(2), false).unwrap();
        h.intervene(Remove(4), false).unwrap();
        let p = h.task_progress().unwrap();
        assert_eq!((p.done, p.total), (1, 1));
        assert_eq!(p.status, TaskStatus::Completed);
        assert!(h.has_open_todos() && !h.has_continuation_work());
    }

    #[test]
    fn invalid_interventions_and_stale_writers_leave_both_copies_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        h.intervene(Add("mine".into()), false).unwrap();
        let log = h.store.file_path(&h.session().meta.id).unwrap();
        let before = fs::read(&log).unwrap();
        for invalid in [Add("  ".into()), Edit(1, "".into()), Done(9), Remove(9)] {
            assert!(h.intervene(invalid, false).is_err());
        }
        assert_eq!(fs::read(&log).unwrap(), before);
        h.store
            .append(
                &h.session().meta.id,
                &crate::Record::Title {
                    title: "from elsewhere".into(),
                },
            )
            .unwrap();
        assert!(h.intervene(Done(1), false).is_err());
        assert_eq!(h.todos_snapshot()[0].status, TodoStatus::Pending);
        assert_eq!(h.session().todos[0].status, TodoStatus::Pending);
    }

    #[test]
    fn summary_distinguishes_an_active_check_from_an_interrupted_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        let id = h.session().meta.id.clone();
        h.save_verification(crate::VerificationSummary {
            status: crate::VerificationStatus::Checking,
            failure: None,
            duration_ms: 0,
            plan_id: None,
            passed: 0,
            planned: 2,
            behavior_planned: 0,
            behavior_passed: 0,
            cases_planned: 0,
            cases_passed: 0,
            files: 1,
            lines: None,
        })
        .unwrap();
        let lib = h.session_library();
        let lease = h.verification_lease().unwrap();
        assert!(lib.edit(&id, crate::SessionEdit::Pin(true)).is_err());
        assert_eq!(
            lib.summary(&id).unwrap().task.unwrap().status,
            TaskStatus::Verifying
        );
        drop(lease);
        let interrupted = lib.summary(&id).unwrap().task.unwrap();
        assert_eq!(interrupted.status, TaskStatus::Interrupted);
        assert_eq!(interrupted.blocker, Some(TaskBlock::Verification));
    }

    #[test]
    fn pausing_verification_does_not_authorize_a_new_model_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(&dir);
        h.intervene(PauseVerification, true).unwrap();
        assert_eq!(
            h.task_progress().unwrap().blocker,
            Some(TaskBlock::Verification)
        );
        assert!(h.continue_task().is_err());
    }
}
