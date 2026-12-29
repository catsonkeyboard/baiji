//! The live panel never waits for the harness held by the parent task.
use super::*;
use crate::i18n::subagents::Word;
use baiji_app::subagent_runs::Job;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Jobs,
    Roles,
    Summary,
}
#[derive(Clone, Copy)]
pub(crate) enum Action {
    Cancel(u64),
    Retry(u64),
}
impl Action {
    pub fn id(self) -> u64 {
        match self {
            Self::Cancel(n) | Self::Retry(n) => n,
        }
    }
}
pub struct SubagentsPanel {
    pub selected: usize,
    pub(crate) view: View,
    pub(crate) id: Option<u64>,
    pub(crate) detail: bool,
    pub(crate) confirm: Option<Action>,
    pub(crate) notice: Option<Word>,
    pub(crate) scroll: usize,
    pub(crate) max: usize,
}
impl SubagentsPanel {
    fn new(view: View) -> Self {
        Self {
            view,
            selected: 0,
            id: None,
            detail: false,
            confirm: None,
            notice: None,
            scroll: 0,
            max: 0,
        }
    }
    pub(crate) fn current(&self, jobs: &[Job]) -> usize {
        self.id
            .and_then(|n| jobs.iter().position(|j| j.id == n))
            .unwrap_or(jobs.len().saturating_sub(1))
    }
}

impl App {
    pub(crate) fn child_jobs(&self) -> Vec<Job> {
        self.session
            .subagent_runs()
            .map(|r| r.snapshot())
            .unwrap_or_default()
    }
    pub(crate) fn child_route_fixed(&self) -> bool {
        self.session.subagent_route_fixed()
    }
    pub(crate) fn child_budget(&self) -> Option<(u64, u64, u64)> {
        self.session
            .subagent_runs()
            .map(|r| r.budget())
            .filter(|b| b.0 > 0)
    }
    pub(crate) fn child_limit(&self) -> Option<usize> {
        self.session.subagent_runs()?.limit()
    }
    pub(crate) fn child_discarded(&self) -> u64 {
        self.session.subagent_runs().map_or(0, |r| r.discarded())
    }
    pub(crate) fn child_text(&self, text: &str) -> String {
        let sanitized = crate::markdown::sanitize(text);
        if self.settings.api_key.is_empty() {
            sanitized
        } else {
            sanitized.replace(&self.settings.api_key, "[REDACTED]")
        }
    }
    pub(crate) fn child_model(&self, role: Option<&str>) -> Option<String> {
        self.session.subagent_runs()?.model(role)
    }
    fn children_busy(&self) -> bool {
        self.agent_running
            || self.verification.running
            || self.lifecycle.pending.is_some()
            || self.pending.is_some()
            || self.awaiting_plan
    }
    fn reload_roles(&mut self, p: &mut SubagentsPanel) {
        if self.children_busy() {
            p.notice = Some(Word::Busy);
            return;
        }
        match self.session.reload_subagents() {
            Some(count) => {
                p.selected = p.selected.min(count.saturating_sub(1));
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.subagents_reloaded_tpl,
                    &[&count],
                )));
                p.notice = Some(Word::Reloaded);
            }
            None => p.notice = Some(Word::Busy),
        }
    }

    fn review_child(&self, p: &mut SubagentsPanel, action: Action) {
        let job = self.child_jobs().into_iter().find(|j| j.id == action.id());
        let Some(job) = job else {
            p.notice = Some(Word::Unavailable);
            return;
        };
        if matches!(action, Action::Retry(_)) && self.children_busy() {
            p.notice = Some(Word::Busy);
            return;
        }
        let allowed = match action {
            Action::Cancel(_) => matches!(
                job.state,
                baiji_app::subagent_runs::State::Queued | baiji_app::subagent_runs::State::Running
            ),
            Action::Retry(_) => job.retryable,
        };
        if allowed {
            p.confirm = Some(action);
            p.id = Some(job.id);
        } else {
            p.notice = Some(Word::Unavailable);
        }
    }

    pub(super) fn open_subagents(&mut self, args: &str) {
        let (cmd, tail) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let tail = tail.trim();
        let jobs = self.child_jobs();
        let mut p = SubagentsPanel::new(View::Jobs);
        match cmd {
            "" if jobs.is_empty() && !self.agent_running => p.view = View::Roles,
            "" | "jobs" if tail.is_empty() => {}
            "roles" if tail.is_empty() => p.view = View::Roles,
            "summary" if tail.is_empty() => p.view = View::Summary,
            "reload" if tail.is_empty() => {
                p.view = View::Roles;
                self.reload_roles(&mut p);
            }
            "limit" => {
                let limit = if tail == "auto" {
                    Ok(None)
                } else {
                    tail.parse::<usize>().map(Some)
                };
                p.notice = Some(if self.children_busy() {
                    Word::Busy
                } else if let Ok(n) = limit
                    && self.session.set_subagent_limit(n).is_ok()
                {
                    Word::LimitSet
                } else {
                    Word::BadLimit
                });
            }
            "model" => {
                p.view = View::Roles;
                let parts = tail.split_whitespace().collect::<Vec<_>>();
                p.notice = Some(if self.children_busy() {
                    Word::Busy
                } else if let [name, id] = parts.as_slice() {
                    let role = (*name != "default").then_some(*name);
                    let model = (*id != "inherit").then_some(*id);
                    if model.is_some() && self.session.subagent_route_fixed() {
                        Word::Fixed
                    } else if *id == self.settings.api_key
                        || self.session.set_subagent_model(role, model).is_err()
                    {
                        Word::Invalid
                    } else {
                        p.selected = self
                            .session
                            .subagents()
                            .iter()
                            .position(|r| r.name == *name)
                            .unwrap_or(0);
                        if model.is_some() {
                            Word::Model
                        } else {
                            Word::Reset
                        }
                    }
                } else {
                    Word::Usage
                });
            }
            "show" | "cancel" | "retry" => {
                if let Ok(id) = tail.parse::<u64>()
                    && jobs.iter().any(|j| j.id == id)
                {
                    p.id = Some(id);
                    match cmd {
                        "show" => p.detail = true,
                        "cancel" => self.review_child(&mut p, Action::Cancel(id)),
                        _ => self.review_child(&mut p, Action::Retry(id)),
                    }
                } else {
                    p.notice = Some(Word::Unavailable)
                }
            }
            _ => p.notice = Some(Word::Usage),
        }
        self.subagents_panel = Some(p);
    }
    pub(super) fn handle_subagents_key(&mut self, key: KeyEvent, ui_tx: &mpsc::Sender<UiEvent>) {
        let Some(mut p) = self.subagents_panel.take() else {
            return;
        };
        p.notice = None;
        if self.pending.is_some() {
            // A late tool confirmation must never receive keys intended for a child.
            p.confirm = None;
            if !matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                self.subagents_panel = Some(p);
            }
            return;
        }
        if let Some(action) = p.confirm {
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') => p.confirm = None,
                KeyCode::Char('y')
                    if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
                {
                    p.confirm = None;
                    match action {
                        Action::Cancel(id) => {
                            if !self.session.subagent_runs().is_some_and(|r| r.cancel(id)) {
                                p.notice = Some(Word::Unavailable);
                            }
                        }
                        Action::Retry(id) => {
                            if self.children_busy() {
                                p.notice = Some(Word::Busy)
                            } else if self.child_jobs().iter().any(|j| j.id == id && j.retryable) {
                                self.spawn_action(
                                    SessionAction::RetrySubagent { id },
                                    ui_tx.clone(),
                                );
                                p.id = None;
                                p.scroll = 0;
                                p.detail = false;
                            } else {
                                p.notice = Some(Word::Unavailable)
                            }
                        }
                    }
                }
                _ => {}
            }
            self.subagents_panel = Some(p);
            return;
        }

        let jobs = self.child_jobs();
        let current = p.current(&jobs);
        let scrolling = p.detail || p.view == View::Summary;
        match key.code {
            KeyCode::Esc | KeyCode::Enter if p.detail => {
                p.detail = false;
                p.scroll = 0;
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::F(7) => return,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('1'..='3') => {
                p.view = match key.code {
                    KeyCode::Char('1') => View::Jobs,
                    KeyCode::Char('2') => View::Roles,
                    KeyCode::Char('3') => View::Summary,
                    KeyCode::BackTab => match p.view {
                        View::Jobs => View::Summary,
                        View::Roles => View::Jobs,
                        View::Summary => View::Roles,
                    },
                    _ => match p.view {
                        View::Jobs => View::Roles,
                        View::Roles => View::Summary,
                        View::Summary => View::Jobs,
                    },
                };
                p.detail = false;
                p.scroll = 0;
            }
            KeyCode::Char('r') if p.view == View::Roles => self.reload_roles(&mut p),
            KeyCode::Enter if p.view == View::Jobs && !jobs.is_empty() => {
                p.detail = true;
                p.id = Some(jobs[current].id);
                p.scroll = 0;
            }
            KeyCode::Char(c @ ('x' | 't')) if p.view == View::Jobs && !jobs.is_empty() => {
                let id = jobs[current].id;
                self.review_child(
                    &mut p,
                    if c == 'x' {
                        Action::Cancel(id)
                    } else {
                        Action::Retry(id)
                    },
                );
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                let step = |pos: usize, max: usize| match key.code {
                    KeyCode::Home => 0,
                    KeyCode::End => max,
                    KeyCode::Up => pos.saturating_sub(1),
                    KeyCode::Down => (pos + 1).min(max),
                    KeyCode::PageUp => pos.saturating_sub(8),
                    _ => (pos + 8).min(max),
                };
                if scrolling {
                    p.scroll = step(p.scroll, p.max)
                } else if p.view == View::Roles {
                    p.selected = step(p.selected, self.session.subagents().len().saturating_sub(1))
                } else if !jobs.is_empty() {
                    p.id = Some(jobs[step(current, jobs.len() - 1)].id);
                }
            }
            _ => {}
        }
        self.subagents_panel = Some(p);
    }
}
