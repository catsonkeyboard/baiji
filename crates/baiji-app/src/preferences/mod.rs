//! The center edits raw layers only. Use the startup loader for previews;
//! never copy an expanded key, environment override or project value back.
mod apply;
pub(crate) mod fields;
#[cfg(test)]
mod tests;
mod view;
use crate::{
    ConfigConflict, ModelRevision,
    config::{self, AppConfig},
    config_file,
};
pub use fields::{FIELDS, Field, GROUPS, Kind, field};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub use view::{DisplayValue, Live, Origin, Preview, Row};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Global,
    Project,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Error {
    Read,
    Invalid,
    Range,
    List,
    Variable,
    MissingVariable,
    ReadOnly,
    Restricted,
    UnsafePath,
    RetryOrder,
    Provider,
    Conflict,
    Busy,
    Write,
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, PartialEq)]
struct Layers {
    global: Value,
    project: Option<Value>,
}

#[derive(Clone, Copy)]
pub enum Edit<'a> {
    Set(&'a str),
    Reset,
}

// Intentionally not Debug: both raw documents and resolved settings can
// contain secrets. Errors shown to the UI never include a serde error body.
pub struct Center {
    global: PathBuf,
    project: PathBuf,
    target: PathBuf,
    locked: bool,
    original: Layers,
    resolved: AppConfig,
    revision: ModelRevision,
    pub ignored: usize,
}

struct Candidate {
    layers: Layers,
    cfg: AppConfig,
    revision: ModelRevision,
    ignored: usize,
}

fn leaf<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    match key.split_once('.') {
        Some((parent, name)) => doc.get(parent)?.get(name),
        None => doc.get(key),
    }
}

fn set(doc: &mut Value, key: &str, value: Option<Value>) -> Result<()> {
    let (parent, name) = match key.split_once('.') {
        Some((group, name)) => {
            if doc[group].is_null() {
                if value.is_none() {
                    return Ok(());
                }
                doc[group] = json!({});
            }
            (&mut doc[group], name)
        }
        None => (doc, key),
    };
    let map = parent.as_object_mut().ok_or(Error::Invalid)?;
    match value {
        Some(v) => {
            map.insert(name.into(), v);
        }
        None => {
            map.remove(name);
        }
    }
    Ok(())
}

fn read_layers(global: &Path, project: &Path) -> Result<Layers> {
    let raw = config_file::read(global).map_err(|_| Error::Read)?;
    if !raw.is_object() {
        return Err(Error::Read);
    }
    let project = if project.try_exists().map_err(|_| Error::Read)?
        && project.canonicalize().map_err(|_| Error::Read)?
            != global.canonicalize().map_err(|_| Error::Read)?
    {
        Some(config_file::read(project).map_err(|_| Error::Read)?)
    } else {
        None
    };
    Ok(Layers {
        global: raw,
        project,
    })
}

fn project_writable(project: &Path, target: &Path) -> bool {
    let Some(parent) = project.parent() else {
        return false;
    };
    for (path, folder) in [(parent, true), (project, false)] {
        match fs::symlink_metadata(path) {
            Ok(m) if (folder && m.is_dir()) || (!folder && m.is_file()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    project != target && !project.canonicalize().is_ok_and(|p| p == target)
}

impl Layers {
    fn resolve(&self, global: &Path, project: &Path) -> Result<(AppConfig, ModelRevision, usize)> {
        let mut ignored = 0;
        let (config, revision) = AppConfig::resolve_layers(
            self.global.clone(),
            self.project.clone(),
            global,
            project,
            &mut |_| ignored += 1,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((config, revision, ignored))
    }
}

impl Center {
    pub fn open(global: &Path, root: &Path) -> Result<Self> {
        let project = root
            .canonicalize()
            .map_err(|_| Error::Read)?
            .join(".baiji/config.json");
        let target = global.canonicalize().map_err(|_| Error::Read)?;
        let original = read_layers(global, &project)?;
        let (resolved, revision, ignored) = original.resolve(global, &project)?;
        let locked = !project_writable(&project, &target)
            || original.project.as_ref().is_some_and(|p| !p.is_object());
        Ok(Self {
            global: global.into(),
            project,
            target,
            original,
            resolved,
            revision,
            ignored,
            locked,
        })
    }
    pub fn project_locked(&self) -> bool {
        self.locked
    }
    pub fn path(&self, scope: Scope) -> &Path {
        match scope {
            Scope::Global => &self.global,
            Scope::Project => &self.project,
        }
    }
    pub fn recommended_env(&self) -> Option<&'static str> {
        baiji_ai::find_vendor(&self.resolved.vendor)
            .filter(|v| !v.subscription())
            .map(|v| v.api_key_env)
    }
    fn check(&self, scope: Scope, f: Field) -> Result<()> {
        if scope == Scope::Project {
            if !f.project_allowed() {
                return Err(Error::Restricted);
            }
            if self.locked {
                return Err(Error::UnsafePath);
            }
        }
        if !f.editable() {
            return Err(Error::ReadOnly);
        }
        Ok(())
    }
    fn proposal(&self, key: &str, scope: Scope, edit: Edit<'_>) -> Result<Candidate> {
        let f = field(key).ok_or(Error::Invalid)?;
        self.check(scope, f)?;
        let value = match edit {
            Edit::Set(text) => Some(fields::parse(f, text)?),
            Edit::Reset if scope == Scope::Project => None,
            Edit::Reset
                if matches!(key, "model" | "vision_model")
                    && !baiji_ai::find_vendor(&self.resolved.vendor)
                        .is_some_and(|v| v.subscription()) =>
            {
                Some(Value::Null)
            }
            Edit::Reset if f.kind == Kind::Key => {
                let env = self.recommended_env().ok_or(Error::Provider)?;
                Some(fields::parse(f, &format!("${}", env))?)
            }
            Edit::Reset => {
                let template: Value =
                    serde_json::from_str(&AppConfig::template()).map_err(|_| Error::Invalid)?;
                leaf(&template, key).cloned()
            }
        };
        let mut layers = self.original.clone();
        let target = match scope {
            Scope::Global => &mut layers.global,
            Scope::Project => layers.project.get_or_insert_with(|| json!({})),
        };
        if value.is_none() && leaf(target, key).is_none() {
            return Err(Error::ReadOnly);
        }
        set(target, key, value)?;
        let (cfg, revision, ignored) = layers.resolve(&self.global, &self.project)?;
        if key.starts_with("retry.") {
            if cfg.retry.base_delay_ms > cfg.retry.max_delay_ms {
                return Err(Error::RetryOrder);
            }
            // A project override can hide an invalid pair in every other workspace.
            if scope == Scope::Global && layers.project.is_some() {
                let base = Layers {
                    global: layers.global.clone(),
                    project: None,
                };
                let (global, _, _) = base.resolve(&self.global, &self.project)?;
                if global.retry.base_delay_ms > global.retry.max_delay_ms {
                    return Err(Error::RetryOrder);
                }
            }
        }
        if matches!(key, "model" | "api_key") {
            let route = cfg.resolve().map_err(|_| Error::Provider)?;
            if cfg.requires_explicit_model(route.vendor) {
                return Err(Error::Provider);
            }
        }
        Ok(Candidate {
            layers,
            cfg,
            revision,
            ignored,
        })
    }

    fn persist(&mut self, candidate: Candidate, scope: Scope) -> Result<()> {
        if scope == Scope::Project && !project_writable(&self.project, &self.target) {
            return Err(Error::UnsafePath);
        }
        if self.global.canonicalize().ok().as_ref() != Some(&self.target)
            || read_layers(&self.global, &self.project)? != self.original
        {
            return Err(Error::Conflict);
        }
        let (path, old, new) = match scope {
            Scope::Global => (
                &self.global,
                Some(&self.original.global),
                &candidate.layers.global,
            ),
            Scope::Project => (
                &self.project,
                self.original.project.as_ref(),
                candidate.layers.project.as_ref().ok_or(Error::Invalid)?,
            ),
        };
        let changes = new.as_object().ok_or(Error::Invalid)?;
        if let Some(old) = old {
            let target = if scope == Scope::Project {
                &self.project
            } else {
                &self.target
            };
            config_file::update_target(path, target, |map| {
                if old.as_object() != Some(map) {
                    return Err(ConfigConflict::Changed.into());
                }
                *map = changes.clone();
                Ok(())
            })
            .map_err(|e| match e.downcast_ref::<ConfigConflict>() {
                Some(ConfigConflict::Busy) => Error::Busy,
                Some(ConfigConflict::Changed) => Error::Conflict,
                None => Error::Write,
            })?;
        } else {
            let data = serde_json::to_string_pretty(new).map_err(|_| Error::Write)? + "\n";
            if !config_file::create_if_absent(path, || data).map_err(|_| Error::Write)? {
                return Err(Error::Conflict);
            }
        }
        self.original = candidate.layers;
        self.resolved = candidate.cfg;
        self.revision = candidate.revision;
        self.ignored = candidate.ignored;
        Ok(())
    }
}
