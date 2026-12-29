//! Local project selection. Recent paths are navigation metadata only.
//! They never authorize tools, grant MCP trust, or restore extra roots.
use crate::{AgentService, AppConfig, AssembleOptions, PreparedSession, config_file};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const MAX_RECENT: usize = 50;
const MAX_PINS: usize = 10;
pub const MAX_EXTRA: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Path,
    Changed,
    Invalid,
    Busy,
    NotFound,
    PinLimit,
    RootLimit,
    Duplicate,
    Config,
    Session,
    Prepare,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Path => "Select an accessible existing directory.",
            Self::Changed => "The selected directory changed. Refresh and review it again.",
            Self::Invalid => "Cannot read or update the local projects list.",
            Self::Busy => "Another process is updating the projects list. Try again.",
            Self::NotFound => "Project or extra directory not found.",
            Self::PinLimit => "At most 10 projects can be pinned.",
            Self::RootLimit => "At most 8 extra directories are allowed.",
            Self::Duplicate => "This directory is already included.",
            Self::Config => "Check the target project's configuration.",
            Self::Session => "Cannot resume the selected project session.",
            Self::Prepare => {
                "Cannot prepare this project. Check the model and local configuration."
            }
        })
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;

fn valid(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some_and(|s| {
            s.len() <= 4096
                && !s.chars().any(|c| {
                    c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                })
        })
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
}

pub fn directory(base: &Path, path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(Error::Path);
    }
    let target = base.join(path).canonicalize().map_err(|_| Error::Path)?;
    if !valid(&target) || !target.is_dir() || target.read_dir().is_err() {
        return Err(Error::Path);
    }
    Ok(target)
}

pub fn extra_dirs(root: &Path, requested: &[PathBuf]) -> Result<Vec<PathBuf>> {
    if requested.len() > MAX_EXTRA {
        return Err(Error::RootLimit);
    }
    let mut dirs = Vec::new();
    for path in requested {
        let dir = directory(root, path)?;
        if dir == root || dirs.contains(&dir) {
            return Err(Error::Duplicate);
        }
        dirs.push(dir);
    }
    Ok(dirs)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: PathBuf,
    pinned: bool,
    last_opened_ms: u64,
}
#[derive(Debug, Clone, Serialize)]
pub struct Project {
    pub path: PathBuf,
    pub pinned: bool,
    pub last_opened_ms: u64,
    pub available: bool,
    pub current: bool,
}
#[derive(Clone, Copy, Debug)]
pub enum Edit {
    Visit,
    Pin(bool),
    Forget,
}

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("projects.json"),
        }
    }
    fn entries(map: &serde_json::Map<String, serde_json::Value>) -> Result<Vec<Entry>> {
        if map.get("version").and_then(|v| v.as_u64()) != Some(1) {
            return Err(Error::Invalid);
        }
        let entries: Vec<Entry> =
            serde_json::from_value(map.get("projects").ok_or(Error::Invalid)?.clone())
                .map_err(|_| Error::Invalid)?;
        let mut seen = HashSet::new();
        if entries.len() > MAX_RECENT
            || entries.iter().filter(|e| e.pinned).count() > MAX_PINS
            || entries
                .iter()
                .any(|e| !valid(&e.path) || !seen.insert(&e.path))
        {
            return Err(Error::Invalid);
        }
        Ok(entries)
    }
    fn readable(&self) -> Result<bool> {
        match self.path.symlink_metadata() {
            Ok(m) if m.is_file() && m.len() <= 2 * 1024 * 1024 => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(Error::Invalid),
        }
    }
    pub fn list(&self, current: &Path) -> Result<Vec<Project>> {
        if !self.readable()? {
            return Ok(vec![]);
        }
        let raw = config_file::read(&self.path).map_err(|_| Error::Invalid)?;
        let mut entries = Self::entries(raw.as_object().ok_or(Error::Invalid)?)?;
        entries.sort_by_key(|e| !e.pinned);
        Ok(entries
            .into_iter()
            .map(|e| {
                let available = e.path.is_dir() && e.path.canonicalize().is_ok_and(|p| p == e.path);
                Project {
                    current: e.path == current,
                    path: e.path,
                    available,
                    pinned: e.pinned,
                    last_opened_ms: e.last_opened_ms,
                }
            })
            .collect())
    }
    pub fn remember(&self, root: &Path) -> Result<()> {
        if std::env::var("BAIJI_PROJECTS").is_ok_and(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "off" | "no" | "false"
            )
        }) {
            return Ok(());
        }
        self.edit(root, Edit::Visit)
    }
    pub fn edit(&self, path: &Path, edit: Edit) -> Result<()> {
        if !valid(path) {
            return Err(Error::Path);
        }
        if matches!(edit, Edit::Visit | Edit::Pin(true)) && directory(path, path)? != path {
            return Err(Error::Changed);
        }
        if !self.readable()? {
            if matches!(edit, Edit::Forget | Edit::Pin(false)) {
                return Err(Error::NotFound);
            }
            config_file::create_if_absent(&self.path, || r#"{"version":1,"projects":[]}"#.into())
                .map_err(|_| Error::Invalid)?;
        }
        let target = self
            .path
            .parent()
            .ok_or(Error::Invalid)?
            .canonicalize()
            .map_err(|_| Error::Invalid)?
            .join("projects.json");
        config_file::update_target(&self.path, &target, |map| {
            let mut entries = Self::entries(map)?;
            let index = entries.iter().position(|e| e.path == path);
            match edit {
                Edit::Forget => {
                    entries.remove(index.ok_or(Error::NotFound)?);
                }
                Edit::Pin(false) => entries[index.ok_or(Error::NotFound)?].pinned = false,
                Edit::Pin(true) if index.is_some() => entries[index.unwrap()].pinned = true,
                Edit::Visit | Edit::Pin(true) => {
                    let pinned = index
                        .map(|i| entries.remove(i).pinned)
                        .unwrap_or(matches!(edit, Edit::Pin(true)));
                    entries.insert(
                        0,
                        Entry {
                            path: path.to_owned(),
                            pinned,
                            last_opened_ms: SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64,
                        },
                    );
                }
            }
            if entries.iter().filter(|e| e.pinned).count() > MAX_PINS {
                return Err(Error::PinLimit.into());
            }
            if entries.len() > MAX_RECENT
                && let Some(i) = entries.iter().rposition(|e| !e.pinned)
            {
                entries.remove(i);
            }
            map.insert("projects".into(), serde_json::to_value(entries)?);
            Ok(())
        })
        .map(|_| ())
        .map_err(|e| {
            if e.is::<crate::ConfigConflict>() {
                Error::Busy
            } else {
                e.downcast_ref::<Error>().copied().unwrap_or(Error::Invalid)
            }
        })
    }
}

#[derive(Clone, Debug)]
pub enum Start {
    New,
    Latest,
    Resume(String),
}
#[derive(Clone, Debug)]
pub struct Target {
    pub root: PathBuf,
    pub extra: Vec<PathBuf>,
    pub start: Start,
    pub plan: bool,
    #[cfg(unix)]
    identities: Vec<(u64, u64)>,
}
impl Target {
    pub fn review(root: PathBuf, extra: Vec<PathBuf>, start: Start, plan: bool) -> Result<Self> {
        if !valid(&root) || directory(&root, &root)? != root || extra_dirs(&root, &extra)? != extra
        {
            return Err(Error::Changed);
        }
        #[cfg(unix)]
        let identities = std::iter::once(&root)
            .chain(&extra)
            .map(|p| {
                use std::os::unix::fs::MetadataExt;
                let m = p.metadata().map_err(|_| Error::Path)?;
                Ok((m.dev(), m.ino()))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            root,
            extra,
            start,
            plan,
            #[cfg(unix)]
            identities,
        })
    }
    pub fn check(&self) -> Result<()> {
        let fresh = Self::review(
            self.root.clone(),
            self.extra.clone(),
            self.start.clone(),
            self.plan,
        )
        .map_err(|_| Error::Changed)?;
        #[cfg(unix)]
        if self.identities != fresh.identities {
            return Err(Error::Changed);
        }
        let _ = fresh;
        Ok(())
    }
}

pub struct Opened {
    pub prepared: PreparedSession,
    pub config: AppConfig,
}
fn root_key(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let path = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let key = Sha256::digest(path.as_os_str().as_encoded_bytes());
    format!("{key:x}")
}

pub fn history_path(home: &Path, root: &Path) -> PathBuf {
    home.join("prompt-history")
        .join(format!("{}.jsonl", root_key(root)))
}

pub(crate) fn context_dir(home: &Path, root: &Path) -> PathBuf {
    home.join("ctx-store").join(root_key(root))
}

impl AgentService {
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub async fn open_project(
        &self,
        target: &Target,
        approver: Arc<dyn baiji_agent::Approver>,
        cancel: &CancellationToken,
    ) -> Result<Opened> {
        target.check()?;
        let session = match &target.start {
            Start::New => None,
            Start::Resume(id) => Some(id.clone()),
            Start::Latest => self
                .session_library(&target.root)
                .latest_available()
                .map_err(|_| Error::Session)?,
        };
        let (config, revision) =
            AppConfig::read_project(&self.home, &target.root).map_err(|_| Error::Config)?;
        config.resolve().map_err(|_| Error::Config)?;
        let verification = crate::verification::Settings::load(&target.root, &config.policy);
        let options = AssembleOptions {
            workdir: target.root.clone(),
            extra_roots: target.extra.clone(),
            session,
            plan: target.plan,
            background_jobs: true,
        };
        let mut prepared = self
            .prepare_cancellable(&config, approver, options, false, cancel)
            .await
            .map_err(|_| Error::Prepare)?;
        target.check()?;
        prepared.session.expose_project_dirs().await;
        prepared.session = prepared
            .session
            .with_model_revision(revision)
            .with_verification(verification)
            .with_active_config(&config);
        Ok(Opened { prepared, config })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn recent_order_pins_same_names_and_forget_do_not_touch_project() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("data");
        let store = Store::new(&home);
        assert!(store.list(&root).unwrap().is_empty());
        assert!(!home.exists());
        let (a, b) = (root.join("one/app"), root.join("two/app"));
        for path in [&a, &b] {
            fs::create_dir_all(path).unwrap();
            store.edit(path, Edit::Visit).unwrap();
        }
        let rows = store.list(&b).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].current && rows[0].path == b);
        store.edit(&a, Edit::Pin(true)).unwrap();
        store.edit(&b, Edit::Visit).unwrap();
        let rows = store.list(&b).unwrap();
        assert!(rows[0].pinned && rows[0].path == a);
        assert_ne!(history_path(&home, &a), history_path(&home, &b));
        fs::write(a.join("keep"), "data").unwrap();
        store.edit(&a, Edit::Forget).unwrap();
        assert_eq!(store.list(&b).unwrap().len(), 1);
        assert_eq!(fs::read_to_string(a.join("keep")).unwrap(), "data");
        fs::rename(&b, root.join("moved")).unwrap();
        assert!(!store.list(&root).unwrap()[0].available);
        store.edit(&b, Edit::Forget).unwrap();
        assert!(store.list(&root).unwrap().is_empty());
    }

    #[test]
    fn pins_survive_eviction_and_invalid_catalog_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = Store::new(&root);
        for n in 0..MAX_RECENT + 3 {
            let dir = root.join(format!("d{n}"));
            fs::create_dir(&dir).unwrap();
            if n < MAX_PINS {
                store.edit(&dir, Edit::Pin(true)).unwrap();
            } else {
                store.edit(&dir, Edit::Visit).unwrap();
            }
        }
        let rows = store.list(&root).unwrap();
        assert_eq!(rows.len(), MAX_RECENT);
        assert!(rows[..MAX_PINS].iter().all(|p| p.pinned));
        assert_eq!(store.edit(&root, Edit::Pin(true)), Err(Error::PinLimit));
        assert_eq!(store.list(&root).unwrap().len(), MAX_RECENT);
        fs::write(&store.path, "invalid").unwrap();
        assert_eq!(store.edit(&root, Edit::Visit), Err(Error::Invalid));
        assert_eq!(fs::read_to_string(&store.path).unwrap(), "invalid");
    }

    #[cfg(unix)]
    #[test]
    fn canonical_directory_binding_rejects_swaps_and_catalog_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        symlink(&a, root.join("alias")).unwrap();
        assert_eq!(directory(&root, Path::new("alias")).unwrap(), a);
        assert_eq!(extra_dirs(&a, &[root.join("alias")]), Err(Error::Duplicate));
        assert_eq!(
            extra_dirs(&a, &[b.clone(), b.clone()]),
            Err(Error::Duplicate)
        );
        assert_eq!(
            extra_dirs(&a, &[PathBuf::from("../b")]).unwrap(),
            vec![b.clone()]
        );
        let target = Target::review(a.clone(), vec![b.clone()], Start::New, false).unwrap();
        fs::rename(&b, root.join("old")).unwrap();
        fs::create_dir(&b).unwrap();
        assert_eq!(target.check(), Err(Error::Changed));
        let original = Store::new(&a);
        original.edit(&a, Edit::Visit).unwrap();
        assert_eq!(
            fs::metadata(&original.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let other = Store::new(&b);
        symlink(&original.path, &other.path).unwrap();
        assert_eq!(other.edit(&b, Edit::Visit), Err(Error::Invalid));
        assert_eq!(original.list(&root).unwrap().len(), 1);
    }
}
