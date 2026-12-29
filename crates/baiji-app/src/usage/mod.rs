//! Metadata-only local usage accounting. The runtime never receives pricing
//! credentials or file paths. Reading a report requires no provider or session.
mod report;
mod settings;
mod store;
#[cfg(test)]
mod tests;

use baiji_agent::usage::{Sample, Source, UsageSink};
pub use report::{Budget, Group, Level, Period, Query, Report, Row, Totals};
use serde::{Deserialize, Serialize};
pub use settings::{Price, Scope, Settings};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use time::OffsetDateTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Config,
    Storage,
    Arguments,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Config => {
                "Invalid global usage settings. Check currency, prices and budget limits."
            }
            Self::Storage => "The local usage ledger is unavailable.",
            Self::Arguments => "Invalid usage filter or date range.",
        })
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Completion {
        input: u64,
        output: u64,
        read: u64,
        write: u64,
        estimated: bool,
        currency: String,
        pico: Option<u64>,
    },
    Tool {
        failed: bool,
        bytes: u64,
        tokens: u64,
    },
    Context {
        tokens: u64,
    },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u8,
    project: String,
    session: String,
    vendor: String,
    model: String,
    source: String,
    event: Event,
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
impl Entry {
    fn valid(&self) -> bool {
        self.version == 1
            && [
                &self.project,
                &self.session,
                &self.vendor,
                &self.model,
                &self.source,
            ]
            .iter()
            .all(|v| label(v))
            && match &self.event {
                Event::Completion {
                    currency,
                    input,
                    read,
                    write,
                    ..
                } => settings::currency_valid(currency) && read.saturating_add(*write) <= *input,
                _ => true,
            }
    }
}

pub struct Ledger {
    home: PathBuf,
    project: String,
    cursor: baiji_harness::SessionCursor,
    settings: Settings,
    totals: Mutex<Totals>,
    dropped: AtomicU64,
}
impl Ledger {
    pub(crate) fn new(
        home: &Path,
        project: String,
        cursor: baiji_harness::SessionCursor,
        settings: Settings,
    ) -> Self {
        Self {
            home: home.to_owned(),
            project,
            cursor,
            settings,
            totals: Default::default(),
            dropped: AtomicU64::new(0),
        }
    }
    pub fn session(&self) -> Option<String> {
        self.cursor.read().ok()?.clone()
    }
    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }
    pub fn settings(&self) -> &Settings {
        &self.settings
    }
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    pub fn totals(&self) -> Totals {
        self.totals.lock().unwrap().clone()
    }
    pub fn budget_status(&self) -> Result<Vec<Budget>> {
        if !self.settings.has_budget() || !self.enabled() {
            return Ok(vec![]);
        }
        let mut budgets = self.report(&Query::default())?.budgets;
        if self.dropped() > 0 {
            for b in &mut budgets {
                b.incomplete = true;
                if b.level == Level::Normal {
                    b.level = Level::Incomplete;
                }
            }
        }
        Ok(budgets)
    }
    pub fn report(&self, query: &Query) -> Result<Report> {
        report::scan(
            &self.home,
            &self.project,
            &self.settings,
            query,
            OffsetDateTime::now_utc().date(),
        )
    }
    fn append(&self, session: String, source: Source, vendor: &str, model: &str, sample: Sample) {
        if !self.enabled() {
            return;
        }
        let event = match sample {
            Sample::Completion(u) => Event::Completion {
                input: u.input_tokens,
                output: u.output_tokens,
                estimated: u.estimated,
                read: u.cache_read_tokens,
                write: u.cache_write_tokens,
                currency: self.settings.currency.clone(),
                pico: self.settings.quote(vendor, model, u),
            },
            Sample::Tool {
                failed,
                bytes_saved,
                tokens_saved,
            } => Event::Tool {
                failed,
                bytes: bytes_saved,
                tokens: tokens_saved,
            },
            Sample::Context { tokens_saved } => Event::Context {
                tokens: tokens_saved,
            },
        };
        self.totals
            .lock()
            .unwrap()
            .add(&event, &self.settings.currency);
        let entry = Entry {
            version: 1,
            session,
            project: self.project.clone(),
            vendor: vendor.to_owned(),
            model: model.to_owned(),
            source: source.name().into(),
            event,
        };
        if (!entry.valid()
            || store::append(&self.home, OffsetDateTime::now_utc().date(), &entry).is_err())
            && self.dropped.fetch_add(1, Ordering::Relaxed) == 0
        {
            tracing::warn!("Usage entry not persisted. Check the local usage directory.");
        }
    }
}
impl UsageSink for Ledger {
    fn record(&self, source: Source, vendor: &str, model: &str, sample: Sample) {
        if let Some(id) = self.session() {
            self.append(id, source, vendor, model, sample);
        }
    }
}

impl crate::SessionManager {
    pub fn usage_ledger(&self) -> Option<&Arc<Ledger>> {
        self.project_access().map(|a| &a.usage)
    }
    /// Bind before a side request starts. It may finish after the user
    /// switches sessions in another client.
    pub(crate) fn auxiliary_usage(
        &self,
        source: Source,
        request: &baiji_ai::ChatRequest,
    ) -> Option<Auxiliary> {
        let ledger = self.usage_ledger()?.clone();
        if !ledger.enabled() {
            return None;
        }
        Some(Auxiliary {
            session: ledger.session()?,
            ledger,
            source,
            input: baiji_context::estimate_tokens(&request.messages),
            usage: None,
        })
    }
}

pub(crate) struct Auxiliary {
    ledger: Arc<Ledger>,
    session: String,
    source: Source,
    input: usize,
    pub usage: Option<baiji_ai::TokenUsage>,
}
impl Auxiliary {
    pub fn finish(self, provider: &dyn baiji_ai::Provider, text: &str) {
        let (vendor, model) = provider.serving_model();
        let usage = baiji_agent::TaskUsage::completion(self.usage, self.input, text, None, &[]);
        self.ledger.append(
            self.session,
            self.source,
            vendor,
            model,
            Sample::Completion(usage),
        );
    }
}

/// Explicit offline inspection does not initialize the application.
pub fn inspect(home: &Path, root: &Path, query: &Query) -> Result<Report> {
    let cfg = Settings::from_home(home)?;
    report::scan(
        home,
        &baiji_harness::project_key(root),
        &cfg,
        query,
        OffsetDateTime::now_utc().date(),
    )
}
