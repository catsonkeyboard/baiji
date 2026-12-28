//! Ephemeral approval leases. Only the running gate and its caller can own a
//! lease. Inspecting the ledger must never extend a permission's lifetime.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

#[derive(Clone, Default)]
pub struct TaskPermissions(Arc<()>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Run,
    Task,
    Directory(PathBuf),
    Command(&'static str),
}

#[derive(Clone, Debug)]
pub struct Grant {
    pub id: u64,
    pub tool: String,
    pub scope: Scope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Once,
    Run,
    Task,
    Directory,
    Command,
    Denied,
    Cancelled,
    Blocked,
    Revoked,
}

/// No arguments, paths, justification, tool results or model-provided IDs.
#[derive(Clone, Debug)]
pub struct Approval {
    pub time: SystemTime,
    pub tool: String,
    pub escalated: bool,
    pub decision: Decision,
    pub grant: Option<u64>,
}

#[derive(Default)]
struct State {
    next: u64,
    grants: Vec<(Weak<()>, Grant)>,
    history: VecDeque<Approval>,
}

impl State {
    fn record(&mut self, tool: &str, escalated: bool, decision: Decision, grant: Option<u64>) {
        if self.history.len() == 100 {
            self.history.pop_front();
        }
        self.history.push_back(Approval {
            time: SystemTime::now(),
            tool: tool.chars().take(64).collect(),
            escalated,
            decision,
            grant,
        });
    }
    fn prune(&mut self) {
        self.grants.retain(|(owner, _)| owner.strong_count() != 0);
    }
}

/// Read/revoke handle. Grant creation stays private to the confirmation gate.
#[derive(Default, Clone)]
pub struct Permissions(Arc<Mutex<State>>);

impl Permissions {
    pub fn reset_session(&self) {
        let mut state = self.0.lock().unwrap();
        state.grants.clear();
        state.history.clear();
    }

    pub fn grants(&self) -> Vec<Grant> {
        let mut state = self.0.lock().unwrap();
        state.prune();
        state.grants.iter().map(|(_, g)| g.clone()).collect()
    }

    pub fn history(&self) -> Vec<Approval> {
        self.0
            .lock()
            .unwrap()
            .history
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    pub fn revoke(&self, id: Option<u64>) -> usize {
        self.remove(|_, g| id.is_none_or(|id| id == g.id))
    }

    fn remove(&self, mut matches: impl FnMut(&Weak<()>, &Grant) -> bool) -> usize {
        let mut state = self.0.lock().unwrap();
        state.prune();
        let mut removed = Vec::new();
        state.grants.retain(|(owner, g)| {
            if matches(owner, g) {
                removed.push((g.tool.clone(), g.id));
                false
            } else {
                true
            }
        });
        for (name, id) in &removed {
            state.record(name, false, Decision::Revoked, Some(*id));
        }
        removed.len()
    }

    pub(crate) fn record(&self, tool: &str, escalated: bool, decision: Decision) {
        self.0
            .lock()
            .unwrap()
            .record(tool, escalated, decision, None);
    }
}

#[derive(Clone, Default)]
pub(crate) struct Access {
    pub ledger: Permissions,
    run: Arc<()>,
    task: Option<TaskPermissions>,
}

impl Access {
    pub fn fresh(&self, task: Option<&TaskPermissions>) -> Self {
        Self {
            ledger: self.ledger.clone(),
            run: Arc::new(()),
            task: task.cloned(),
        }
    }
    pub fn has_task(&self) -> bool {
        self.task.is_some()
    }

    fn owns(&self, owner: &Weak<()>, scope: &Scope) -> bool {
        let token = match scope {
            Scope::Run => &self.run,
            _ => match &self.task {
                Some(t) => &t.0,
                None => return false,
            },
        };
        std::ptr::eq(owner.as_ptr(), Arc::as_ptr(token))
    }

    pub fn revoke_tool(&self, name: &str) {
        self.ledger
            .remove(|owner, g| g.tool == name && self.owns(owner, &g.scope));
    }

    pub fn permits(
        &self,
        tool: &str,
        directory: Option<&Path>,
        command: Option<&str>,
        background: bool,
    ) -> bool {
        let mut state = self.ledger.0.lock().unwrap();
        state.prune();
        state.grants.iter().any(|(owner, g)| {
            g.tool == tool
                && self.owns(owner, &g.scope)
                && match &g.scope {
                    Scope::Run => true,
                    Scope::Task => !background,
                    Scope::Directory(dir) => directory == Some(dir.as_path()),
                    Scope::Command(kind) => !background && command == Some(*kind),
                }
        })
    }

    pub fn allow(&self, tool: String, scope: Scope) {
        let owner = match &scope {
            Scope::Run => &self.run,
            _ => &self.task.as_ref().expect("task scope checked by gate").0,
        };
        let decision = match &scope {
            Scope::Run => Decision::Run,
            Scope::Task => Decision::Task,
            Scope::Directory(_) => Decision::Directory,
            Scope::Command(_) => Decision::Command,
        };
        let mut state = self.ledger.0.lock().unwrap();
        state.prune();
        state.next += 1;
        let id = state.next;
        state.record(&tool, false, decision, Some(id));
        state
            .grants
            .push((Arc::downgrade(owner), Grant { id, tool, scope }));
    }
}
