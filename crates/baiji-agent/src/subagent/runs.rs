//! A local, per-runtime view. The parent conversation still receives only
//! the final tool result. Never collect reasoning, tool arguments or tool bodies.
use super::AgentRole;
pub(crate) use super::review::id as review_id;
pub use super::review::{Decision, Votes};
use crate::runtime::pool::Pool;
use crate::{AgentEvent, EventSink, TaskBudget, TaskUsage, ToolOutput, ToolStatus};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const RETAIN: usize = 64;
const OUTPUT_BYTES: usize = 64 * 1024;
const REPLAY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Stopping,
    Completed,
    Failed,
    Cancelled,
    Denied,
    Skipped,
}
impl State {
    pub fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Stopping)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Denied => "denied",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    pub batch: u64,
    pub original: u64,
    pub retry_of: Option<u64>,
    pub role: Option<String>,
    pub title: String,
    pub focus: Vec<String>,
    pub review_id: Option<String>,
    pub model: Option<String>,
    pub vendor: Option<String>,
    pub state: State,
    pub turn: u32,
    pub max_turns: u32,
    pub tools: u32,
    pub current_tool: Option<String>,
    pub retries: u32,
    pub usage: TaskUsage,
    pub elapsed: Duration,
    pub queued: Duration,
    pub output: String,
    pub truncated: bool,
    pub failure: Option<&'static str>,
    pub retryable: bool,
}

#[derive(Default, Debug)]
pub struct Summary {
    pub attempts: usize,
    pub reviews: BTreeMap<(u64, String), Votes>,
    pub overlaps: BTreeMap<(u64, String), Vec<u64>>,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub active: usize,
    pub skipped: usize,
    pub input: u64,
    pub output: u64,
    pub estimated: bool,
}
impl Summary {
    /// Count only the latest attempt of each logical job, but include all
    /// attempts in token totals.
    pub fn of(jobs: &[Job]) -> Self {
        let mut total = Self {
            attempts: jobs.len(),
            ..Default::default()
        };
        let mut latest = BTreeMap::new();
        for j in jobs {
            total.input = total.input.saturating_add(j.usage.input_tokens);
            total.output = total.output.saturating_add(j.usage.output_tokens);
            total.estimated |= j.usage.estimated;
            latest
                .entry(j.original)
                .and_modify(|last: &mut &Job| {
                    if j.id > last.id {
                        *last = j
                    }
                })
                .or_insert(j);
        }
        for j in latest.values() {
            if let Some(id) = &j.review_id {
                total
                    .reviews
                    .entry((j.batch, id.clone()))
                    .or_default()
                    .observe(
                        (j.state == State::Completed && !j.truncated).then_some(j.output.as_str()),
                    );
            }
            for path in &j.focus {
                total
                    .overlaps
                    .entry((j.batch, path.clone()))
                    .or_default()
                    .push(j.id);
            }
            match j.state {
                State::Completed => total.completed += 1,
                State::Failed | State::Denied => total.failed += 1,
                State::Cancelled => total.cancelled += 1,
                State::Skipped => total.skipped += 1,
                _ => total.active += 1,
            }
        }
        total.overlaps.retain(|_, ids| ids.len() > 1);
        total
    }
}

/// A focus list is a coordination hint, never a permission or a path to open.
pub(crate) fn focus(args: &Value) -> Option<Vec<String>> {
    use std::path::{Component, Path, PathBuf};
    let Some(value) = args.get("focus") else {
        return Some(Vec::new());
    };
    let paths = value.as_array()?;
    if paths.is_empty() || paths.len() > 8 {
        return None;
    }
    let mut files = Vec::new();
    for path in paths {
        let path = path.as_str()?;
        if path.len() > 512
            || path.trim().is_empty()
            || path.contains(['\\', ':'])
            || path.chars().any(char::is_control)
        {
            return None;
        }
        let mut clean = PathBuf::new();
        for part in Path::new(path).components() {
            match part {
                Component::CurDir => {}
                Component::Normal(name) => clean.push(name),
                _ => return None,
            }
        }
        let name = clean.to_str()?.to_owned();
        if name.is_empty() {
            return None;
        }
        if !files.contains(&name) {
            files.push(name);
        }
    }
    Some(files)
}

struct Entry {
    job: Job,
    created: Instant,
    cancel: CancellationToken,
    meter: Arc<TaskBudget>,
    // Only an actually attempted model task can be retried. Never persist
    // the private input or use it as the public view of the task.
    replay: Option<(Value, Option<AgentRole>)>,
}

#[derive(Default)]
struct Records {
    next: u64,
    pool: Arc<Pool>,
    limit: Option<usize>,
    entries: BTreeMap<u64, Entry>,
    models: BTreeMap<String, String>,
    discarded: u64,
}

#[derive(Default, Clone)]
pub struct Runs(Arc<Mutex<Records>>);

fn short(text: &str, n: usize) -> String {
    text.chars()
        .take(n)
        .map(|c| {
            if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn role_name(args: &Value) -> Option<String> {
    args["agent"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| short(s, 128))
}

impl Runs {
    pub fn snapshot(&self) -> Vec<Job> {
        self.0
            .lock()
            .unwrap()
            .entries
            .values()
            .map(|e| {
                let mut j = e.job.clone();
                if j.state.active() {
                    j.elapsed = e.created.elapsed();
                    if j.state == State::Queued {
                        j.queued = j.elapsed;
                    }
                }
                j.usage = e.meter.usage();
                j
            })
            .collect()
    }
    pub fn discarded(&self) -> u64 {
        self.0.lock().unwrap().discarded
    }
    pub fn active_count(&self) -> usize {
        self.0
            .lock()
            .unwrap()
            .entries
            .values()
            .filter(|e| e.job.state.active())
            .count()
    }
    pub(super) fn configure_pool(&self, cap: u64) {
        self.0.lock().unwrap().pool = Pool::new(cap);
    }
    pub fn reset_budget(&self) {
        let mut s = self.0.lock().unwrap();
        s.pool = Pool::new(s.pool.cap);
    }
    /// Configured cap, charged tokens, and pending reservations.
    pub fn budget(&self) -> (u64, u64, u64) {
        self.0.lock().unwrap().pool.usage()
    }
    pub fn reset(&self) {
        let mut s = self.0.lock().unwrap();
        for e in s.entries.values() {
            if e.job.state.active() {
                e.cancel.cancel();
            }
        }
        s.entries.clear();
        s.models.clear();
        s.limit = None;
        s.discarded = 0;
        s.pool = Pool::new(s.pool.cap);
        // Keep monotonic IDs so a stale UI selection can never target a new job.
    }
    pub fn cancel(&self, id: u64) -> bool {
        let mut s = self.0.lock().unwrap();
        let Some(e) = s.entries.get_mut(&id) else {
            return false;
        };
        match e.job.state {
            State::Queued => {
                e.job.elapsed = e.created.elapsed();
                e.job.queued = e.job.elapsed;
                e.job.state = State::Cancelled;
            }
            State::Running => e.job.state = State::Stopping,
            _ => return false,
        }
        e.cancel.cancel();
        true
    }
    /// Additional per-session bound. The shared semaphore and the parent
    /// scheduler always remain authoritative.
    pub fn limit(&self) -> Option<usize> {
        self.0.lock().unwrap().limit
    }
    pub fn set_limit(&self, limit: Option<usize>) {
        self.0.lock().unwrap().limit = limit.map(|n| n.max(1));
    }

    pub fn model(&self, role: Option<&str>) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .models
            .get(role.unwrap_or(""))
            .cloned()
    }
    pub fn set_model(&self, role: Option<&str>, model: Option<&str>) {
        let mut s = self.0.lock().unwrap();
        let key = role.unwrap_or("");
        if let Some(m) = model {
            s.models.insert(key.to_owned(), m.to_owned());
        } else {
            s.models.remove(key);
        }
    }
    pub(crate) fn enqueue(&self, args: &Value, batch: Option<u64>) -> Ticket {
        let mut s = self.0.lock().unwrap();
        self.insert(&mut s, args, batch, None)
    }
    pub fn invalidate_changed_roles(&self, roles: &[AgentRole]) {
        let mut s = self.0.lock().unwrap();
        for e in s.entries.values_mut() {
            if let Some((_, Some(previous))) = &e.replay
                && !roles.contains(previous)
            {
                e.replay = None;
                e.job.retryable = false;
            }
        }
        s.models
            .retain(|name, _| name.is_empty() || roles.iter().any(|role| role.name == *name));
    }

    pub(crate) fn retry(
        &self,
        id: u64,
        role: impl FnOnce(&str) -> Option<AgentRole>,
    ) -> Option<(Ticket, Value)> {
        let mut s = self.0.lock().unwrap();
        let e = s.entries.get(&id)?;
        if e.job.state != State::Failed || !e.job.retryable {
            return None;
        }
        let (args, previous) = e.replay.as_ref()?;
        if let Some(old) = previous
            && role(&old.name).as_ref() != Some(old)
        {
            return None;
        }
        let (args, batch, original) = (args.clone(), e.job.batch, e.job.original);
        let previous = s.entries.get_mut(&id)?;
        previous.job.retryable = false;
        previous.replay = None;
        let t = self.insert(&mut s, &args, Some(batch), Some((id, original)));
        Some((t, args))
    }
    fn insert(
        &self,
        s: &mut Records,
        args: &Value,
        batch: Option<u64>,
        retry: Option<(u64, u64)>,
    ) -> Ticket {
        s.next += 1;
        let id = s.next;
        let cancel = CancellationToken::new();
        let meter = Arc::new(TaskBudget::child(&s.pool));
        let job = Job {
            id,
            batch: batch.unwrap_or(id),
            original: retry.map_or(id, |r| r.1),
            retry_of: retry.map(|r| r.0),
            role: role_name(args),
            focus: Vec::new(),
            review_id: review_id(args).map(str::to_owned),
            title: short(args["prompt"].as_str().unwrap_or(""), 240),
            model: None,
            vendor: None,
            state: State::Queued,
            turn: 0,
            max_turns: 0,
            tools: 0,
            current_tool: None,
            retries: 0,
            usage: Default::default(),
            elapsed: Duration::ZERO,
            queued: Duration::ZERO,
            output: String::new(),
            truncated: false,
            failure: None,
            retryable: false,
        };
        s.entries.insert(
            id,
            Entry {
                job,
                created: Instant::now(),
                cancel: cancel.clone(),
                meter: meter.clone(),
                replay: None,
            },
        );
        Ticket {
            id,
            cancel,
            meter,
            runs: self.clone(),
        }
    }
    fn trim(s: &mut Records) {
        while s.entries.len() > RETAIN {
            let Some(id) = s
                .entries
                .values()
                .find(|e| !e.job.state.active())
                .map(|e| e.job.id)
            else {
                break;
            };
            s.entries.remove(&id);
            s.discarded += 1;
        }
    }
}

pub(crate) struct Ticket {
    pub id: u64,
    pub cancel: CancellationToken,
    pub meter: Arc<TaskBudget>,
    runs: Runs,
}
impl Ticket {
    fn update(&self, f: impl FnOnce(&mut Entry)) {
        let mut s = self.runs.0.lock().unwrap();
        if let Some(entry) = s.entries.get_mut(&self.id)
            && entry.job.state.active()
        {
            f(entry)
        }
    }
    pub(super) fn start(
        &self,
        args: &Value,
        role: Option<&AgentRole>,
        max_turns: u32,
        replayable: bool,
    ) {
        self.update(|e| {
            let j = &mut e.job;
            if j.state != State::Queued {
                return;
            }
            j.state = State::Running;
            j.queued = e.created.elapsed();
            j.role = role_name(args);
            j.focus = focus(args).unwrap_or_default();
            j.review_id = review_id(args).map(str::to_owned);
            j.title = short(args["prompt"].as_str().unwrap_or(""), 240);
            j.max_turns = max_turns;
            if replayable
                && args.to_string().len() <= REPLAY_BYTES
                && role.is_none_or(|r| r.system_prompt.len() + r.description.len() <= REPLAY_BYTES)
            {
                e.replay = Some((args.clone(), role.cloned()));
            }
        });
    }
    pub(super) fn model(&self, provider: &dyn baiji_ai::Provider) {
        let (vendor, model) = provider.serving_model();
        self.update(|e| {
            e.job.vendor = Some(short(vendor, 100));
            e.job.model = Some(short(model, 256));
        });
    }
    pub(super) fn failure(&self, kind: &'static str) {
        self.update(|e| e.job.failure = Some(kind));
    }
    pub(crate) fn finish(&self, output: &ToolOutput) {
        let mut s = self.runs.0.lock().unwrap();
        if let Some(e) = s.entries.get_mut(&self.id)
            && e.job.state.active()
        {
            let j = &mut e.job;
            j.elapsed = e.created.elapsed();
            if j.state == State::Queued {
                j.queued = j.elapsed
            }
            j.current_tool = None;
            j.state = match output.status {
                ToolStatus::Success => State::Completed,
                ToolStatus::Cancelled => State::Cancelled,
                ToolStatus::Skipped => State::Skipped,
                status if status.is_denied() => State::Denied,
                _ => State::Failed,
            };
            if j.state == State::Completed {
                j.output.clear();
                j.truncated = output.original_bytes.is_some();
                append(j, &output.content);
            } else {
                j.output.clear();
                j.truncated = false;
            }
            j.retryable = j.state == State::Failed && j.failure.is_some() && e.replay.is_some();
            if !j.retryable {
                e.replay = None;
            }
        }
        Runs::trim(&mut s);
    }
    pub(crate) fn cancelled() -> ToolOutput {
        ToolOutput::err(
            "[Subagent cancelled] This subtask was stopped. Continue with the remaining results.",
        )
        .with_status(ToolStatus::Cancelled)
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.finish(&Self::cancelled());
    }
}

fn append(j: &mut Job, text: &str) {
    let n = text.floor_char_boundary(OUTPUT_BYTES.saturating_sub(j.output.len()).min(text.len()));
    j.output.push_str(&text[..n]);
    j.truncated |= n < text.len();
}

#[async_trait::async_trait]
impl EventSink for Ticket {
    async fn emit(&self, event: AgentEvent) {
        self.update(|e| {
            let j = &mut e.job;
            match event {
                AgentEvent::TurnStarted { turn } => {
                    j.turn = turn;
                    j.current_tool = None;
                    j.output.clear();
                    j.truncated = false;
                }
                AgentEvent::TextDelta { text } => append(j, &text),
                AgentEvent::StreamRestarted => {
                    j.output.clear();
                    j.truncated = false;
                }
                AgentEvent::ToolStarted { name, .. } => {
                    j.tools += 1;
                    j.current_tool = Some(short(&name, 96));
                }
                AgentEvent::ToolFinished { .. } => j.current_tool = None,
                AgentEvent::RetryScheduled { .. } => j.retries += 1,
                _ => {}
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn isolated_preview_discards_reasoning_raw_outputs_and_restarted_streams() {
        let runs = Runs::default();
        let args = json!({"prompt":"inspect"});
        let t = runs.enqueue(&args, None);
        t.start(&args, None, 8, true);
        t.emit(AgentEvent::TurnStarted { turn: 1 }).await;
        t.emit(AgentEvent::ReasoningDelta {
            text: "PRIVATE".into(),
        })
        .await;
        t.emit(AgentEvent::TextDelta {
            text: "partial".into(),
        })
        .await;
        assert_eq!(runs.snapshot()[0].output, "partial");
        t.emit(AgentEvent::StreamRestarted).await;
        t.emit(AgentEvent::ToolStarted {
            id: "1".into(),
            name: "read".into(),
            args: json!({"path":"SECRET"}),
        })
        .await;
        let row = &runs.snapshot()[0];
        assert!(row.output.is_empty());
        assert_eq!(row.current_tool.as_deref(), Some("read"));
        assert!(!format!("{row:?}").contains("SECRET"));
        t.emit(AgentEvent::TextDelta {
            text: "多".repeat(30_000),
        })
        .await;
        assert!(runs.snapshot()[0].truncated);
        drop(t);
        assert_eq!(runs.snapshot()[0].state, State::Cancelled);
        assert_eq!(runs.active_count(), 0);
    }

    #[test]
    fn overlap_is_per_batch_and_keeps_only_the_latest_attempt() {
        let runs = Runs::default();
        runs.configure_pool(500);
        let a = json!({"prompt":"a", "focus":["./src/first.rs","src/first.rs"]});
        let b = json!({"prompt":"b","focus":["src/first.rs","other.rs"]});
        let first = runs.enqueue(&a, None);
        first.start(&a, None, 2, true);
        first.finish(&ToolOutput::ok("ok"));
        let second = runs.enqueue(&b, Some(first.id));
        second.start(&b, None, 1, true);
        second.failure("turn_limit");
        second.finish(&ToolOutput::err("failed"));
        let (retry, args) = runs.retry(second.id, |_| None).unwrap();
        retry.start(&args, None, 1, true);
        retry.finish(&ToolOutput::ok("ok"));
        let other = runs.enqueue(&a, None);
        other.start(&a, None, 1, true);
        other.finish(&ToolOutput::ok("ok"));
        let summary = Summary::of(&runs.snapshot());
        assert_eq!(summary.completed, 3);
        assert_eq!(summary.overlaps.len(), 1);
        assert_eq!(
            summary.overlaps[&(first.id, "src/first.rs".into())],
            [first.id, retry.id]
        );
        assert!(Arc::ptr_eq(
            first.meter.pool.as_ref().unwrap(),
            retry.meter.pool.as_ref().unwrap()
        ));
        runs.reset_budget();
        let fresh = runs.enqueue(&b, None);
        assert!(!Arc::ptr_eq(
            first.meter.pool.as_ref().unwrap(),
            fresh.meter.pool.as_ref().unwrap()
        ));
        assert_eq!(runs.budget(), (500, 0, 0));
    }

    #[test]
    fn retained_attempts_are_bounded_and_session_reset_invalidates_ids() {
        let runs = Runs::default();
        let args = json!({"prompt":"demo"});
        let active = runs.enqueue(&args, None);
        for _ in 0..70 {
            let t = runs.enqueue(&args, None);
            t.finish(&ToolOutput::ok("ok"));
        }
        assert_eq!(runs.snapshot().len(), RETAIN);
        assert_eq!(runs.discarded(), 7);
        assert_eq!(runs.active_count(), 1);
        runs.set_model(Some("dev"), Some("other"));
        runs.reset();
        let next = runs.enqueue(&args, None);
        assert!(active.cancel.is_cancelled() && next.id > active.id);
        assert!(!runs.cancel(active.id));
        assert!(runs.model(Some("dev")).is_none());
        assert_eq!(runs.discarded(), 0);
    }
    #[test]
    fn changed_role_and_hook_rewrite_do_not_replay_under_new_privileges() {
        let runs = Runs::default();
        let args = json!({"prompt":"inspect","agent":"audit"});
        let role = super::super::parse_agent_role("original", "audit").unwrap();
        let t = runs.enqueue(&args, None);
        t.start(&args, Some(&role), 1, true);
        t.failure("turn_limit");
        t.finish(&ToolOutput::err("limit"));
        assert!(runs.retry(t.id, |_| None).is_none());
        assert!(
            runs.retry(t.id, |_| super::super::parse_agent_role("changed", "audit"))
                .is_none()
        );
        let changed = runs.enqueue(&args, None);
        changed.start(&args, Some(&role), 1, false);
        changed.failure("turn_limit");
        changed.finish(&ToolOutput::err("limit"));
        assert!(runs.retry(changed.id, |_| Some(role)).is_none());
    }
}
