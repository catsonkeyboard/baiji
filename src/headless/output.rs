//! One report per CLI invocation, including preparation failures and all
//! automatic continuation / repair runs. Only finish() publishes a result.
mod destination;
mod failure;
use anyhow::Result;
use baiji_agent::{AgentEvent, TaskUsage};
use baiji_app::{
    SessionManager,
    changes::Selection,
    verification::{Report, file_line_counts},
};
use destination::Destination;
use failure::failure;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    process::ExitCode,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const TOOL_LIMIT: usize = 1024;

use baiji_app::redact::Secret;

#[derive(Default, PartialEq, Eq)]
enum Format {
    #[default]
    Plain,
    File,
    Json,
    Stream,
    #[cfg(test)]
    Quiet,
}

pub struct Output {
    format: Format,
    target: Option<Destination>,
    start: Instant,
    pub cancel: CancellationToken,
    pub stage: &'static str,
    pub exit: i32,
    task_id: String,
    session_id: Option<String>,
    model: Option<String>,
    vendor: Option<String>,
    routing: Option<baiji_app::routing::Report>,
    secret: Secret,
    seq: u64,
    runs: u32,
    turn: u32,
    turns: u32,
    retries: u32,
    resets: u32,
    repairs: u32,
    tools: Vec<Value>,
    tool_count: usize,
    denied: usize,
    pub(super) unresolved_edits: usize,
    failed: usize,
    usage: TaskUsage,
    effort: baiji_agent::runtime::EffortUsage,
    subagents: Option<Value>,
    accounting: Option<Value>,
    changes: Vec<Value>,
    changes_complete: bool,
    workflow: Value,
    checks: Vec<Value>,
    answer: Option<String>,
    broken: bool,
    pub exhausted: bool,
}

impl Output {
    pub fn new(json: bool, stream: bool, file: bool) -> Self {
        let format = if stream {
            Format::Stream
        } else if json {
            Format::Json
        } else if file {
            Format::File
        } else {
            Format::Plain
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Self {
            format,
            target: None,
            start: Instant::now(),
            cancel: CancellationToken::new(),
            stage: "arguments",
            exit: 0,
            task_id: format!("task_{now:x}_{:x}", std::process::id()),
            session_id: None,
            model: None,
            vendor: None,
            routing: None,
            secret: Secret::default(),
            seq: 0,
            runs: 0,
            turn: 0,
            turns: 0,
            retries: 0,
            resets: 0,
            repairs: 0,
            tools: vec![],
            tool_count: 0,
            denied: 0,
            unresolved_edits: 0,
            failed: 0,
            usage: TaskUsage::default(),
            effort: Default::default(),
            subagents: None,
            accounting: None,
            changes: vec![],
            changes_complete: true,
            workflow: Value::Null,
            checks: vec![],
            answer: None,
            broken: false,
            exhausted: false,
        }
    }

    #[cfg(test)]
    pub fn quiet() -> Self {
        let mut output = Self::new(false, false, false);
        output.format = Format::Quiet;
        output
    }

    pub fn structured(&self) -> bool {
        matches!(self.format, Format::Json | Format::Stream)
    }
    pub fn diagnostics(&self) -> bool {
        matches!(self.format, Format::Plain | Format::File)
    }
    pub fn text(&self) -> bool {
        self.format == Format::Plain
    }
    pub fn prepare(&mut self, file: Option<&str>) -> Result<()> {
        self.stage = "output";
        self.target = file.map(Destination::prepare).transpose()?;
        Ok(())
    }

    pub fn bind(
        &mut self,
        session: &SessionManager,
        settings: &baiji_app::RuntimeSettings,
        images: bool,
    ) {
        if self.text() {
            return;
        }
        self.session_id = session.info().map(|v| v.meta.id);
        self.secret = Secret::new(&settings.api_key);
        self.model = settings.model.as_ref().map(|s| self.secret.clean(s));
        self.vendor = Some(settings.vendor.clone());
        if let Some(first) = session.route_destination(session.route_purpose(images)) {
            self.model = Some(self.secret.clean(&first.model));
            self.vendor = Some(first.vendor);
        }
        self.emit(
            "task_started",
            json!({"model":self.model,"vendor":self.vendor,"plan":session.plan_mode()}),
        );
    }

    fn envelope(&mut self, kind: &str, mut body: Value) -> Value {
        self.seq += 1;
        body["schema_version"] = 1.into();
        body["type"] = kind.into();
        body["seq"] = self.seq.into();
        body["task_id"] = self.task_id.clone().into();
        body["session_id"] = json!(self.session_id);
        body["duration_ms"] = json!(self.start.elapsed().as_millis());
        body
    }

    fn emit(&mut self, kind: &str, mut body: Value) {
        if self.format != Format::Stream || self.broken {
            return;
        }
        if self.runs > 0 {
            body["run"] = self.runs.into();
            if self.turn > 0 {
                body["turn"] = self.turn.into();
            }
        }
        let line = self.envelope(kind, body);
        if stdout(&json_line(&line)).is_err() {
            self.broken = true;
            self.cancel.cancel();
        }
    }

    pub fn begin_run(&mut self, phase: &str) {
        self.stage = "runtime";
        self.runs += 1;
        self.turn = 0;
        self.answer = None;
        self.secret.flush();
        if phase == "repair" {
            self.repairs += 1;
        }
        self.emit("run_started", json!({"phase":phase}));
    }

    pub fn end_run(&mut self, answer: &str, cancelled: bool) {
        if !cancelled && (self.structured() || self.format == Format::File) {
            self.answer = Some(self.secret.clean(answer));
        }
        self.secret.flush();
        self.emit("run_finished", json!({"cancelled":cancelled}));
    }

    fn label(&self, name: &str) -> String {
        self.secret.clean(name).chars().take(256).collect()
    }

    pub fn agent(&mut self, event: AgentEvent) {
        if !self.structured() {
            return;
        }
        match event {
            AgentEvent::TurnStarted { turn } => {
                self.turn = turn;
                self.turns += 1;
                self.emit("turn_started", json!({}));
            }
            AgentEvent::TurnFinished { .. } => {
                let text = self.secret.flush();
                if !text.is_empty() {
                    self.emit("text_delta", json!({"text":text}));
                }
                self.emit("turn_finished", json!({}));
            }
            AgentEvent::TextDelta { text } if self.format == Format::Stream => {
                let text = self.secret.delta(&text);
                if !text.is_empty() {
                    self.emit("text_delta", json!({"text":text}));
                }
            }
            AgentEvent::StreamRestarted => {
                self.secret.flush();
                self.resets += 1;
                self.emit("text_reset", json!({}));
            }
            AgentEvent::RetryScheduled {
                attempt,
                kind,
                delay_ms,
            } => {
                self.retries += 1;
                self.emit(
                    "retry",
                    json!({"attempt":attempt,"code":kind,"delay_ms":delay_ms}),
                );
            }
            AgentEvent::UsageReported {
                input_tokens,
                output_tokens,
            } => {
                self.emit(
                    "usage",
                    json!({"input_tokens":input_tokens,"output_tokens":output_tokens}),
                );
            }
            AgentEvent::ToolStarted { id, name, .. } => {
                self.emit(
                    "tool_started",
                    json!({"call_id":self.label(&id),"name":self.label(&name)}),
                );
            }
            AgentEvent::ToolFinished {
                id,
                name,
                status,
                is_error,
                duration_ms,
                output,
                original_bytes,
                ..
            } => {
                self.tool_count += 1;
                self.denied += usize::from(status.is_denied());
                self.failed += usize::from(is_error);
                let detail = json!({"run":self.runs,"turn":self.turn,"call_id":self.label(&id),"name":self.label(&name),
                    "status":status.as_str(),"is_error":is_error,"tool_duration_ms":duration_ms,
                    "output_bytes":output.len(),"original_bytes":original_bytes});
                if self.tools.len() < TOOL_LIMIT {
                    self.tools.push(detail.clone());
                }
                self.emit("tool_finished", detail);
            }
            // Do not forward reasoning, tool arguments, outputs or raw failures.
            _ => {}
        }
    }

    pub fn checking(&mut self, index: usize) {
        self.stage = "verification";
        self.emit(
            "check_started",
            json!({"attempt":self.repairs+1,"index":index}),
        );
    }

    pub fn verified(&mut self, report: &Report, previous: Option<&Report>) {
        if !self.structured() {
            return;
        }
        let state = report.status.label();
        let checks:Vec<_>=report.checks.iter().enumerate().map(|(i,c)|json!({
            "location":c.location.as_ref().map(|l|json!({"path":self.secret.clean(&l.path),"line":l.line,"column":l.column})),
            "index":i+1,"spec_runner":report.plan.runs_cases(i),"spec_mutant":report.plan.runs_mutant(i),"expects_json":report.plan.expects_json(i),"command":(!report.plan.is_custom()).then(||self.secret.clean(&c.command)),
            "status":c.status.as_str(),"duration_ms":c.duration_ms,
        })).collect();
        let item = json!({"attempt":self.repairs+1,"status":state,"project":self.secret.clean(&report.plan.project),
            "plan_id":report.summary().plan_id.map(|n|format!("{n:016x}")),
            "mutants_planned":report.plan.mutant_count(),"mutants_detected":report.mutants_detected(),
            "cases_planned":report.plan.case_count(),"cases_passed":report.cases_passed(),
            "behavior_planned":report.plan.behavior_checks(),"behavior_passed":report.behavior_passed(),
            "custom":report.plan.is_custom(),"planned":report.plan.commands.len(),"passed":report.passed(),
            "files":report.files,"lines":report.lines.map(|(a,d)| json!({"added":a,"deleted":d})),
            "coverage":report.plan.coverage,
            "strategy":report.strategy(previous).map(|s|s.label()),
            "failure_kind":report.failure().map(|kind|kind.label()),"checks":checks});
        self.emit("verification_finished", json!({"verification":item}));
        self.checks.push(item);
    }

    pub fn collect(&mut self, session: &SessionManager) {
        if let Some(ledger) = session.usage_ledger()
            && ledger.enabled()
        {
            let budgets = ledger.budget_status();
            let cfg = ledger.settings();
            if self.structured() {
                self.accounting = Some(json!({
                    "currency":cfg.currency,"totals":ledger.totals(),"budget_scope":cfg.budget_scope,
                    "budgets":budgets.as_deref().unwrap_or_default(),"budget_unavailable":budgets.is_err(),
                    "dropped_records":ledger.dropped()
                }));
            } else {
                if ledger.dropped() > 0 {
                    eprintln!(
                        "Usage history incomplete. {} records could not be saved.",
                        ledger.dropped()
                    );
                }
                match budgets {
                    Ok(rows) => {
                        for b in rows.into_iter().filter(|b| b.notify()) {
                            eprintln!("Budget · {}", crate::usage::budget_line(&b, &cfg.currency));
                        }
                    }
                    Err(_) => eprintln!("Budget status unavailable."),
                }
            }
        }
        if !self.structured() {
            return;
        }
        self.routing = session.routing_report();
        if let Some(actual) = self.routing.as_ref().and_then(|r| r.selected.as_ref()) {
            self.model = Some(self.secret.clean(&actual.model));
            self.vendor = Some(actual.vendor.clone());
        }
        self.usage = session.task_usage();
        self.effort = session.effort();
        if let Some(runs) = session.subagent_runs() {
            let jobs = runs.snapshot();
            if !jobs.is_empty() {
                use baiji_app::subagent_runs::Decision;
                let total = baiji_app::subagent_runs::Summary::of(&jobs);
                let groups = |d| total.reviews.values().filter(|v| v.decision() == d).count();
                let (cap, charged, _) = runs.budget();
                let attempts=jobs.iter().map(|j|json!({
                    "focus_count":j.focus.len(),"max_turns":j.max_turns,"truncated":j.truncated,
                    "id":j.id,"batch":j.batch,"retry_of":j.retry_of,"status":j.state.name(),
                    "role":j.role.as_ref().map(|s|self.secret.clean(s)),
                    "model":j.model.as_ref().map(|s|self.secret.clean(s)),
                    "vendor":j.vendor.as_ref().map(|s|self.secret.clean(s)),
                    "turns":j.turn,"tool_count":j.tools,"retries":j.retries,
                    "duration_ms":j.elapsed.as_millis() as u64,"queued_ms":j.queued.as_millis() as u64,
                    "input_tokens":j.usage.input_tokens,"output_tokens":j.usage.output_tokens,
                    "estimated":j.usage.estimated,"failure":j.failure,
                })).collect::<Vec<_>>();
                self.subagents = Some(json!({
                    "reviews":{"confirmed":groups(Decision::Confirmed),"rejected":groups(Decision::Rejected),
                        "disputed":groups(Decision::Disputed),"inconclusive":groups(Decision::Inconclusive)},
                    "shared_files":total.overlaps.len(),"token_limit":cap,"budget_used":charged,
                    "completed":total.completed,"failed":total.failed,"cancelled":total.cancelled,"skipped":total.skipped,
                    "input_tokens":total.input,"output_tokens":total.output,"estimated":total.estimated,
                    "discarded":runs.discarded(),"attempts":attempts,
                }));
            }
        }
        if let Some(progress) = session.task_progress() {
            let (quality, next_action) = progress.assessment();
            self.workflow = json!({"status":progress.status,"blocker":progress.blocker,
                "next_id":progress.next_id,"next_parent_id":progress.next_parent_id,
                "delivery":progress.delivery,"open_questions":progress.open_questions,
                "spec_slug":progress.spec.as_deref().map(|s|self.secret.clean(s)),"spec_phase":progress.phase,
                "quality":quality,"next_action":next_action,"unresolved_edits":progress.unresolved_edits,
                "done":progress.done,"total":progress.total,"can_continue":progress.can_continue});
        }
        if let Some(history) = session.change_history() {
            match history.review(Selection::Task) {
                Ok(set) => {
                    self.changes_complete = !set.incomplete();
                    for file in set.files() {
                        let (added, deleted) = file_line_counts(file);
                        self.changes.push(json!({"path": self.secret.clean(file.path()),
                            "kind":if file.created(){"created"}else{"modified"},
                            "operations":file.operations(),"added":added,"deleted":deleted,"conflict":file.conflict()}));
                    }
                }
                Err(_) => self.changes_complete = false,
            }
        }
    }
}

fn json_line(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).expect("JSON values are serializable");
    bytes.push(b'\n');
    bytes
}

fn stdout(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

impl Output {
    fn terminal(&mut self, error: Value) -> Value {
        let status = match self.exit {
            0 => "completed",
            2 => "blocked",
            3 => "unverified",
            130 => "cancelled",
            _ => "failed",
        };
        let usage = self.usage;
        let mut result = json!({
            "status":status,"exit_code":self.exit,"error":error,
            "model":self.model,"vendor":self.vendor,"answer":self.answer,"task":self.workflow,
            "runs":self.runs,"turns":self.turns,"retries":self.retries,"stream_resets":self.resets,"repairs":self.repairs,
            "usage":{"effort":self.effort,"model_timing":usage.timing,"coding":usage.coding,"input_tokens":usage.input_tokens,"output_tokens":usage.output_tokens,
                "total_tokens":usage.tokens,"estimated":usage.estimated,
                "cache_read_tokens":usage.cache_read_tokens,"cache_write_tokens":usage.cache_write_tokens},
            "tools":self.tools,"tool_count":self.tool_count,"tools_truncated":self.tool_count>self.tools.len(),
            "denied_tools":self.denied,"failed_tools":self.failed,
            "changes":self.changes,"changes_complete":self.changes_complete,
            "verification":self.checks.last(),"verification_history":self.checks,
        });
        if let Some(accounting) = self.accounting.take() {
            result["accounting"] = accounting;
        }
        if let Some(children) = self.subagents.take() {
            result["subagents"] = children;
        }
        if let Some(report) = &self.routing {
            result["routing"] = json!(report);
        }
        self.envelope("result", result)
    }

    pub fn finish(mut self, result: Result<ExitCode>) -> Result<ExitCode> {
        if !self.structured() {
            if self.format == Format::File
                && result.is_ok()
                && self.exit != 130
                && let (Some(target), Some(answer)) = (self.target.as_ref(), self.answer.as_ref())
            {
                target.publish(answer.as_bytes())?;
            }
            return result;
        }
        if self.broken {
            self.exit = 1;
        } else if self.cancel.is_cancelled() {
            self.exit = 130;
            self.answer = None;
        } else if result.is_err() {
            self.exit = 1;
            self.answer = None;
        }
        let error = self.error(result.as_ref().err());
        let mut record = self.terminal(error);
        let mut line = json_line(&record);
        if let Some(target) = self.target.as_ref()
            && target.publish(&line).is_err()
        {
            self.exit = 1;
            record["status"] = "failed".into();
            record["exit_code"] = 1.into();
            record["error"] = failure("output", "output", None);
            line = json_line(&record);
        }
        // A closed pipe cannot receive a terminal record. Never retry an
        // ambiguous partial write, which would produce duplicate results.
        if self.broken || stdout(&line).is_err() {
            return Ok(ExitCode::FAILURE);
        }
        Ok(ExitCode::from(self.exit as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn redaction_handles_split_and_overlapping_prefixes_and_unicode() {
        let mut secret = Secret::new("abab界");
        let text = ["你a", "bab", "ab", "界x", "abab界"]
            .into_iter()
            .map(|t| secret.delta(t))
            .collect::<String>();
        assert_eq!(text, "你ab[REDACTED]x[REDACTED]");
        assert!(secret.flush().is_empty());
    }

    #[test]
    fn late_file_creation_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("result");
        let dest = Destination::prepare(file.to_str().unwrap()).unwrap();
        fs::write(&file, "other writer").unwrap();
        assert!(dest.publish(b"replacement").is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "other writer");
    }
}
