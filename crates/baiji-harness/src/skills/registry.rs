//! One live catalog drives system prompts, schema availability and execution.
//! Session choices and bounded call metadata never modify configuration.
use super::{Catalog, Issue, Skill, SkillTool, Source, section};
use baiji_agent::ToolOutput;
use serde::Serialize;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

const HISTORY: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    SessionOff,
    ConfigOff,
    AllOff,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub name: String,
    pub description: String,
    pub source: Source,
    pub directory: String,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Loaded,
    Blocked,
    Missing,
    FileError,
}

#[derive(Clone, Debug, Serialize)]
pub struct Call {
    pub at: String,
    pub name: Option<String>,
    pub source: Option<Source>,
    pub bundled: bool,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Serialize)]
pub struct Listing {
    pub enabled: bool,
    pub items: Vec<Summary>,
    pub issues: Vec<Issue>,
    pub calls: Vec<Call>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeError {
    Missing,
    ConfiguredOff,
}

struct State {
    catalog: Catalog,
    enabled: bool,
    disabled: Vec<String>,
    session_off: BTreeSet<String>,
    calls: VecDeque<Call>,
}
impl State {
    fn status(&self, name: &str) -> Status {
        if !self.enabled {
            Status::AllOff
        } else if self.disabled.iter().any(|n| n == name) {
            Status::ConfigOff
        } else if self.session_off.contains(name) {
            Status::SessionOff
        } else {
            Status::Active
        }
    }
    fn active(&self) -> impl Iterator<Item = &Skill> {
        self.catalog
            .entries
            .values()
            .filter(|e| self.status(&e.skill.name) == Status::Active)
            .map(|e| &e.skill)
    }
}

#[derive(Clone)]
pub struct Registry(Arc<Mutex<State>>);
impl Registry {
    pub fn new(catalog: Catalog, enabled: bool, disabled: &[String]) -> Self {
        Self(Arc::new(Mutex::new(State {
            catalog,
            enabled,
            disabled: disabled.to_vec(),
            session_off: BTreeSet::new(),
            calls: VecDeque::new(),
        })))
    }
    pub fn replace(&self, catalog: Catalog, enabled: bool, disabled: &[String]) {
        let mut s = self.0.lock().unwrap();
        s.catalog = catalog;
        s.enabled = enabled;
        s.disabled = disabled.to_vec();
    }
    /// Keep configuration order for comparison with the settings editor.
    pub fn effective_policy(&self) -> (bool, Vec<String>) {
        let s = self.0.lock().unwrap();
        let mut disabled = s.disabled.clone();
        disabled.extend(
            s.session_off
                .iter()
                .filter(|n| s.catalog.entries.contains_key(*n) && !s.disabled.contains(*n))
                .cloned(),
        );
        (s.enabled, disabled)
    }
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), ChangeError> {
        let mut s = self.0.lock().unwrap();
        if !s.catalog.entries.contains_key(name) {
            return Err(ChangeError::Missing);
        }
        if matches!(s.status(name), Status::ConfigOff | Status::AllOff) {
            return Err(ChangeError::ConfiguredOff);
        }
        if enabled {
            s.session_off.remove(name);
        } else {
            s.session_off.insert(name.to_owned());
        }
        Ok(())
    }
    pub(crate) fn reset_session(&self) {
        let mut s = self.0.lock().unwrap();
        s.session_off.clear();
        s.calls.clear();
    }
    pub fn listing(&self) -> Listing {
        let s = self.0.lock().unwrap();
        Listing {
            enabled: s.enabled,
            items: s
                .catalog
                .entries
                .values()
                .map(|entry| Summary {
                    name: entry.skill.name.clone(),
                    description: entry.skill.description.clone(),
                    source: entry.source,
                    directory: entry.directory.clone(),
                    status: s.status(&entry.skill.name),
                })
                .collect(),
            issues: s.catalog.issues.clone(),
            calls: s.calls.iter().rev().cloned().collect(),
        }
    }
    pub(crate) fn prompt(&self) -> Option<String> {
        section(self.0.lock().unwrap().active())
    }
    pub(super) fn available(&self) -> bool {
        self.0.lock().unwrap().active().next().is_some()
    }
    pub(super) fn execute(&self, name: Option<&str>, file: Option<&str>) -> ToolOutput {
        let mut s = self.0.lock().unwrap();
        let entry = name.and_then(|key| s.catalog.entries.get(key));
        let (outcome, output) = match entry {
            Some(e) if s.status(&e.skill.name) != Status::Active => (
                Outcome::Blocked,
                ToolOutput::policy_denied("[Error] This skill is disabled."),
            ),
            Some(e) => {
                let output = SkillTool::load(&e.skill, file);
                (
                    if output.is_error {
                        Outcome::FileError
                    } else {
                        Outcome::Loaded
                    },
                    output,
                )
            }
            None => {
                let available = s
                    .active()
                    .take(64)
                    .map(|skill| skill.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    Outcome::Missing,
                    ToolOutput::err(format!(
                        "[Error] Missing or unknown skill name. Available: {available}"
                    )),
                )
            }
        };
        // Never retain a model-supplied path, unknown argument, body or result.
        let call = Call {
            at: crate::utc_timestamp(time::OffsetDateTime::now_utc()),
            name: entry.map(|e| e.skill.name.clone()),
            source: entry.map(|e| e.source),
            bundled: file.is_some(),
            outcome,
        };
        if s.calls.len() == HISTORY {
            s.calls.pop_front();
        }
        s.calls.push_back(call);
        output
    }
}
