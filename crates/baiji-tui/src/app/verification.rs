//! Verification runs after the final conversation in a task. It has an
//! independent completion event, so a check cannot start todo continuation.
use super::{App, ChatLine, UiEvent};
use baiji_app::verification::{Report, Status};
use tokio::sync::mpsc;

#[derive(Default)]
pub(super) struct State {
    pub automatic: bool,
    pub running: bool,
    pub conversation: bool,
    pub denied: bool,
    pub attempted: bool,
    pub repairs: u8,
    pub repair_turns: u32,
    pub last: Option<Report>,
}

impl App {
    pub(super) fn remaining_repairs(&self) -> u32 {
        self.session.verification().remaining_repair_turns(
            self.verification.repair_turns,
            self.auto.max_turns.saturating_sub(self.auto_turns),
        )
    }

    fn verification_history(&mut self, compare: bool) {
        let lang = self.strings.lang;
        let h = lang.histories();
        let workflow = self.session.workflow_snapshot();
        let entries = workflow.verification_history();
        let mut rows = Vec::new();
        if compare && entries.len() >= 2 {
            let a = &entries[entries.len() - 2];
            let b = &entries[entries.len() - 1];
            let count = b.passed as i128 - a.passed as i128;
            let ms = b.duration_ms as i128 - a.duration_ms as i128;
            rows.push(crate::i18n::fill(
                h.compare,
                &[&format!("{count:+}"), &format!("{ms:+}")],
            ));
            rows.push(
                if a.plan_id.is_some() && a.plan_id == b.plan_id {
                    h.same
                } else {
                    h.different
                }
                .into(),
            );
            rows.push(format!("{} → {}", lang.result_line(a), lang.result_line(b)));
        } else if entries.is_empty() {
            rows.push(lang.verification().empty.into());
        } else {
            rows.push(h.verification.to_owned());
            for (i, report) in entries.iter().enumerate().rev() {
                rows.push(format!("#{}  {}", i + 1, lang.result_line(report)));
            }
        }
        self.verification_note(rows.join("\n"));
    }

    pub(super) fn workspace_changed(&mut self) {
        if let Err(error) = self.session.invalidate_verification() {
            self.task_error(error);
        }
    }

    fn verification_note(&mut self, text: impl Into<String>) {
        self.lines.push(ChatLine::System(text.into()));
        self.scroll_to_bottom();
    }

    fn print_report(&mut self, report: &Report) {
        let s = self.strings.lang.verification();
        for check in &report.checks {
            let flag = if check.status.is_error() {
                "✗"
            } else {
                "✓"
            };
            self.verification_note(format!(
                "{flag} {} · {} · {} ms",
                check.command,
                check.status.as_str(),
                check.duration_ms
            ));
            if let Some(location) = &check.location {
                self.verification_note(format!("→ {location}"));
            }
            if !check.detail.is_empty() {
                self.verification_note(check.detail.clone());
            }
        }
        let label = match report.status {
            Status::Passed => s.passed,
            Status::Failed => s.failed,
            Status::Unverified => s.unverified,
            Status::Blocked => s.blocked,
            Status::Interrupted => s.interrupted,
        };
        let mut parts = vec![label.to_owned()];
        if let Some(kind) = report.failure() {
            parts.push(self.strings.lang.class(kind).into());
        }
        if !report.plan.project.is_empty() {
            parts.push(report.plan.project.clone());
        }
        if !report.plan.commands.is_empty() {
            parts.push(format!(
                "{}/{}",
                report.passed(),
                report.plan.commands.len()
            ));
        }
        if let Some(c) = report.plan.coverage {
            parts.push(self.strings.lang.rule_coverage(c));
        }
        if report.plan.mutant_count() > 0 {
            parts.push(
                self.strings
                    .lang
                    .mutation_summary(report.mutants_detected(), report.plan.mutant_count()),
            );
        }
        if report.plan.case_count() > 0 {
            parts.push(
                self.strings
                    .lang
                    .case_counts(report.cases_passed(), report.plan.case_count()),
            );
            if report.plan.missing_runner() {
                parts.push(self.strings.lang.runner_hint().into());
            }
        }
        if report.plan.behavior_checks() > 0 {
            parts.push(format!(
                "JSON {}/{}",
                report.behavior_passed(),
                report.plan.behavior_checks()
            ));
        }
        if let Some((adds, dels)) = report.lines {
            parts.push(format!("+{adds} -{dels}"));
        }
        if report.files > 0 {
            parts.push(crate::i18n::fill(s.files, &[&report.files]));
        }
        if !report.reason.is_empty() {
            parts.push(report.reason.clone());
        }
        self.verification_note(parts.join(" · "));
    }

    pub(super) fn verify_command(&mut self, args: &str, tx: &mpsc::Sender<UiEvent>) {
        let s = self.strings.lang.verification();
        if self.agent_running {
            self.verification_note(self.strings.cmd_blocked_running);
            return;
        }
        match args.trim() {
            "on" | "off" => {
                self.verification.automatic = args.trim() == "on";
                self.verification_note(if self.verification.automatic {
                    s.on
                } else {
                    s.off
                });
            }
            "history" | "compare" => self.verification_history(args == "compare"),
            "budget" => {
                let settings = self.session.verification();
                self.verification_note(crate::i18n::fill(
                    self.strings.lang.histories().budget,
                    &[
                        &settings.repairs,
                        &settings.repair_turns,
                        &self.auto.max_turns,
                    ],
                ));
            }
            "affected" | "scope"
                if self
                    .session
                    .change_history()
                    .is_none_or(|h| h.task_file_count() == 0) =>
            {
                self.verification_note(self.strings.lang.histories().no_changes);
            }
            "last" => {
                if let Some(report) = self.verification.last.take() {
                    self.print_report(&report);
                    self.verification.last = Some(report);
                } else if let Some(saved) = self
                    .session
                    .workflow_snapshot()
                    .verification_history()
                    .last()
                {
                    self.verification_note(self.strings.lang.saved_check(saved));
                } else {
                    self.verification_note(s.empty);
                }
            }
            "plan" | "scope" => {
                self.verification_note(if self.verification.automatic {
                    s.on
                } else {
                    s.off
                });
                match self.session.verification_plan(args == "plan") {
                    Ok(plan) if plan.commands.is_empty() && plan.coverage.is_none() => {
                        self.verification_note(s.unverified)
                    }
                    Ok(plan) => self.verification_note(format!(
                        "{}{}\n{}",
                        plan.project,
                        plan.coverage.map_or(String::new(), |c| format!(
                            " · {}",
                            self.strings.lang.rule_coverage(c)
                        )),
                        plan.commands
                            .iter()
                            .enumerate()
                            .map(|(i, cmd)| if plan.expects_json(i) {
                                format!("[JSON] {cmd}")
                            } else {
                                cmd.clone()
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    )),
                    Err(e) => self.verification_note(format!("{} · {e}", s.blocked)),
                }
            }
            "" | "affected" if self.plan_mode => self.verification_note(s.plan),
            "" | "affected" => self.spawn_verification(true, args == "affected", tx),
            _ => self.verification_note(s.usage),
        }
    }

    pub(super) fn after_task(&mut self, completed: bool, tx: &mpsc::Sender<UiEvent>) {
        if self.agent_running || !self.verification.conversation {
            return;
        }
        self.verification.conversation = false;
        if self
            .session
            .task_progress()
            .is_some_and(|p| p.phase == Some(baiji_harness::SpecPhase::Draft))
        {
            return;
        }
        let count = self
            .session
            .change_history()
            .map_or(0, |h| h.task_file_count());
        if let Some(progress) = self.session.task_progress()
            && progress.unresolved_edits > 0
        {
            if let Some(hint) = self.strings.lang.recovery_hint(&progress) {
                self.verification_note(hint);
            }
            return;
        }
        if count == 0 && !self.verification.attempted && self.verification.repairs == 0 {
            return;
        }
        let stopped = if self.control.cancel.is_cancelled() || self.run_interrupted {
            Some(Status::Interrupted)
        } else if self.verification.denied {
            Some(Status::Blocked)
        } else if count == 0
            || !completed
            || self.plan_mode
            || !self.verification.automatic
            || !self.control.steering.is_empty()
        {
            Some(Status::Unverified)
        } else {
            None
        };
        if let Some(status) = stopped {
            let report = Report::stopped(status, count, "");
            if let Err(error) = self.session.save_verification_summary(&report) {
                self.task_error(error);
            }
            self.print_report(&report);
            self.verification.last = Some(report);
        } else {
            self.spawn_verification(false, true, tx);
        }
    }

    fn spawn_verification(&mut self, manual: bool, affected: bool, tx: &mpsc::Sender<UiEvent>) {
        self.lifecycle.snapshot = self.session.workflow_snapshot();
        self.verification.running = true;
        self.agent_running = true;
        let session = self.session.clone();
        let cancel = self.control.next_run().cancel;
        let tx = tx.clone();
        let previous = if !manual && self.verification.repairs > 0 {
            self.verification.last.as_ref().map(|r| r.plan.clone())
        } else {
            None
        };
        tokio::spawn(async move {
            use futures::FutureExt;
            let checks = session.verify(!affected, previous.as_ref(), &cancel, |cmd| {
                let tx = tx.clone();
                async move {
                    let _ = tx.send(UiEvent::Verifying(cmd)).await;
                }
            });
            let result = std::panic::AssertUnwindSafe(checks)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Report::stopped(Status::Blocked, 0, "verification error"));
            let _ = tx
                .send(UiEvent::Verified {
                    manual,
                    report: result,
                })
                .await;
        });
    }

    pub(super) fn finish_verification(
        &mut self,
        manual: bool,
        mut report: Report,
        tx: &mpsc::Sender<UiEvent>,
    ) {
        self.agent_running = false;
        self.verification.running = false;
        self.spawn_dirty_refresh();
        if self.finish_intervention() {
            return;
        }
        if self.control.cancel.is_cancelled() {
            report.status = Status::Interrupted;
        }
        self.print_report(&report);
        let limit = self.session.verification().repairs;
        let previous = if self.verification.repairs > 0 {
            self.verification.last.as_ref()
        } else {
            None
        };
        let strategy = report.strategy(previous);
        let request = report.repair_after(self.verification.repairs, limit, previous);
        self.verification.last = Some(report);
        if !manual
            && !self.plan_mode
            && self.remaining_repairs() > 0
            && self.control.steering.is_empty()
            && let Some(request) = request
        {
            self.verification.repairs += 1;
            if let Some(strategy) = strategy {
                self.verification_note(self.strings.lang.repair_strategy(strategy));
            }
            self.verification_note(crate::i18n::fill(
                self.strings.lang.verification().repair,
                &[&self.verification.repairs, &limit],
            ));
            self.spawn_action(request.into(), tx.clone());
        }
    }
}
