//! Opt-in desktop protocol. Project the durable task, never the prompt, notes,
//! file contents, command output or approval grants.
use super::{
    Server, run_event_line,
    wire::{self, Action, RunStart},
};
use baiji_agent::AgentEvent;
use baiji_app::{
    Intervention, RunLease, SessionManager, TaskProgress, TaskStatus, VerificationSummary,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) fn status(backend: &dyn super::Backend, params: &Value) -> Value {
    let mut info = backend.status().to_json();
    if params["protocolVersion"] == 2 {
        info["protocolVersion"] = json!(2);
        info["favoriteModels"] = json!(backend.favorite_models());
        info["capabilities"] = json!([
            "fileChange",
            "progress",
            "verification",
            "run/pause",
            "run/resume",
            "run/verify",
            "session/list",
            "session/get",
            "model"
        ]);
    }
    info
}

fn verification(v: &VerificationSummary) -> Value {
    json!({"status": v.status, "passed": v.passed, "planned": v.planned, "files": v.files,
        "casesPassed":v.cases_passed,"casesPlanned":v.cases_planned,
        "behaviorPassed":v.behavior_passed, "behaviorPlanned":v.behavior_planned,
        "lines": v.lines, "failure": v.failure, "durationMs": v.duration_ms})
}

fn progress(p: &TaskProgress) -> Value {
    let restart_checks = p.blocker == Some(baiji_app::TaskBlock::Verification)
        && matches!(p.status, TaskStatus::Paused | TaskStatus::Interrupted);
    let (quality, next_action) = p.assessment();
    let delivery=p.delivery.as_ref().map(|d|json!({"current":d.current,"ready":d.ready,"completed":d.completed,"total":d.total,"reviewedFiles":d.reviewed_files,"plannedFiles":d.planned_files}));
    json!({"delivery":delivery,"openQuestions":p.open_questions,"nextId":p.next_id,"nextParentId":p.next_parent_id,"quality":quality,"nextAction":next_action,"unresolvedEdits":p.unresolved_edits,"status":p.status, "turns":p.turns, "tokens":p.tokens, "estimated":p.estimated,
        "done":p.done, "total":p.total, "blocker":p.blocker,
        "canResume":p.can_continue && !restart_checks, "restartChecks":restart_checks,
        "verification":p.verification.as_ref().map(verification)})
}

impl Server {
    pub(super) fn sessions(self: &Arc<Self>, id: Value, params: &Value, list: bool) {
        let Some(cwd) = wire::non_empty_str(params, "cwd").and_then(wire::existing_absolute_dir)
        else {
            return self.send(wire::error_response(
                &id,
                wire::INVALID_PARAMS,
                "invalid cwd",
            ));
        };
        let key = wire::non_empty_str(params, "sessionId").map(str::to_owned);
        if !list && key.is_none() {
            return self.send(wire::error_response(
                &id,
                wire::INVALID_PARAMS,
                "missing sessionId",
            ));
        }
        let Some(library) = self.backend.session_library(&cwd) else {
            return self.send(wire::error_response(
                &id,
                wire::METHOD_NOT_FOUND,
                "no session store",
            ));
        };
        let Ok(slot) = self.query_slots.clone().try_acquire_owned() else {
            return self.send(wire::error_response(
                &id,
                wire::RUN_START_FAILED,
                "session queries busy",
            ));
        };
        let server = self.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let line = if list {
                match library.catalog("", &CancellationToken::new()) {
                    Ok(catalog) => {
                        let sessions: Vec<_> = catalog
                            .sessions
                            .into_iter()
                            .filter(|m| {
                                m.project.as_deref() == library.project()
                                    && !catalog.labels.get(&m.id).is_some_and(|l| l.archived)
                            })
                            .map(|m| {
                                json!({"sessionId":m.id, "createdAt":m.created_at,
                                "busy":server.runs.session_busy(&m.id)})
                            })
                            .collect();
                        wire::response(&id, json!({"sessions":sessions}))
                    }
                    Err(_) => {
                        wire::error_response(&id, wire::RUN_START_FAILED, "cannot list sessions")
                    }
                }
            } else {
                let key = key.expect("validated sessionId");
                // Replay maps a running task to interrupted. Never report that
                // recovery state while this server still owns the run.
                match library.summary(&key) {
                    Ok(s) if s.meta.project.as_deref() == library.project() => {
                        let live = server.runs.session_busy(&key)
                            || s.task.as_ref().is_some_and(|p| {
                                matches!(p.status, TaskStatus::Running | TaskStatus::Verifying)
                            });
                        wire::response(
                            &id,
                            json!({"sessionId":key,"busy":live,
                            "task": if live {None} else {s.task.as_ref().map(progress)}}),
                        )
                    }
                    _ => wire::error_response(
                        &id,
                        wire::SESSION_NOT_FOUND,
                        "session unavailable for this project",
                    ),
                }
            };
            server.send(line);
        });
    }

    pub(super) fn pause(&self, id: &Value, params: &Value) {
        match wire::parse_run_id(params) {
            Ok(key) => self.runs.pause(&key, |accepted| {
                self.send(wire::response(id, json!({"accepted":accepted})))
            }),
            Err(e) => self.send(wire::error_response(id, wire::INVALID_PARAMS, &e)),
        }
    }

    pub(super) fn emit_task(
        &self,
        start: &RunStart,
        session: &SessionManager,
        task: &TaskProgress,
    ) {
        let route = session.routing_report().and_then(|report| report.selected);
        let base = session.provider();
        let model = route
            .as_ref()
            .map_or_else(|| base.model(), |d| d.model.as_str());
        let timing = session.task_usage().timing;
        let effort = session.effort();
        self.send(run_event_line(
            &start.run_id,
            json!({"type":"progress","task":progress(task),"model":model,
                "effort":{"minimal":effort.minimal,"low":effort.low,"medium":effort.medium,"high":effort.high,"lastReason":effort.last_reason},
                "modelTiming":{"attempts":timing.attempts,"waitMs":timing.wait_ms,"firstMs":timing.first_ms,
                    "reasoningMs":timing.reasoning_ms,"textMs":timing.text_ms,"toolInputMs":timing.tool_input_ms,
                    "finishMs":timing.finish_ms,"maxGapMs":timing.max_gap_ms,"toolBatchesMs":timing.tool_batches_ms,
                    "timeouts":timing.timeouts,"lastTimeout":timing.last_timeout,"timeoutPhase":timing.timeout_phase}}),
        ));
    }

    pub(super) async fn finalize(
        &self,
        start: &RunStart,
        session: &SessionManager,
        lease: &RunLease,
        mut terminal: AgentEvent,
        verifying: &std::sync::atomic::AtomicBool,
    ) -> Value {
        let manual = start.desktop.action == Some(Action::Verify);
        let check = manual
            || (session.verification().automatic
                && session
                    .change_history()
                    .is_some_and(|h| h.task_file_count() > 0)
                && session
                    .task_progress()
                    .is_some_and(|p| p.status == TaskStatus::Completed));
        let mut checked = false;
        if check
            && matches!(terminal, AgentEvent::RunCompleted { .. })
            && !lease.control().cancel.is_cancelled()
        {
            verifying.store(true, std::sync::atomic::Ordering::Release);
            lease.enable_pause();
            let notify = |value: Value| self.send(run_event_line(&start.run_id, value));
            notify(json!({"type":"verification","status":"checking"}));
            let report = session
                .verify(manual, None, &lease.control().cancel, |_| {
                    std::future::ready(())
                })
                .await;
            checked = true;
            let mut event = verification(&report.summary());
            event["type"] = json!("verification");
            event["mutantsPlanned"] = json!(report.plan.mutant_count());
            event["mutantsDetected"] = json!(report.mutants_detected());
            if let Some(c) = report.plan.coverage {
                event["ruleCoverage"] = json!({"required":c.required,"matched":c.matched,"changed":c.changed,
                    "directRules":c.direct_rules,"downstreamRules":c.downstream_rules});
            }
            notify(event);
            if report.status == baiji_app::verification::Status::Interrupted {
                terminal = AgentEvent::Interrupted;
            }
        }
        let intervention = lease.finish_intervention();
        let paused = matches!(intervention, Some(Intervention::Pause));
        let stopped = matches!(intervention, Some(Intervention::Stop));
        let action =
            if checked && (paused || (!stopped && matches!(terminal, AgentEvent::Interrupted))) {
                Some(Intervention::PauseVerification)
            } else {
                intervention
            };
        if let Some(action) = action
            && session.intervene(action, true).is_err()
        {
            return json!({"type":"failed","error":"cannot save task checkpoint"});
        }
        if let Some(task) = session.task_progress() {
            self.emit_task(start, session, &task);
        }
        if paused {
            return json!({"type":"paused","restartChecks":checked});
        }
        if stopped {
            return json!({"type":"cancelled"});
        }
        super::events::run_event(&terminal).expect("terminal event")
    }
}
