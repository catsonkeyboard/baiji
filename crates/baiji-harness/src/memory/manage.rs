//! A local review owns a project revision. The agent never receives
//! management actions or a local-only record through its tool interface.
use super::*;
use std::{collections::HashMap, fmt, sync::Arc};
type Checked<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Changed,
    Read,
    Write,
    Invalid,
    Expiry,
    NotFound,
    Ambiguous,
    Empty,
    Full,
    Unresolved,
    Path,
    Exists,
    Format,
    Limit,
    Plan,
    Unavailable,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self{
            Self::Busy=>"Project memory is busy. Try again when idle.",
            Self::Changed=>"Project memory changed. Reload with F5 and review again.",
            Self::Read=>"Cannot read project memory. Check the JSONL file and timestamps.",
            Self::Write=>"Could not publish the reviewed snapshot.",
            Self::Invalid=>"Enter 1–2000 characters of text without control characters.",
            Self::Expiry=>"Use keep, never, positive days or a future RFC 3339 date.",
            Self::NotFound=>"No matching memory.",
            Self::Ambiguous=>"Ambiguous ID or conflicting duplicates. Resolve duplicates first.",
            Self::Empty=>"No eligible entries or changes.",
            Self::Full=>"The project limit is 200 entries. Review expired entries first.",
            Self::Unresolved=>"Resolve each conflict before saving.",
            Self::Path=>"Use a workspace JSON or JSONL file under an existing directory. Links are excluded.",
            Self::Exists=>"The destination already exists. Choose a new filename.",
            Self::Format=>"Invalid memory import. Check the fields, format and dates.",
            Self::Limit=>"Memory file or import exceeds the size or entry limit.",
            Self::Plan=>"Exit plan mode before writing a file in the workspace.",
            Self::Unavailable=>"Project memory is unavailable.",
        })
    }
}
impl std::error::Error for Error {}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Active,
    Pinned,
    Local,
    Expired,
}
impl Filter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Active,
            Self::Active => Self::Pinned,
            Self::Pinned => Self::Local,
            Self::Local => Self::Expired,
            Self::Expired => Self::All,
        }
    }
}

pub enum Expiry {
    Keep,
    Never,
    Days(u64),
    Until(String),
}
impl Expiry {
    pub fn parse(text: &str) -> Checked<Self> {
        match text.trim() {
            "keep" | "" => Ok(Self::Keep),
            "never" => Ok(Self::Never),
            value
                if let Ok(days) = value.parse::<u64>()
                    && days > 0 =>
            {
                deadline(days, OffsetDateTime::now_utc())?;
                Ok(Self::Days(days))
            }
            value => {
                let t = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| Error::Expiry)?;
                if t <= OffsetDateTime::now_utc() {
                    return Err(Error::Expiry);
                }
                Ok(Self::Until(value.into()))
            }
        }
    }
    fn value(self, original: Option<String>, now: OffsetDateTime) -> Checked<Option<String>> {
        match self {
            Self::Keep => Ok(original),
            Self::Never => Ok(None),
            Self::Days(n) if n > 0 => deadline(n, now).map(Some),
            Self::Until(value)
                if OffsetDateTime::parse(&value, &Rfc3339).is_ok_and(|t| t > now) =>
            {
                Ok(Some(value))
            }
            _ => Err(Error::Expiry),
        }
    }
}
fn deadline(days: u64, now: OffsetDateTime) -> Checked<String> {
    i32::try_from(days)
        .ok()
        .and_then(|days| now.checked_add(time::Duration::days(i64::from(days))))
        .filter(|until| until.year() <= 9999)
        .map(crate::utc_timestamp)
        .ok_or(Error::Expiry)
}

pub(super) fn validate_fact(fact: &str) -> Checked<()> {
    if fact.trim().is_empty()
        || fact.chars().count() > MAX_ENTRY_CHARS
        || fact
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}
pub(super) fn new_entry(
    project: &str,
    fact: String,
    kind: MemoryKind,
    days: Option<u64>,
    source: String,
    now: OffsetDateTime,
) -> Checked<MemoryEntry> {
    validate_fact(&fact)?;
    let mut item = MemoryEntry {
        id: String::new(),
        fact: fact.trim().into(),
        kind,
        learned_at: crate::utc_timestamp(now),
        updated_at: None,
        pinned: false,
        local_only: false,
        source,
        valid_until: days.map(|d| deadline(d, now)).transpose()?,
    };
    item.identify(project, 0);
    Ok(item)
}

pub struct Edit {
    pub fact: String,
    pub kind: MemoryKind,
    pub expiry: Expiry,
    pub local_only: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Add,
    Edit,
    Delete,
    Pin,
    Privacy,
    Purge,
    Merge,
    Import,
    Export,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Apply,
    Pending,
    Keep,
    Replace,
    Both,
    Merge,
}

pub struct Change {
    pub(super) before: Option<MemoryEntry>,
    pub(super) after: Option<MemoryEntry>,
    pub(super) choice: Choice,
}
impl Change {
    pub fn before(&self) -> Option<&MemoryEntry> {
        self.before.as_ref()
    }
    pub fn after(&self) -> Option<&MemoryEntry> {
        self.after.as_ref()
    }
    pub fn choice(&self) -> Choice {
        self.choice
    }
    pub fn result(&self) -> Option<MemoryEntry> {
        let Some(old) = &self.before else {
            return self.after.clone();
        };
        match self.choice {
            Choice::Keep => Some(old.clone()),
            Choice::Merge => Some(merge(old.clone(), self.after.as_ref()?)),
            Choice::Replace | Choice::Both => {
                let mut item = self.after.clone()?;
                item.local_only |= old.local_only;
                if self.choice == Choice::Replace {
                    item.pinned |= old.pinned;
                    item.id = old.id.clone();
                }
                Some(item)
            }
            _ => self.after.clone(),
        }
    }
    pub fn same_text(&self) -> bool {
        matches!((&self.before,&self.after),(Some(a),Some(b)) if a.label()==b.label())
    }
}

pub struct Review {
    pub(super) project: String,
    pub(super) revision: [u8; 32],
    pub(super) operation: Operation,
    pub(super) changes: Vec<Change>,
    pub(super) skipped: usize,
}
impl Review {
    pub fn operation(&self) -> Operation {
        self.operation
    }
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }
    pub fn skipped(&self) -> usize {
        self.skipped
    }
    pub fn pending(&self) -> usize {
        self.changes
            .iter()
            .filter(|c| c.choice == Choice::Pending)
            .count()
    }
    pub fn choose(&mut self, index: usize, choice: Choice) -> Checked<()> {
        let change = self.changes.get_mut(index).ok_or(Error::NotFound)?;
        if change.choice == Choice::Apply
            || !match choice {
                Choice::Keep | Choice::Replace => true,
                Choice::Merge => change.same_text(),
                Choice::Both => !change.same_text(),
                _ => false,
            }
        {
            return Err(Error::Ambiguous);
        }
        change.choice = choice;
        Ok(())
    }
}

/// Merging must never unpin, publish local notes or extend their visibility.
pub(super) fn merge(mut old: MemoryEntry, other: &MemoryEntry) -> MemoryEntry {
    old.local_only |= other.local_only;
    old.pinned |= other.pinned;
    if let Some(other_date) = other.valid_until.as_ref()
        && old.valid_until.as_ref().is_none_or(|value| {
            OffsetDateTime::parse(other_date, &Rfc3339).ok()
                < OffsetDateTime::parse(value, &Rfc3339).ok()
        })
    {
        old.valid_until = Some(other_date.clone());
    }
    old
}

pub struct Book {
    pub(super) store: Arc<MemoryStore>,
    pub(super) project: String,
    pub(super) revision: [u8; 32],
    pub(super) entries: Vec<MemoryEntry>,
}

impl crate::AgentHarness {
    pub fn memory_book(&self) -> Checked<Book> {
        let (store, key) = self.memory.as_ref().ok_or(Error::Unavailable)?;
        Book::open(store.clone(), key.clone())
    }
}

impl Book {
    pub fn open(store: Arc<MemoryStore>, project: String) -> Checked<Self> {
        let (revision, entries) = store.snapshot(&project).map_err(|_| Error::Read)?;
        Ok(Self {
            store,
            project,
            revision,
            entries,
        })
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn entries(&self) -> &[MemoryEntry] {
        &self.entries
    }
    pub fn refresh(&mut self) -> Checked<()> {
        let (revision, entries) = self
            .store
            .snapshot(&self.project)
            .map_err(|_| Error::Read)?;
        self.revision = revision;
        self.entries = entries;
        Ok(())
    }
    pub fn find(&self, query: &str, category: Option<MemoryKind>, filter: Filter) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let mut hits: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let visible = match filter {
                    Filter::All => true,
                    Filter::Active => !e.expired() && !e.local_only,
                    Filter::Pinned => e.pinned,
                    Filter::Local => e.local_only,
                    Filter::Expired => e.expired(),
                };
                (visible
                    && category.is_none_or(|k| k == e.kind)
                    && (query.is_empty()
                        || e.fact.to_lowercase().contains(&query)
                        || e.id.starts_with(&query)
                        || e.kind.as_str().contains(&query)))
                .then_some(i)
            })
            .collect();
        hits.sort_by_cached_key(|&i| {
            let e = &self.entries[i];
            (e.expired(), std::cmp::Reverse(e.order()))
        });
        hits
    }
    pub fn entry(&self, prefix: &str) -> Checked<&MemoryEntry> {
        if prefix.is_empty() {
            return Err(Error::NotFound);
        }
        let mut matches = self
            .entries
            .iter()
            .filter(|entry| entry.id.starts_with(prefix));
        let e = matches.next().ok_or(Error::NotFound)?;
        if matches.next().is_some() {
            return Err(Error::Ambiguous);
        }
        Ok(e)
    }

    pub(super) fn review(
        &self,
        operation: Operation,
        changes: Vec<Change>,
        skipped: usize,
    ) -> Checked<Review> {
        if changes.is_empty() {
            return Err(Error::Empty);
        }
        Ok(Review {
            project: self.project.clone(),
            revision: self.revision,
            operation,
            changes,
            skipped,
        })
    }
    pub fn edit(&self, id: Option<&str>, edit: Edit) -> Checked<Review> {
        let now = OffsetDateTime::now_utc();
        let original = id.map(|s| self.entry(s).cloned()).transpose()?;
        let mut new = new_entry(
            &self.project,
            edit.fact,
            edit.kind,
            None,
            "user".into(),
            now,
        )?;
        new.pinned = edit.pinned;
        new.local_only = edit.local_only;
        if let Some(old) = &original {
            new.id = old.id.clone();
            new.learned_at = old.learned_at.clone();
            new.updated_at = Some(crate::utc_timestamp(now));
        }
        new.valid_until = edit
            .expiry
            .value(original.as_ref().and_then(|o| o.valid_until.clone()), now)?;
        let mut matches = self
            .entries
            .iter()
            .filter(|e| e.id != new.id && e.label() == new.label());
        let duplicate = matches.next();
        if duplicate.is_some() && (original.is_some() || matches.next().is_some()) {
            return Err(Error::Ambiguous);
        }
        let choice = if duplicate.is_some() {
            Choice::Pending
        } else {
            Choice::Apply
        };
        let op = if original.is_some() {
            Operation::Edit
        } else {
            Operation::Add
        };
        self.review(
            op,
            vec![Change {
                before: original.or_else(|| duplicate.cloned()),
                after: Some(new),
                choice,
            }],
            0,
        )
    }

    pub fn action(&self, id: &str, operation: Operation) -> Checked<Review> {
        let before = self.entry(id)?.clone();
        let mut after = before.clone();
        match operation {
            Operation::Pin => after.pinned = !after.pinned,
            Operation::Privacy => after.local_only = !after.local_only,
            Operation::Delete => {}
            _ => return Err(Error::Invalid),
        }
        after.updated_at = Some(crate::utc_timestamp(OffsetDateTime::now_utc()));
        self.review(
            operation,
            vec![Change {
                before: Some(before),
                after: (operation != Operation::Delete).then_some(after),
                choice: Choice::Apply,
            }],
            0,
        )
    }
    pub fn purge(&self) -> Checked<Review> {
        let changes = self
            .entries
            .iter()
            .filter(|e| e.expired() && !e.pinned)
            .map(|e| Change {
                before: Some(e.clone()),
                after: None,
                choice: Choice::Apply,
            })
            .collect();
        self.review(Operation::Purge, changes, 0)
    }
    pub fn merge_duplicates(&self) -> Checked<Review> {
        let mut groups: HashMap<String, Vec<&MemoryEntry>> = HashMap::new();
        for e in &self.entries {
            groups.entry(e.label()).or_default().push(e);
        }
        let mut changes = Vec::new();
        let mut groups: Vec<_> = groups.into_values().filter(|v| v.len() > 1).collect();
        groups.sort_by_key(|v| v[0].id.clone());
        for mut group in groups {
            group.sort_by_key(|e| std::cmp::Reverse(e.order()));
            let first = group[0];
            let mut merged = first.clone();
            for &item in &group[1..] {
                merged = merge(merged, item);
                changes.push(Change {
                    before: Some(item.clone()),
                    after: None,
                    choice: Choice::Apply,
                });
            }
            changes.push(Change {
                before: Some(first.clone()),
                after: Some(merged),
                choice: Choice::Apply,
            });
        }
        self.review(Operation::Merge, changes, 0)
    }
    pub(super) fn guard(&self, review: &Review) -> Checked<MemoryWriter<'_>> {
        if self.project != review.project || self.revision != review.revision {
            return Err(Error::Changed);
        }
        let lock = self
            .store
            .lock_file(&self.project)
            .map_err(|_| Error::Write)?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => Error::Busy,
            _ => Error::Write,
        })?;
        let guard = MemoryWriter {
            store: &self.store,
            project: &self.project,
            _lock: lock,
            cancel: None,
        };
        if self
            .store
            .snapshot(&self.project)
            .map_err(|_| Error::Read)?
            .0
            != review.revision
        {
            return Err(Error::Changed);
        }
        Ok(guard)
    }
    pub fn apply(&mut self, review: &Review) -> Checked<usize> {
        if review.operation == Operation::Export {
            return Err(Error::Invalid);
        }
        if review.pending() > 0 {
            return Err(Error::Unresolved);
        }
        let mut next = self.entries.clone();
        let mut count = 0;
        let now = OffsetDateTime::now_utc();
        for (index, change) in review.changes.iter().enumerate() {
            if change.choice == Choice::Keep {
                continue;
            }
            let mut after = change.result();
            if let Some(old) = &change.before {
                if change.choice == Choice::Both {
                    let item = after.as_mut().ok_or(Error::Invalid)?;
                    item.id.clear();
                    item.learned_at = crate::utc_timestamp(now);
                    item.updated_at = None;
                    item.identify(&self.project, index);
                } else {
                    next.retain(|e| e.id != old.id);
                    if let Some(item) = &mut after
                        && matches!(change.choice, Choice::Merge | Choice::Replace)
                    {
                        item.updated_at = Some(crate::utc_timestamp(now));
                    }
                }
            }
            if let Some(new) = after {
                new.validate().map_err(|_| Error::Invalid)?;
                if next.iter().any(|e| e.id == new.id) {
                    return Err(Error::Ambiguous);
                }
                next.push(new);
            }
            count += 1;
        }
        if next.len() > MAX_ENTRIES {
            return Err(Error::Full);
        }
        let writer = self.guard(review)?;
        if count == 0 {
            return Ok(0);
        }
        let revision = writer.write_all(&next).map_err(|_| Error::Write)?;
        drop(writer);
        self.revision = revision;
        self.entries = next;
        Ok(count)
    }
}
