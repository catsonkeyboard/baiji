//! The panel reads metadata on a worker, independently of the running harness.
use super::*;
use crate::i18n::usage::Word;
use baiji_app::usage::{self, Budget, Group, Ledger, Period, Query, Report};
use std::collections::BTreeSet;
use tokio::task::JoinHandle;

pub(crate) const GROUPS: [Group; 8] = [
    Group::Summary,
    Group::Session,
    Group::Project,
    Group::Model,
    Group::Vendor,
    Group::Date,
    Group::Source,
    Group::Budget,
];

pub(crate) struct Panel {
    pub query: Query,
    pub report: Option<Report>,
    pub selected: usize,
    pub scroll: usize,
    pub max: usize,
    pub snapshot: String,
    ledger: Arc<Ledger>,
    worker: Option<JoinHandle<usage::Result<Report>>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(job) = self.worker.take() {
            job.abort()
        }
    }
}
impl Panel {
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    pub fn dropped(&self) -> u64 {
        self.ledger.dropped()
    }
    fn load(&mut self) {
        let ledger = self.ledger.clone();
        let query = self.query.clone();
        self.report = None;
        self.selected = 0;
        self.scroll = 0;
        self.max = 0;
        self.worker = Some(tokio::task::spawn_blocking(move || ledger.report(&query)));
    }
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(job) = &mut p.worker else {
            return std::future::pending().await;
        };
        p.report = job.await.ok().and_then(Result::ok);
        p.worker = None;
    }
    fn key(&mut self, key: KeyEvent) {
        if self.loading() {
            return;
        }
        let count = self.report.as_ref().map_or(0, |r| r.rows.len());
        let position = GROUPS
            .iter()
            .position(|g| *g == self.query.group)
            .unwrap_or(0);
        let group = match key.code {
            KeyCode::Tab | KeyCode::Right => Some(GROUPS[(position + 1) % GROUPS.len()]),
            KeyCode::BackTab | KeyCode::Left => {
                Some(GROUPS[(position + GROUPS.len() - 1) % GROUPS.len()])
            }
            KeyCode::Char(c @ '1'..='8') => Some(GROUPS[c as usize - '1' as usize]),
            _ => None,
        };
        if let Some(group) = group {
            self.query.group = group;
            if group == Group::Project {
                self.query.all_projects = true;
                self.query.session = None;
            }
            self.load();
            return;
        }
        match key.code {
            KeyCode::Up if count > 0 => {
                self.selected = self.selected.saturating_sub(1);
                self.scroll = 0;
                return;
            }
            KeyCode::Down if count > 0 => {
                self.selected = (self.selected + 1).min(count - 1);
                self.scroll = 0;
                return;
            }
            KeyCode::Home => {
                self.selected = 0;
                self.scroll = 0;
                return;
            }
            KeyCode::End if count > 0 => {
                self.selected = count - 1;
                self.scroll = 0;
                return;
            }
            KeyCode::Up | KeyCode::PageUp => {
                self.scroll =
                    self.scroll
                        .saturating_sub(if key.code == KeyCode::Up { 1 } else { 6 });
                return;
            }
            KeyCode::Down | KeyCode::PageDown => {
                self.scroll =
                    (self.scroll + if key.code == KeyCode::Down { 1 } else { 6 }).min(self.max);
                return;
            }
            KeyCode::Char('t') => self.query.period = Period::Today,
            KeyCode::Char('w') => self.query.period = Period::Week,
            KeyCode::Char('m') => self.query.period = Period::Month,
            KeyCode::Char('a') => self.query.period = Period::All,
            KeyCode::Char('p') => {
                self.query.session = None;
                self.query.all_projects = !self.query.all_projects;
            }
            KeyCode::Char('c') => {
                self.query.all_projects = false;
                self.query.session = if self.query.session.is_none() {
                    self.ledger.session()
                } else {
                    None
                };
            }
            KeyCode::F(5) => {}
            _ => return,
        }
        self.load();
    }
}

#[derive(Default)]
pub(super) struct Warnings {
    seen: BTreeSet<String>,
    checked: (u64, u64),
    worker: Option<JoinHandle<usage::Result<Vec<Budget>>>>,
}
impl Warnings {
    pub(super) fn schedule(&mut self, session: &SessionManager) {
        let Some(ledger) = session.usage_ledger().cloned() else {
            return;
        };
        if !ledger.enabled() || (!ledger.settings().has_budget() && ledger.dropped() == 0) {
            return;
        }
        let stamp = (ledger.totals().requests, ledger.dropped());
        if self.checked == stamp || self.worker.is_some() {
            return;
        }
        self.checked = stamp;
        self.worker = Some(tokio::task::spawn_blocking(move || ledger.budget_status()));
    }
    pub(super) async fn receive(&mut self) -> Option<Vec<Budget>> {
        let Some(job) = &mut self.worker else {
            return std::future::pending().await;
        };
        let budgets = job.await.ok().and_then(Result::ok);
        self.worker = None;
        budgets
    }
}

impl App {
    pub(super) fn show_budget_warnings(&mut self, budgets: Option<Vec<Budget>>) {
        let Some(ledger) = self.session.usage_ledger() else {
            return;
        };
        let lang = self.strings.lang;
        let seen = &mut self.budget_warnings.seen;
        if ledger.dropped() > 0 && seen.insert("dropped".into()) {
            self.lines.push(ChatLine::System(format!(
                "{}  {}",
                lang.usage_word(Word::Dropped),
                ledger.dropped()
            )));
        }
        let Some(rows) = budgets else {
            if seen.insert("unavailable".into()) {
                self.lines
                    .push(ChatLine::System(lang.usage_word(Word::Failure).into()));
            }
            return;
        };
        for budget in rows.into_iter().filter(Budget::notify) {
            let key = format!(
                "{}/{}/{}/{:?}",
                budget.period, budget.since, budget.metric, budget.level
            );
            if seen.insert(key) {
                self.lines.push(ChatLine::System(
                    lang.budget_line(&budget, &ledger.settings().currency),
                ));
            }
        }
    }
    fn usage_snapshot(&self) -> String {
        let messages = self
            .session
            .info()
            .map(|info| info.message_count.to_string())
            .unwrap_or_else(|| "—".into());
        let saved = format!(
            "{} (~{} tok)",
            format_bytes(self.bytes_saved),
            self.tokens_saved
        );
        let ctx = if self.context_tokens > 0 {
            self.context_tokens.to_string()
        } else {
            self.strings.cmd_no_data.into()
        };
        let model = self.settings.model.clone().unwrap_or_else(|| "auto".into());
        crate::i18n::fill(
            self.strings.cmd_usage_tpl,
            &[
                &ctx,
                &self.tools_total,
                &saved,
                &self.auto_turns,
                &self.auto.max_turns,
                &messages,
                &model,
            ],
        )
    }
    pub(super) fn open_usage(&mut self, args: &str) {
        let Some(ledger) = self.session.usage_ledger().cloned() else {
            self.lines.push(ChatLine::System(self.usage_snapshot()));
            return;
        };
        let mut query = Query::default();
        let (mut group, mut period) = (false, false);
        for word in args.split_whitespace() {
            if let Some(g) = Group::parse(word)
                && !group
            {
                query.group = g;
                query.all_projects = g == Group::Project;
                group = true;
            } else if let Some(p) = Period::parse(word)
                && !period
            {
                query.period = p;
                period = true;
            } else {
                self.lines.push(ChatLine::System(
                    self.strings.lang.usage_word(Word::Usage).into(),
                ));
                return;
            }
        }
        let mut panel = Panel {
            query,
            report: None,
            selected: 0,
            scroll: 0,
            max: 0,
            snapshot: self.usage_snapshot(),
            ledger,
            worker: None,
        };
        panel.load();
        self.usage = Some(panel);
    }
    pub(super) fn usage_key(&mut self, key: KeyEvent) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::F(9)) {
            self.usage = None;
        } else if let Some(p) = &mut self.usage {
            p.key(key)
        }
    }
}
