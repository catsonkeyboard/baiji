//! User-enabled, project and session bound checkpoint storage. Only entries
//! after an active mark are eligible. Redo, prompts and grants never persist.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;

pub(super) mod mode {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    pub fn serialize<S: Serializer>(mode: &Permissions, s: S) -> Result<S::Ok, S::Error> {
        #[cfg(unix)]
        return s.serialize_u32(mode.mode());
        #[cfg(not(unix))]
        s.serialize_bool(mode.readonly())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Permissions, D::Error> {
        #[cfg(unix)]
        return Ok(Permissions::from_mode(u32::deserialize(d)?));
        #[cfg(not(unix))]
        {
            let mut mode = std::fs::metadata(".")
                .map_err(serde::de::Error::custom)?
                .permissions();
            mode.set_readonly(bool::deserialize(d)?);
            Ok(mode)
        }
    }
}

pub struct StorageStats {
    pub active: bool,
    pub bytes: usize,
    pub limit: usize,
    pub marks: usize,
    pub operations: usize,
    pub redo: usize,
    pub error: Option<String>,
}
pub(super) struct Store {
    stale: bool,
    root: PathBuf,
    file: PathBuf,
    digest: Option<[u8; 32]>,
    bytes: usize,
    limit: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    root: PathBuf,
    revision: u64,
    limit: usize,
    marks: BTreeMap<String, u64>,
    entries: Vec<SavedEntry>,
}
#[derive(Serialize, Deserialize)]
struct SavedEntry {
    id: u64,
    task: u64,
    target: PathBuf,
    path: String,
    before: Option<String>,
    after: String,
    replacements: Option<usize>,
    original: Option<Stamp>,
    result: Stamp,
}

fn location(home: &Path, root: &Path, session: &str) -> Result<Store> {
    ensure!(!session.is_empty(), "missing session");
    let root = root.canonicalize()?;
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(session.as_bytes());
    let dir = home.join("checkpoints");
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        ensure!(meta.is_dir(), "invalid checkpoint directory");
    }
    Ok(Store {
        stale: false,
        root,
        file: dir.join(format!("{:x}.json", hash.finalize())),
        bytes: 0,
        limit: MAX_BYTES,
        digest: None,
    })
}

// Release the lock even if another thread is in the middle of spawning Git
// and the child temporarily owns a duplicate of the file descriptor.
struct StorageLock(fs::File);
impl Drop for StorageLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Store {
    fn read(&self) -> Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(&self.file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) => ensure!(
                meta.is_file() && meta.len() <= MAX_BYTES as u64,
                "invalid checkpoint file"
            ),
            Err(e) => return Err(e.into()),
        }
        let mut data = Vec::new();
        fs::File::open(&self.file)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() <= MAX_BYTES, "checkpoint file too large");
        Ok(Some(data))
    }

    fn lock(&self) -> Result<StorageLock> {
        let dir = self.file.parent().unwrap();
        fs::create_dir_all(dir)?;
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "invalid checkpoint directory"
        );
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("storage.lock"))?;
        lock.try_lock().context("checkpoint storage busy")?;
        let lock = StorageLock(lock);
        let digest = self.read()?.map(|v| <[u8; 32]>::from(Sha256::digest(&v)));
        ensure!(
            digest == self.digest,
            "checkpoint storage changed in another instance"
        );
        Ok(lock)
    }
    fn marker(&self) -> PathBuf {
        self.file.with_extension("incomplete")
    }
    fn clear_marker(&self) -> Result<()> {
        match fs::remove_file(self.marker()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    // An updated workspace must not silently reopen at an older checkpoint
    // boundary if its latest changes could not fit on disk.
    fn flag_incomplete(&self) -> Result<()> {
        let _guard = self.lock()?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.marker())?;
        Ok(())
    }
    pub(super) fn check_revision(&self) -> Result<()> {
        ensure!(
            !self.stale,
            "incomplete saved checkpoints; disable storage first"
        );
        let _guard = self.lock()?;
        Ok(())
    }
    fn save(&mut self, j: &Journal) -> Result<()> {
        ensure!(
            !self.stale,
            "incomplete saved checkpoints; disable storage first"
        );
        let mut entries = Vec::new();
        if let Some(mark) = j.marks.values().min() {
            for e in j.edits.iter().filter(|e| e.id > *mark) {
                ensure!(
                    e.target.starts_with(&self.root),
                    "cannot persist files outside the project"
                );
                entries.push(SavedEntry {
                    id: e.id,
                    task: e.task,
                    target: e.target.clone(),
                    path: e.change.path.clone(),
                    before: e.change.before.clone(),
                    after: e.change.after.clone(),
                    replacements: e.change.replacements,
                    original: e.before.clone(),
                    result: e.after.clone(),
                });
            }
        }
        let snapshot = Saved {
            version: 1,
            root: self.root.clone(),
            revision: j.revision,
            limit: self.limit,
            marks: j.marks.clone(),
            entries,
        };
        let data = serde_json::to_vec(&snapshot)?;
        ensure!(
            data.len() <= self.limit,
            "checkpoint capacity exceeded; drop an old mark or increase the limit"
        );
        let _lock = self.lock()?;
        let mut tmp = tempfile::NamedTempFile::new_in(self.file.parent().unwrap())?;
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file)?;
        self.digest = Some(Sha256::digest(&data).into());
        self.bytes = data.len();
        self.clear_marker()?;
        Ok(())
    }
}
impl Journal {
    fn save(&mut self) -> Result<()> {
        let Some(mut store) = self.storage.take() else {
            return Ok(());
        };
        let result = store.save(self);
        self.storage_error = result.as_ref().err().map(ToString::to_string);
        self.storage = Some(store);
        result
    }
    pub(super) fn flush(&mut self) {
        if self.storage.is_none() {
            return;
        }
        if let Err(err) = self.save() {
            if let Some(store) = &self.storage {
                let _ = store.flag_incomplete();
            }
            tracing::warn!("checkpoint persistence failed: {err}");
        }
    }
}

impl ChangeHistory {
    pub fn storage_stats(&self) -> StorageStats {
        let j = self.journal().lock().unwrap();
        StorageStats {
            active: j.storage.is_some(),
            bytes: j.storage.as_ref().map_or(0, |s| s.bytes),
            limit: j.storage.as_ref().map_or(MAX_BYTES, |s| s.limit),
            marks: j.marks.len(),
            operations: j.edits.len(),
            redo: j.redo.len(),
            error: j.storage_error.clone(),
        }
    }

    pub fn enable_storage(&self, home: &Path, session: &str) -> Result<()> {
        let mut j = self.journal().lock().unwrap();
        ensure!(j.storage.is_none(), "storage already enabled");
        let mut store = location(home, &self.env.workdir, session)?;
        store.save(&j)?;
        j.storage = Some(store);
        Ok(())
    }
    pub fn disable_storage(&self) -> Result<()> {
        let mut j = self.journal().lock().unwrap();
        let store = j.storage.as_ref().context("storage not enabled")?;
        let _lock = store.lock()?;
        store.clear_marker()?;
        fs::remove_file(&store.file)?;
        j.storage = None;
        j.storage_error = None;
        Ok(())
    }
    pub fn set_storage_limit(&self, mib: usize) -> Result<()> {
        ensure!((1..=64).contains(&mib), "expected 1–64 MiB");
        let mut j = self.journal().lock().unwrap();
        let store = j.storage.as_mut().context("storage not enabled")?;
        let old = store.limit;
        store.limit = mib * 1024 * 1024;
        if let Err(err) = j.save() {
            j.storage.as_mut().unwrap().limit = old;
            return Err(err);
        }
        Ok(())
    }
    pub fn drop_checkpoint(&self, name: &str) -> Result<()> {
        let mut j = self.journal().lock().unwrap();
        let id = j.marks.remove(name).context("unknown checkpoint")?;
        j.revision += 1;
        if let Err(err) = j.save() {
            j.marks.insert(name.to_owned(), id);
            return Err(err);
        }
        Ok(())
    }

    /// Load only on opening a session. Do not replace a live task's history.
    pub fn load_storage(&self, home: &Path, session: &str) -> Result<bool> {
        let mut store = location(home, &self.env.workdir, session)?;
        let Some(data) = store.read()? else {
            return Ok(false);
        };
        let s: Saved = serde_json::from_slice(&data).context("invalid checkpoint data")?;
        ensure!(
            s.version == 1
                && s.root == store.root
                && s.entries.len() <= MAX_EDITS
                && s.marks.len() <= MAX_MARKS
                && (1024 * 1024..=MAX_BYTES).contains(&s.limit)
                && data.len() <= s.limit
                && s.revision < u64::MAX / 2,
            "invalid checkpoint metadata"
        );
        ensure!(
            s.marks.iter().all(|(name, id)| !name.is_empty()
                && !name.chars().any(char::is_control)
                && name.chars().count() <= 64
                && *id <= s.revision),
            "invalid checkpoint name"
        );
        if store.marker().try_exists()? {
            let mut j = self.journal().lock().unwrap();
            ensure!(!j.active() && j.storage.is_none(), "history already active");
            store.stale = true;
            store.bytes = data.len();
            store.limit = s.limit;
            store.digest = Some(Sha256::digest(&data).into());
            j.storage = Some(store);
            let warning =
                "incomplete saved checkpoints; use /checkpoint persist off before enabling again";
            j.storage_error = Some(warning.into());
            bail!(warning);
        }
        let mut prev = s.marks.values().min().copied().unwrap_or(s.revision);
        let mut edits = VecDeque::new();
        for e in s.entries {
            ensure!(
                prev < e.id
                    && e.id <= s.revision
                    && e.task > 0
                    && e.task < e.id
                    && e.target.starts_with(&store.root)
                    && e.before.is_some() == e.original.is_some()
                    && e.after.len() <= self.env.max_file_size as usize
                    && e.before
                        .as_ref()
                        .is_none_or(|b| b.len() <= self.env.max_file_size as usize)
                    && self.env.resolve_paths(&e.path)?.1 == e.target,
                "invalid or redirected checkpoint entry"
            );
            prev = e.id;
            edits.push_back(Entry {
                id: e.id,
                task: e.task,
                target: e.target,
                change: Arc::new(FileChange {
                    path: e.path,
                    before: e.before,
                    after: e.after,
                    replacements: e.replacements,
                }),
                before: e.original,
                after: e.result,
            });
        }
        store.bytes = data.len();
        store.limit = s.limit;
        store.digest = Some(Sha256::digest(&data).into());
        let mut j = self.journal().lock().unwrap();
        ensure!(
            !j.active() && j.edits.is_empty() && j.marks.is_empty() && j.storage.is_none(),
            "history already active"
        );
        j.revision = j.revision.max(s.revision) + 1;
        j.last_written = edits.back().map_or(0, |e| e.task);
        j.storage = Some(store);
        j.edits = edits;
        j.marks = s.marks;
        j.trim();
        Ok(true)
    }
}

#[cfg(all(unix, test))]
#[test]
fn publishing_checkpoints_unlocks_even_with_a_duplicate_descriptor() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = location(home.path(), root.path(), "scope").unwrap();
    let held = store.lock().unwrap();
    let duplicate = held.0.try_clone().unwrap();
    assert!(store.lock().is_err());
    drop(held);
    assert!(store.lock().is_ok());
    drop(duplicate);
}
