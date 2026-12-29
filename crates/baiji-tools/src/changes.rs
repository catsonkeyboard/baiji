//! Bounded history of successful built-in file writes. A task starts with a
//! manual submission and includes its automatic follow-ups. No workspace scans.
use crate::env::{ExecutionEnv, PUBLISH, stage_write};
use anyhow::{Context, Result, bail, ensure};
use baiji_agent::FileChange;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

mod restore;
#[cfg(test)]
mod review_tests;
mod selective;
mod storage;
pub use storage::StorageStats;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_EDITS: usize = 512;
const MAX_MARKS: usize = 64;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stamp {
    modified: Option<std::time::SystemTime>,
    #[serde(with = "storage::mode")]
    permissions: fs::Permissions,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(std::io::Error::other("expected a regular file"));
        }
        Ok(Self {
            modified: meta.modified().ok(),
            permissions: meta.permissions(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
        })
    }
}

#[derive(Clone)]
struct Entry {
    id: u64,
    task: u64,
    target: PathBuf,
    change: Arc<FileChange>,
    before: Option<Stamp>,
    after: Stamp,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.change.before.as_ref().map_or(0, String::len) + self.change.after.len()
    }
}

#[derive(Default)]
pub(crate) struct Journal {
    revision: u64,
    task: u64,
    last_written: u64,
    pending_summary: bool,
    expired: Option<u64>,
    bytes: usize,
    edits: VecDeque<Entry>,
    marks: BTreeMap<String, u64>,
    redo: VecDeque<Vec<ChangedFile>>,
    storage: Option<storage::Store>,
    storage_error: Option<String>,
}

impl std::fmt::Debug for Journal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Journal")
            .field("edits", &self.edits.len())
            .finish_non_exhaustive()
    }
}

impl Journal {
    pub(crate) fn active(&self) -> bool {
        self.task != 0
    }

    pub(crate) fn record(
        &mut self,
        target: &Path,
        change: Arc<FileChange>,
        before: Option<Stamp>,
        after: Stamp,
    ) {
        self.revision += 1;
        self.last_written = self.task;
        self.pending_summary = true;
        let entry = Entry {
            id: self.revision,
            task: self.task,
            target: target.to_owned(),
            change,
            before,
            after,
        };
        self.bytes += entry.bytes();
        self.edits.push_back(entry);
        self.redo.clear();
        self.trim();
        self.flush();
    }

    fn trim(&mut self) {
        self.bytes = self.edits.iter().map(Entry::bytes).sum();
        while self.bytes > MAX_BYTES || self.edits.len() > MAX_EDITS {
            let removed = self.edits.pop_front().unwrap();
            self.bytes -= removed.bytes();
            self.expired = Some(removed.task);
            self.marks.retain(|_, id| *id >= removed.id);
        }
        let mut total = self.bytes;
        let mut count = self.edits.len();
        let mut keep = 0;
        for batch in self.redo.iter().rev() {
            for file in batch {
                total += file
                    .edits
                    .iter()
                    .chain(&file.revised)
                    .map(Entry::bytes)
                    .sum::<usize>();
                count += file.edits.len() + file.revised.len();
            }
            if total > MAX_BYTES || count > MAX_EDITS {
                break;
            }
            keep += 1;
        }
        self.redo.drain(..self.redo.len() - keep);
    }
}

#[derive(Clone)]
pub struct ChangeHistory {
    env: ExecutionEnv,
}

impl ExecutionEnv {
    pub fn change_history(&self) -> ChangeHistory {
        ChangeHistory { env: self.clone() }
    }

    pub(crate) fn tracking_changes(&self) -> bool {
        self.journal.lock().unwrap().active()
    }
}

pub enum Selection<'a> {
    Task,
    TaskId(u64),
    Operation(u64),
    Hunk(u64, usize),
    Redo,
    Latest,
    File(&'a str),
    Since(&'a str),
}

/// Evidence about writes the journal can still account for. The result is
/// scoped to a file and never claims ownership of individual Git hunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteEvidence {
    Current,
    Mixed,
    ChangedSince,
}

impl ChangeHistory {
    pub fn write_evidence(&self) -> BTreeMap<PathBuf, WriteEvidence> {
        let (entries, expired) = {
            let journal = self.journal().lock().unwrap();
            (journal.edits.clone(), journal.expired)
        };
        let mut by_path = BTreeMap::<PathBuf, Vec<Entry>>::new();
        for entry in entries {
            by_path.entry(entry.target.clone()).or_default().push(entry);
        }
        by_path
            .into_iter()
            .map(|(path, edits)| {
                let latest = edits.last().unwrap();
                let file = ChangedFile {
                    expected: Some(latest.after.clone()),
                    edits: vec![latest.clone()],
                    display: String::new(),
                    redo: false,
                    conflict: false,
                    revised: Vec::new(),
                };
                let evidence = if !file.matches(&self.env) {
                    WriteEvidence::ChangedSince
                } else if expired == Some(edits[0].task)
                    || edits.windows(2).any(|pair| !continuous(&pair[0], &pair[1]))
                {
                    WriteEvidence::Mixed
                } else {
                    WriteEvidence::Current
                };
                (path, evidence)
            })
            .collect()
    }

    fn journal(&self) -> &Mutex<Journal> {
        &self.env.journal
    }

    /// Local completion uses the same task boundary as /changes. Read
    /// names only. Selecting one still requires fresh review and validation.
    pub fn review_paths(&self) -> Vec<String> {
        let journal = self.journal().lock().unwrap();
        journal
            .edits
            .iter()
            .rev()
            .filter(|e| e.task == journal.last_written)
            .map(|e| e.change.path.as_str())
            .filter(|p| p.trim() == *p && !p.chars().any(char::is_control))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(String::from)
            .collect()
    }

    /// A stable list of paths from this task only, including its automatic follow-ups.
    pub fn task_paths(&self) -> Vec<PathBuf> {
        let journal = self.journal().lock().unwrap();
        journal
            .edits
            .iter()
            .filter(|entry| entry.task == journal.task)
            .map(|entry| entry.target.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Revision of the active change journal. A successful no-op write does
    /// not advance it. No journal is active for untracked requests.
    pub fn task_revision(&self) -> Option<u64> {
        let journal = self.journal().lock().unwrap();
        journal.active().then_some(journal.revision)
    }

    pub fn task_file_count(&self) -> usize {
        let j = self.journal().lock().unwrap();
        j.edits
            .iter()
            .filter(|e| e.task == j.task)
            .map(|e| &e.target)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    /// Report a chain once, even when it took several automatic runs.
    pub fn take_summary(&self) -> Option<usize> {
        if !std::mem::take(&mut self.journal().lock().unwrap().pending_summary) {
            return None;
        }
        Some(self.task_file_count())
    }

    pub fn begin_task(&self) {
        let mut journal = self.journal().lock().unwrap();
        journal.revision += 1;
        journal.task = journal.revision;
        journal.pending_summary = false;
    }

    pub fn reset(&self) {
        let mut journal = self.journal().lock().unwrap();
        *journal = Journal {
            revision: journal.revision + 1,
            ..Default::default()
        };
    }

    pub fn checkpoint(&self, name: &str) -> Result<String> {
        let mut journal = self.journal().lock().unwrap();
        let name = if name.trim().is_empty() {
            format!("cp{}", journal.revision + 1)
        } else {
            name.trim().to_owned()
        };
        ensure!(
            name != "list" && name.chars().count() <= 64 && !name.chars().any(char::is_control),
            "invalid checkpoint name"
        );
        ensure!(
            !journal.marks.contains_key(&name),
            "checkpoint already exists"
        );
        ensure!(journal.marks.len() < MAX_MARKS, "too many checkpoints");
        journal.revision += 1;
        let at = journal.revision;
        journal.marks.insert(name.clone(), at);
        journal.flush();
        Ok(name)
    }

    pub fn checkpoints(&self) -> Vec<String> {
        let journal = self.journal().lock().unwrap();
        let mut marks = journal.marks.iter().collect::<Vec<_>>();
        marks.sort_by_key(|(_, id)| *id);
        marks.into_iter().map(|(name, _)| name.clone()).collect()
    }

    pub fn review(&self, selection: Selection<'_>) -> Result<ChangeSet> {
        let target = match selection {
            Selection::File(path) => Some(self.env.resolve_paths(path)?.1),
            _ => None,
        };
        let journal = self.journal().lock().unwrap();
        let revision = journal.revision;
        let mut incomplete = false;
        let mut files = if matches!(selection, Selection::Redo) {
            journal.redo.back().cloned().unwrap_or_default()
        } else {
            let mut grouped: BTreeMap<PathBuf, Vec<Entry>> = BTreeMap::new();
            let task = match selection {
                Selection::TaskId(id) => id,
                _ => journal.last_written,
            };
            let boundary = if let Selection::Since(name) = selection {
                Some(
                    *journal
                        .marks
                        .get(name)
                        .context("unknown or expired checkpoint")?,
                )
            } else {
                None
            };
            if let Selection::Operation(id) | Selection::Hunk(id, _) = selection {
                let entry = journal
                    .edits
                    .iter()
                    .find(|e| e.id == id)
                    .context("unknown or expired operation")?;
                grouped.insert(
                    entry.target.clone(),
                    journal
                        .edits
                        .iter()
                        .filter(|e| e.target == entry.target && e.id >= id)
                        .cloned()
                        .collect(),
                );
            } else if matches!(selection, Selection::Latest) {
                if let Some(entry) = journal.edits.iter().rev().find(|e| e.task == task) {
                    grouped.insert(entry.target.clone(), vec![entry.clone()]);
                }
            } else {
                incomplete = boundary.is_none() && journal.expired == Some(task);
                for entry in &journal.edits {
                    if boundary.map_or(entry.task == task, |mark| entry.id > mark)
                        && target.as_ref().is_none_or(|p| p == &entry.target)
                    {
                        grouped
                            .entry(entry.target.clone())
                            .or_default()
                            .push(entry.clone());
                    }
                }
            }
            grouped
                .into_iter()
                .map(|(path, edits)| ChangedFile {
                    display: path
                        .strip_prefix(&self.env.workdir)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                    expected: Some(edits.last().unwrap().after.clone()),
                    edits,
                    revised: Vec::new(),
                    conflict: false,
                    redo: false,
                })
                .collect()
        };
        drop(journal);
        let root = self.env.workdir.canonicalize()?;
        for file in &mut files {
            file.display = file
                .target()
                .strip_prefix(&root)
                .unwrap_or(file.target())
                .display()
                .to_string();
            if let Selection::Hunk(_, n) = selection {
                file.selective(Some(n))?;
            } else if matches!(selection, Selection::Operation(_)) {
                file.selective(None)?;
            }
            file.conflict = !file.matches(&self.env);
        }
        Ok(ChangeSet {
            history: self.clone(),
            revision,
            files,
            incomplete,
        })
    }
}

#[derive(Clone)]
pub struct ChangedFile {
    expected: Option<Stamp>,
    redo: bool,
    revised: Vec<Entry>,
    display: String,
    edits: Vec<Entry>,
    conflict: bool,
}

impl ChangedFile {
    pub fn path(&self) -> &str {
        &self.display
    }
    pub fn conflict(&self) -> bool {
        self.conflict
    }
    pub fn created(&self) -> bool {
        self.base().is_none()
    }
    pub fn operations(&self) -> usize {
        self.edits.len()
    }
    fn last(&self) -> &Entry {
        self.edits.last().unwrap()
    }
    fn target(&self) -> &Path {
        &self.last().target
    }

    // Never include a user's intervening edit in the displayed diff.
    pub fn segments(&self) -> impl Iterator<Item = (Option<&str>, &str)> {
        self.edits.chunk_by(continuous).map(|group| {
            let base = if self.revised.is_empty() {
                group[0].change.before.as_deref()
            } else {
                self.base()
            };
            (base, group.last().unwrap().change.after.as_str())
        })
    }

    fn base(&self) -> Option<&str> {
        self.revised
            .last()
            .map(|e| e.change.after.as_str())
            .or(self.edits[0].change.before.as_deref())
    }

    fn current(&self) -> Option<&str> {
        if self.redo {
            self.base()
        } else {
            Some(&self.last().change.after)
        }
    }
    fn desired(&self) -> Option<&str> {
        if self.redo {
            Some(&self.last().change.after)
        } else {
            self.base()
        }
    }
    fn matches(&self, env: &ExecutionEnv) -> bool {
        self.edits.windows(2).all(|p| continuous(&p[0], &p[1]))
            && self.matches_state(env, self.current(), self.expected.as_ref())
    }

    fn matches_state(
        &self,
        env: &ExecutionEnv,
        content: Option<&str>,
        stamp: Option<&Stamp>,
    ) -> bool {
        if self.edits.iter().any(|entry| {
            !env.resolve_paths(&entry.change.path)
                .is_ok_and(|(_, target)| target == entry.target)
        }) {
            return false;
        }
        let Some(text) = content else {
            return stamp.is_none()
                && fs::symlink_metadata(self.target())
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        };
        if stamp.is_none() || Stamp::read(self.target()).as_ref().ok() != stamp {
            return false;
        }
        let mut bytes = Vec::new();
        fs::File::open(self.target())
            .and_then(|file| file.take(text.len() as u64 + 1).read_to_end(&mut bytes))
            .is_ok()
            && bytes == text.as_bytes()
    }
}

fn continuous(a: &Entry, b: &Entry) -> bool {
    b.before.as_ref() == Some(&a.after)
        && b.change.before.as_deref() == Some(a.change.after.as_str())
}

/// Opaque, single-use plan. Only the exact history revision reviewed by the
/// user can be applied, and every target is revalidated after confirmation.
pub struct ChangeSet {
    history: ChangeHistory,
    revision: u64,
    files: Vec<ChangedFile>,
    incomplete: bool,
}

impl ChangeSet {
    /// Keep the exact reviewed target, even for aliases or awkward display names.
    pub fn single(mut self, index: usize) -> Option<Self> {
        if self.is_redo() || index >= self.files.len() {
            return None;
        }
        let file = self.files.swap_remove(index);
        self.files = vec![file];
        Some(self)
    }

    pub fn files(&self) -> &[ChangedFile] {
        &self.files
    }
    pub fn incomplete(&self) -> bool {
        self.incomplete
    }
    pub fn can_restore(&self) -> bool {
        !self.incomplete && !self.files.is_empty() && !self.files.iter().any(ChangedFile::conflict)
    }

    /// Check that the workspace still corresponds to a reviewed snapshot.
    pub fn still_current(&self) -> bool {
        self.can_restore() && self.validate().is_ok()
    }

    pub fn is_redo(&self) -> bool {
        self.files.first().is_some_and(|f| f.redo)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.history.journal().lock().unwrap().revision == self.revision,
            "change history has moved"
        );
        if let Some(file) = self
            .files
            .iter()
            .find(|file| !file.matches(&self.history.env))
        {
            bail!("file changed: {}", file.path());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{EditTool, WriteTool};
    use baiji_agent::AgentTool;
    use serde_json::json;

    struct Workspace {
        dir: tempfile::TempDir,
        history: ChangeHistory,
        write: WriteTool,
        edit: EditTool,
    }
    impl Workspace {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = Arc::new(ExecutionEnv::new(dir.path()));
            let history = env.change_history();
            history.begin_task();
            Self {
                dir,
                history,
                write: WriteTool::new(env.clone()),
                edit: EditTool::new(env),
            }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }
        async fn write(&self, name: &str, text: &str) {
            let result = self
                .write
                .execute(json!({"path":name,"content":text}))
                .await
                .unwrap();
            assert!(!result.is_error, "{}", result.content);
        }
        fn review(&self, selection: Selection<'_>) -> ChangeSet {
            self.history.review(selection).unwrap()
        }
    }

    #[tokio::test]
    async fn committed_snapshots_preserve_dirty_content_and_support_repeated_undo() {
        let w = Workspace::new();
        let start = "uncommitted change\r\n第一行\nlast";
        fs::write(w.path("a"), start).unwrap();
        w.write("a", "one\ntwo\n").await;
        let args = json!({"path":"./a","edits":[
            {"old_string":"one","new_string":"1"},
            {"old_string":"two","new_string":"2"}]});
        let proposal = w.edit.prepare_file_change(&args).await.unwrap().unwrap();
        assert_eq!(w.review(Selection::Task).files()[0].operations(), 1);
        assert!(!proposal.apply.await.is_error);
        let set = w.review(Selection::Task);
        assert!(set.can_restore());
        assert_eq!(set.files().len(), 1);
        assert_eq!(set.files()[0].operations(), 2);
        assert_eq!(
            set.files()[0].segments().collect::<Vec<_>>(),
            [(Some(start), "1\n2\n")]
        );
        w.review(Selection::Latest).restore().await.unwrap();
        assert_eq!(w.read("a"), "one\ntwo\n");
        w.review(Selection::Latest).restore().await.unwrap();
        assert_eq!(w.read("a"), start);
        assert!(w.review(Selection::Task).files().is_empty());
    }

    #[tokio::test]
    async fn noops_unapproved_previews_failed_edits_and_denied_paths_are_not_changes() {
        let w = Workspace::new();
        fs::write(w.path("a"), "original").unwrap();
        w.write("a", "original").await;
        let proposal = w
            .write
            .prepare_file_change(&json!({"path":"a","content":"new"}))
            .await
            .unwrap()
            .unwrap();
        drop(proposal);
        for path in ["a", "../outside"] {
            let out = w
                .edit
                .execute(json!({"path":path,"old_string":"missing","new_string":"x"}))
                .await
                .unwrap();
            assert!(out.is_error);
        }
        assert!(w.review(Selection::Task).files().is_empty());
        assert_eq!(w.read("a"), "original");
    }

    #[tokio::test]
    async fn per_file_and_task_undo_distinguish_creation_from_overwriting_empty_files() {
        let w = Workspace::new();
        fs::write(w.path("empty"), "").unwrap();
        w.write("empty", "one").await;
        w.write("new dir/new.txt", "created").await;
        w.write("empty", "two").await;
        assert_eq!(w.history.task_file_count(), 2);
        let file = w.review(Selection::File("./empty"));
        assert!(!file.files()[0].created());
        assert_eq!(file.restore().await.unwrap(), 1);
        assert_eq!(w.read("empty"), "");
        assert_eq!(w.read("new dir/new.txt"), "created");
        let rest = w.review(Selection::Task);
        assert!(rest.files()[0].created());
        rest.restore().await.unwrap();
        assert!(!w.path("new dir/new.txt").exists());
        assert!(w.path("new dir").is_dir());
    }

    #[tokio::test]
    async fn checkpoints_span_tasks_and_invalidate_later_branches() {
        let w = Workspace::new();
        fs::write(w.path("a"), "original").unwrap();
        let cp = w.history.checkpoint("").unwrap();
        w.write("a", "first").await;
        w.history.checkpoint("中文名称").unwrap();
        assert!(w.history.checkpoint("中文名称").is_err());
        w.history.begin_task();
        assert_eq!(w.history.task_file_count(), 0);
        assert_eq!(w.review(Selection::Task).files().len(), 1);
        w.write("b", "second").await;
        w.write("a", "third").await;
        w.review(Selection::Since("中文名称"))
            .restore()
            .await
            .unwrap();
        assert_eq!(w.read("a"), "first");
        assert!(!w.path("b").exists());
        w.review(Selection::Since(&cp)).restore().await.unwrap();
        assert_eq!(w.read("a"), "original");
        assert_eq!(w.history.checkpoints(), [cp]);
        assert!(w.history.review(Selection::Since("中文名称")).is_err());
    }

    #[tokio::test]
    async fn late_external_change_blocks_the_whole_batch_before_publication() {
        let w = Workspace::new();
        w.write("a", "created").await;
        w.write("z", "original").await;
        let plan = w.review(Selection::Task);
        assert!(plan.can_restore());
        fs::write(w.path("z"), "mine").unwrap();
        assert!(plan.restore().await.is_err());
        assert_eq!(w.read("a"), "created");
        assert_eq!(w.read("z"), "mine");
        let review = w.review(Selection::Task);
        assert!(review.files()[1].conflict());
        assert!(!review.can_restore());
        assert_eq!(w.history.task_file_count(), 2);
    }

    #[tokio::test]
    async fn intervening_user_edits_split_diffs_and_block_bulk_rewind() {
        let w = Workspace::new();
        w.write("a", "first").await;
        fs::write(w.path("a"), "my version").unwrap();
        w.write("a", "last").await;
        let all = w.review(Selection::Task);
        assert_eq!(
            all.files()[0].segments().collect::<Vec<_>>(),
            [(None, "first"), (Some("my version"), "last")]
        );
        assert!(all.restore().await.is_err());
        w.review(Selection::Latest).restore().await.unwrap();
        assert_eq!(w.read("a"), "my version");
        assert!(!w.review(Selection::Latest).can_restore());
    }

    #[tokio::test]
    async fn stale_reviews_and_session_switches_cannot_restore_old_snapshots() {
        let w = Workspace::new();
        w.write("a", "one").await;
        let first = w.review(Selection::Latest);
        w.write("b", "two").await;
        assert!(first.restore().await.is_err());
        w.history.checkpoint("cp").unwrap();
        let stale = w.review(Selection::Task);
        w.history.reset();
        assert!(stale.restore().await.is_err());
        assert!(w.history.checkpoints().is_empty());
        assert!(w.review(Selection::Task).files().is_empty());
        assert_eq!(w.read("a"), "one");
        assert_eq!(w.read("b"), "two");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn same_text_replacement_and_symlink_redirection_block_restore() {
        let w = Workspace::new();
        w.write("a", "same").await;
        fs::write(w.path("other"), "same").unwrap();
        fs::rename(w.path("other"), w.path("a")).unwrap();
        assert!(!w.review(Selection::Latest).can_restore());
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("b"), "same").unwrap();
        w.write("b", "same").await;
        let p = w.review(Selection::Latest);
        fs::rename(w.path("b"), w.path("backup")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("b"), w.path("b")).unwrap();
        assert!(p.restore().await.is_err());
        assert_eq!(w.read("b"), "same");
        assert!(w.path("b").is_symlink());
        assert_eq!(w.read("backup"), "same");
    }

    #[tokio::test]
    async fn expired_checkpoints_cannot_turn_into_partial_restores() {
        let w = Workspace::new();
        w.history.checkpoint("start").unwrap();
        w.write("a", "one").await;
        {
            let mut journal = w.history.journal().lock().unwrap();
            let current = journal.edits.back().unwrap().clone();
            for i in 0..MAX_EDITS {
                let (old, new) = if i % 2 == 0 {
                    ("one", "two")
                } else {
                    ("two", "one")
                };
                journal.record(
                    &current.target,
                    Arc::new(FileChange {
                        path: "a".into(),
                        before: Some(old.into()),
                        after: new.into(),
                        replacements: None,
                    }),
                    Some(current.after.clone()),
                    current.after.clone(),
                );
            }
            assert_eq!(journal.edits.len(), MAX_EDITS);
            assert!(journal.bytes <= MAX_BYTES);
        }
        assert!(w.history.checkpoints().is_empty());
        assert!(w.history.review(Selection::Since("start")).is_err());
        let all = w.review(Selection::Task);
        assert!(all.incomplete());
        assert!(!all.can_restore());
        assert!(w.review(Selection::Latest).can_restore());
        assert_eq!(w.history.take_summary(), Some(1));
        assert!(w.history.take_summary().is_none());
        w.history.begin_task();
        w.write("b", "next task").await;
        let next = w.review(Selection::Task);
        assert!(next.can_restore());
        assert_eq!(next.files()[0].path(), "b");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restore_preserves_executable_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let w = Workspace::new();
        let script = w.path("script");
        fs::write(&script, "old").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
        w.write("script", "new").await;
        w.review(Selection::Task).restore().await.unwrap();
        assert_eq!(
            script.metadata().unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(w.read("script"), "old");
    }
}
