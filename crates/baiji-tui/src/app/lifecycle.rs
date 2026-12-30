//! Never wait for the harness mutex on the terminal loop. A control request
//! cancels foreground work first. The terminal event arrives after unlock.
use super::{App, ChatLine, InputBuffer, split_slash};
use baiji_agent::ConfirmationDecision;
use baiji_harness::{Intervention, TaskStatus, Workflow};
use crossterm::event::{KeyCode, KeyEvent};

#[derive(Default)]
pub(super) struct Lifecycle {
    pub snapshot: Workflow,
    pub retry: Option<RetryWait>,
    pub pending: Option<Intervention>,
    pub approval_input: Option<InputBuffer>,
    pub approval_note: Option<String>,
}

pub(super) struct RetryWait {
    pub attempt: u32,
    pub kind: &'static str,
    pub started: std::time::Instant,
    pub delay: std::time::Duration,
}

impl RetryWait {
    pub fn remaining_seconds(&self) -> u64 {
        let remaining = self.delay.saturating_sub(self.started.elapsed());
        remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() > 0))
    }
}

pub(super) fn local(cmd: &str) -> bool {
    matches!(cmd, "pause" | "stop" | "progress" | "todo")
}

fn parse_todo(args: &str) -> Option<Intervention> {
    let (op, rest) = args.trim().split_once(char::is_whitespace)?;
    let rest = rest.trim();
    match op {
        "add" if !rest.is_empty() => Some(Intervention::Add(rest.into())),
        "edit" => {
            let (id, body) = rest.split_once(char::is_whitespace)?;
            let id = id.parse().ok()?;
            (!body.trim().is_empty()).then(|| Intervention::Edit(id, body.trim().into()))
        }
        "split" => {
            let (id, children) = rest.split_once(char::is_whitespace)?;
            let steps = children
                .split('|')
                .map(|s| s.trim().to_owned())
                .collect::<Vec<_>>();
            Some(Intervention::Split(id.parse().ok()?, steps))
        }
        "next" => Some(Intervention::Next(rest.parse().ok()?)),
        "done" => Some(Intervention::Done(rest.parse().ok()?)),
        "remove" => Some(Intervention::Remove(rest.parse().ok()?)),
        _ => None,
    }
}

impl App {
    pub(super) fn priority_scope(&self) -> Workflow {
        if self.agent_running {
            self.lifecycle.snapshot.clone()
        } else {
            self.session.workflow_snapshot()
        }
    }

    fn progress_text(&self) -> String {
        let words = self.strings.lang.lifecycle();
        let task = if self.agent_running || self.awaiting_plan {
            let status = if self.pending.is_some() || self.awaiting_plan {
                TaskStatus::AwaitingApproval
            } else if self.verification.running {
                TaskStatus::Verifying
            } else {
                TaskStatus::Running
            };
            let todos = self.todos.as_ref().map(|s| s.items()).unwrap_or_default();
            Some(
                self.lifecycle
                    .snapshot
                    .live_progress(&todos, status, self.session.task_usage()),
            )
        } else {
            self.session.task_progress()
        };
        let mut text = task
            .as_ref()
            .map(|task| self.strings.lang.task_summary(task))
            .unwrap_or_else(|| words.idle.into());
        let limits = self.session.task_limits();
        text.push_str(&format!(
            "\n{} {} · {} {}",
            words.run_limit,
            self.session.max_turns(),
            words.chain_limit,
            self.auto.max_turns
        ));
        if let Some((phase, elapsed)) = self.session.model_activity() {
            text.push('\n');
            text.push_str(&self.strings.lang.model_activity(phase, elapsed.as_secs()));
        }
        let usage = self.session.task_usage();
        let timing = usage.timing;
        if timing.attempts > 0 {
            text.push('\n');
            text.push_str(&crate::i18n::fill(
                words.model_wait,
                &[
                    &timing.wait_ms,
                    &timing.first_ms,
                    &timing.reasoning_ms,
                    &timing.max_gap_ms,
                ],
            ));
        }
        let effort = self.session.effort();
        if effort.last_reason.is_some() {
            text.push('\n');
            text.push_str(&crate::i18n::fill(
                words.effort,
                &[&effort.minimal, &effort.low, &effort.medium, &effort.high],
            ));
        }
        let c = usage.coding;
        if c.reads > 0 || c.successful_edits > 0 || c.edit_failures.total() > 0 {
            text.push('\n');
            text.push_str(&crate::i18n::fill(
                words.coding_stats,
                &[
                    &c.reads,
                    &c.repeated_reads,
                    &c.successful_edits,
                    &c.edit_failures.total(),
                    &c.read_tokens_saved,
                ],
            ));
        }
        if limits.tokens > 0 {
            text.push_str(&format!("\n{}  {}", words.limit, limits.tokens));
        }
        if self.lifecycle.pending.is_some() {
            text.push_str(&format!("\n{}", words.waiting));
        }
        text
    }

    fn control_note(&mut self, line: String) {
        if self.pending.is_some() {
            self.lifecycle.approval_note = Some(line.replace('\n', " · "));
        } else {
            self.lines.push(ChatLine::System(line));
            self.jump_to_bottom();
        }
    }

    pub(super) fn lifecycle_command(&mut self, cmd: &str, args: &str) {
        let args = args.trim();
        let words = self.strings.lang.lifecycle();
        if cmd == "progress" && args.is_empty() {
            self.control_note(self.progress_text());
            return;
        }
        let action = match cmd {
            "pause" if args.is_empty() => Some(if self.verification.running {
                Intervention::PauseVerification
            } else {
                Intervention::Pause
            }),
            "stop" if args.is_empty() => Some(Intervention::Stop),
            "todo" if args.is_empty() => {
                let list = self
                    .todos
                    .as_ref()
                    .and_then(|t| baiji_harness::todo_section(&t.items()))
                    .unwrap_or_else(|| words.todo_usage.into());
                self.control_note(list);
                return;
            }
            "todo" => parse_todo(args),
            "goal" => Some(Intervention::Goal(
                args.strip_prefix("edit ").unwrap_or(args).trim().to_owned(),
            )),
            _ => None,
        };
        let Some(action) = action else {
            self.control_note(
                if cmd == "todo" {
                    words.todo_usage
                } else {
                    words.usage
                }
                .into(),
            );
            return;
        };
        if !matches!(
            action,
            Intervention::Pause | Intervention::PauseVerification | Intervention::Stop
        ) && self.priority_scope().stages_active()
        {
            self.control_note(self.strings.lang.stages_locked().into());
            return;
        }
        if self.lifecycle.pending.is_some() && action != Intervention::Stop {
            self.control_note(words.waiting.into());
            return;
        }
        let items = self.todos.as_ref().map(|s| s.items()).unwrap_or_default();
        if matches!(action, Intervention::Split(..))
            && (self.plan_mode || !self.priority_scope().allows_split())
        {
            self.control_note(words.invalid.into());
            return;
        }
        if let Intervention::Next(id) = &action
            && !self.priority_scope().can_prioritize(*id)
        {
            self.control_note(words.invalid.into());
            return;
        }
        if let Err(error) = action.validate(&items) {
            self.control_note(format!("{} · {error}", words.invalid));
            return;
        }
        if self.agent_running {
            if !self.verification.conversation && !self.verification.running {
                self.control_note(self.strings.cmd_blocked_running.into());
                return;
            }
            self.lifecycle.pending = Some(action);
            self.control.cancel.cancel();
            self.dismiss_pending(ConfirmationDecision::Deny("task intervention".into()));
            self.control_note(words.waiting.into());
        } else {
            self.commit_intervention(action, false);
        }
    }

    fn commit_intervention(&mut self, action: Intervention, running: bool) {
        let edit = matches!(
            action,
            Intervention::Add(_)
                | Intervention::Edit(..)
                | Intervention::Next(_)
                | Intervention::Split(..)
                | Intervention::Done(_)
                | Intervention::Remove(_)
        );
        match self.session.intervene(action, running) {
            Ok(()) => {
                self.awaiting_plan = false;
                self.verification.last = None;
                if edit {
                    let items = self.todos.as_ref().map(|s| s.items()).unwrap_or_default();
                    self.control_note(
                        baiji_harness::todo_section(&items)
                            .unwrap_or_else(|| self.strings.lang.lifecycle().no_todos.into()),
                    );
                }
                self.control_note(self.progress_text());
            }
            Err(error) => self.task_error(error),
        }
    }

    pub(super) fn finish_intervention(&mut self) -> bool {
        let Some(action) = self.lifecycle.pending.take() else {
            return false;
        };
        self.verification.conversation = false;
        self.dismiss_pending(ConfirmationDecision::Deny("task ended".into()));
        self.commit_intervention(action, true);
        self.restore_steering_draft();
        true
    }

    pub(super) fn restore_steering_draft(&mut self) {
        let unsent = self.control.steering.drain();
        if !unsent.is_empty() {
            self.input.move_buffer_end();
            if !self.input.is_empty() {
                self.input.insert_newline();
            }
            self.input.insert_str(&unsent.join("\n\n"));
            self.control_note(self.strings.lang.lifecycle().retained.into());
        }
    }

    // After '/' the approval dialog captures an entire command. In particular
    // the 'a' in /pause and the 'y' in text must never grant an approval.
    pub(super) fn approval_command_key(&mut self, key: KeyEvent) -> bool {
        if let Some(input) = &mut self.lifecycle.approval_input {
            match key.code {
                KeyCode::Esc => self.lifecycle.approval_input = None,
                KeyCode::Enter => {
                    let line = input.text().to_owned();
                    self.lifecycle.approval_input = None;
                    if let Some(("permissions", args)) = split_slash(&line) {
                        self.permissions_command(args);
                    } else if let Some((cmd, args)) = split_slash(&line).filter(|(c, _)| local(c)) {
                        self.lifecycle_command(cmd, args);
                    } else {
                        self.lifecycle.approval_note =
                            Some(self.strings.lang.lifecycle().usage.into());
                    }
                }
                _ => {
                    Self::edit_key(input, key);
                }
            }
            return true;
        }
        if key.code == KeyCode::Char('/') {
            let mut input = InputBuffer::new();
            input.set("/");
            self.lifecycle.approval_input = Some(input);
            self.lifecycle.approval_note = None;
            return true;
        }
        false
    }

    pub(crate) fn approval_command(&self) -> Option<String> {
        self.lifecycle
            .approval_input
            .as_ref()
            .map(|input| format!("{}▏", input.text()))
            .or_else(|| self.lifecycle.approval_note.clone())
    }
}
