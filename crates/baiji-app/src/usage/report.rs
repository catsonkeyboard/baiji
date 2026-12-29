use super::{Error, Event, Result, Scope, Settings, settings::SCALE, store};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};
use time::{Date, Duration, macros::format_description};

pub(super) fn date(s: &str) -> Result<Date> {
    let d = Date::parse(s, format_description!("[year]-[month]-[day]"))
        .map_err(|_| Error::Arguments)?;
    if d.to_string() != s {
        return Err(Error::Arguments);
    }
    Ok(d)
}

#[derive(Clone, Copy, Default, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    #[default]
    Summary,
    Session,
    Project,
    Vendor,
    Model,
    Date,
    Source,
    Budget,
}
impl Group {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "summary" => Self::Summary,
            "session" => Self::Session,
            "project" => Self::Project,
            "vendor" => Self::Vendor,
            "model" => Self::Model,
            "date" => Self::Date,
            "source" => Self::Source,
            "budget" => Self::Budget,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Default, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Today,
    Week,
    #[default]
    Month,
    All,
}
impl Period {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "today" => Self::Today,
            "week" | "7d" => Self::Week,
            "month" => Self::Month,
            "all" => Self::All,
            _ => return None,
        })
    }
}

#[derive(Default, Clone, Debug)]
pub struct Query {
    pub group: Group,
    pub period: Period,
    pub all_projects: bool,
    pub session: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

impl Query {
    pub fn validate(&self) -> Result<()> {
        self.dates(time::OffsetDateTime::now_utc().date())
            .map(|_| ())
    }
    fn dates(&self, today: Date) -> Result<(Option<Date>, Date)> {
        let (first, last) = if self.from.is_some() || self.to.is_some() {
            (
                self.from.as_deref().map(date).transpose()?,
                self.to.as_deref().map(date).transpose()?.unwrap_or(today),
            )
        } else {
            (
                match self.period {
                    Period::Today => Some(today),
                    Period::Week => Some(today - Duration::days(6)),
                    Period::Month => Some(today.replace_day(1).unwrap()),
                    Period::All => None,
                },
                today,
            )
        };
        if first.is_some_and(|d| d > last) {
            return Err(Error::Arguments);
        }
        Ok((first, last))
    }
}

#[derive(Default, Clone, Debug, Serialize)]
pub struct Totals {
    pub requests: u64,
    pub estimated_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub tool_calls: u64,
    pub failed_tools: u64,
    pub bytes_saved: u64,
    pub tool_tokens_saved: u64,
    pub context_tokens_saved: u64,
    pub unpriced_requests: u64,
    pub estimated_cost: Option<f64>,
    #[serde(skip)]
    pico: u128,
}
impl Totals {
    pub(super) fn add(&mut self, event: &Event, currency: &str) {
        match event {
            Event::Completion {
                input,
                output,
                read,
                write,
                estimated,
                currency: unit,
                pico,
            } => {
                self.requests += 1;
                self.estimated_requests += u64::from(*estimated);
                self.input_tokens = self.input_tokens.saturating_add(*input);
                self.output_tokens = self.output_tokens.saturating_add(*output);
                self.total_tokens = self.input_tokens.saturating_add(self.output_tokens);
                self.cache_read_tokens = self.cache_read_tokens.saturating_add(*read);
                self.cache_write_tokens = self.cache_write_tokens.saturating_add(*write);
                if let Some(amount) = pico
                    && currency == unit
                {
                    self.pico += u128::from(*amount);
                    self.estimated_cost = Some(self.pico as f64 / SCALE);
                } else {
                    self.unpriced_requests += 1;
                }
            }
            Event::Tool {
                failed,
                bytes,
                tokens,
            } => {
                self.tool_calls += 1;
                self.failed_tools += u64::from(*failed);
                self.bytes_saved = self.bytes_saved.saturating_add(*bytes);
                self.tool_tokens_saved = self.tool_tokens_saved.saturating_add(*tokens);
            }
            Event::Context { tokens } => {
                self.context_tokens_saved = self.context_tokens_saved.saturating_add(*tokens)
            }
        }
    }
    pub fn cost_text(&self, currency: &str) -> String {
        self.estimated_cost.map_or_else(
            || "—".to_owned(),
            |n| {
                let raw = format!("{n:.12}");
                let text = raw.trim_end_matches('0').trim_end_matches('.');
                format!(
                    "{}{} {currency}",
                    if self.unpriced_requests > 0 {
                        "≥"
                    } else {
                        ""
                    },
                    text
                )
            },
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub key: String,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Normal,
    Incomplete,
    Warning,
    Exceeded,
}
#[derive(Debug, Clone, Serialize)]
pub struct Budget {
    pub period: &'static str,
    pub metric: &'static str,
    pub since: String,
    pub used: f64,
    pub limit: f64,
    pub percent: f64,
    pub level: Level,
    pub incomplete: bool,
}
impl Budget {
    pub fn notify(&self) -> bool {
        self.level != Level::Normal
    }
}
fn budgets(cfg: &Settings, today: Date, day: &Totals, month: &Totals, skipped: u64) -> Vec<Budget> {
    let mut result = vec![];
    for (period, since, usage, tokens, cost) in [
        ("day", today, day, cfg.daily_tokens, cfg.daily_cost),
        (
            "month",
            today.replace_day(1).unwrap(),
            month,
            cfg.monthly_tokens,
            cfg.monthly_cost,
        ),
    ] {
        for (metric, used, limit) in [
            ("tokens", usage.total_tokens as f64, tokens as f64),
            ("cost", usage.estimated_cost.unwrap_or_default(), cost),
        ] {
            if limit <= 0.0 {
                continue;
            }
            let incomplete =
                skipped > 0 || (!cfg.enabled) || (metric == "cost" && usage.unpriced_requests != 0);
            let percent = used / limit * 100.0;
            let level = if used >= limit {
                Level::Exceeded
            } else if percent + 1e-10 >= cfg.warn_percent as f64 {
                Level::Warning
            } else if incomplete {
                Level::Incomplete
            } else {
                Level::Normal
            };
            result.push(Budget {
                period,
                metric,
                since: since.to_string(),
                used,
                limit,
                percent,
                level,
                incomplete,
            });
        }
    }
    result
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub enabled: bool,
    pub currency: String,
    pub from: Option<String>,
    pub to: String,
    pub group: Group,
    pub all_projects: bool,
    pub totals: Totals,
    pub rows: Vec<Row>,
    pub omitted: usize,
    pub skipped: u64,
    pub budgets: Vec<Budget>,
    pub budget_scope: Scope,
    pub warn_percent: u8,
}

pub(super) fn scan(
    home: &Path,
    project: &str,
    cfg: &Settings,
    query: &Query,
    today: Date,
) -> Result<Report> {
    let (from, to) = query.dates(today)?;
    let month_start = today.replace_day(1).unwrap();
    let (begin, end) = if cfg.has_budget() {
        (from.map(|v| v.min(month_start)), to.max(today))
    } else {
        (from, to)
    };
    let mut grouped = BTreeMap::<String, Totals>::new();
    let mut totals = Totals::default();
    let mut day = Totals::default();
    let mut month = Totals::default();
    let skipped = store::visit(home, begin, end, |date, e| {
        let local = e.project == project;
        if cfg.has_budget()
            && date >= month_start
            && date <= today
            && (local || cfg.budget_scope == Scope::All)
        {
            month.add(&e.event, &cfg.currency);
            if date == today {
                day.add(&e.event, &cfg.currency);
            }
        }
        if (!local && !query.all_projects)
            || from.is_some_and(|d| date < d)
            || date > to
            || query.session.as_ref().is_some_and(|id| *id != e.session)
            || query.model.as_ref().is_some_and(|id| *id != e.model)
            || query.vendor.as_ref().is_some_and(|id| *id != e.vendor)
        {
            return;
        }
        totals.add(&e.event, &cfg.currency);
        let key = match query.group {
            Group::Session => e.session,
            Group::Project => e.project,
            Group::Model => format!("{} / {}", e.vendor, e.model),
            Group::Vendor => e.vendor,
            Group::Date => date.to_string(),
            Group::Source => e.source,
            Group::Summary | Group::Budget => return,
        };
        grouped.entry(key).or_default().add(&e.event, &cfg.currency);
    })?;
    let mut rows: Vec<_> = grouped
        .into_iter()
        .map(|(key, totals)| Row { key, totals })
        .collect();
    if query.group == Group::Date {
        rows.reverse();
    } else {
        rows.sort_by(|a, b| {
            b.totals
                .total_tokens
                .cmp(&a.totals.total_tokens)
                .then_with(|| a.key.cmp(&b.key))
        });
    }
    let omitted = rows.len().saturating_sub(500);
    rows.truncate(500);
    Ok(Report {
        enabled: cfg.enabled,
        currency: cfg.currency.clone(),
        from: from.map(|d| d.to_string()),
        to: to.to_string(),
        group: query.group,
        all_projects: query.all_projects,
        totals,
        rows,
        omitted,
        skipped,
        budgets: budgets(cfg, today, &day, &month, skipped),
        budget_scope: cfg.budget_scope,
        warn_percent: cfg.warn_percent,
    })
}
