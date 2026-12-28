//! TUI access to the same project book used by prompt assembly and tools.
//! Transfer destinations are selected locally and rechecked on confirmation.
use crate::{SessionManager, references};
pub use baiji_harness::{
    MemoryEntry as Entry, MemoryKind as Kind,
    memory::{
        Book, Change, Choice, Edit, Error, Expiry, Filter, MAX_ENTRIES, MAX_ENTRY_CHARS,
        MAX_FILE_BYTES, MAX_PROMPT_ENTRIES, Operation, Review,
    },
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Error>;

pub struct Pending {
    pub review: Review,
    path: Option<String>,
}
impl From<Review> for Pending {
    fn from(review: Review) -> Self {
        Self { review, path: None }
    }
}
impl Pending {
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }
}

fn path(root: &Path, raw: &str, export: bool) -> Result<(PathBuf, bool)> {
    let env = references::workspace(root).map_err(|_| Error::Path)?;
    let p = Path::new(raw);
    let name = p.file_name().and_then(|s| s.to_str()).ok_or(Error::Path)?;
    if raw.len() > 1024
        || raw.starts_with('~')
        || raw.contains('\\')
        || raw.ends_with('/')
        || raw.chars().any(char::is_control)
        || references::sensitive(name)
    {
        return Err(Error::Path);
    }
    let lines = match p.extension().and_then(|s| s.to_str()) {
        Some("json") => false,
        Some("jsonl") => true,
        _ => return Err(Error::Path),
    };
    if export {
        let parent = p
            .parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let parent = references::resolve(&env, parent).map_err(|_| Error::Path)?;
        if !parent.is_dir() {
            return Err(Error::Path);
        }
        let dest = parent.join(name);
        match fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((dest, lines)),
            Ok(meta) if meta.is_file() => Err(Error::Exists),
            _ => Err(Error::Path),
        }
    } else {
        let src = references::resolve(&env, raw).map_err(|_| Error::Path)?;
        if !src.is_file() {
            return Err(Error::Path);
        }
        Ok((src, lines))
    }
}

impl SessionManager {
    pub fn memory_book(&self) -> Result<Book> {
        self.harness
            .try_lock()
            .map_err(|_| Error::Busy)?
            .memory_book()
    }

    fn check_book(&self, book: &Book) -> Result<&Path> {
        let root = self.workdir().ok_or(Error::Unavailable)?;
        if baiji_harness::project_key(root) != book.project() {
            return Err(Error::Changed);
        }
        Ok(root)
    }

    pub fn memory_transfer(
        &self,
        book: &Book,
        operation: Operation,
        name: &str,
    ) -> Result<Pending> {
        let root = self.check_book(book)?;
        let export = operation == Operation::Export;
        if export && self.plan_mode() {
            return Err(Error::Plan);
        }
        let (file, lines) = path(root, name, export)?;
        let review = match operation {
            Operation::Export => book.preview_export()?,
            Operation::Import => {
                let file = fs::File::open(file).map_err(|_| Error::Path)?;
                let meta = file.metadata().map_err(|_| Error::Read)?;
                if !meta.is_file() {
                    return Err(Error::Path);
                }
                if meta.len() > MAX_FILE_BYTES {
                    return Err(Error::Limit);
                }
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| Error::Read)?;
                book.preview_import(&bytes, lines)?
            }
            _ => return Err(Error::Invalid),
        };
        Ok(Pending {
            review,
            path: Some(name.to_owned()),
        })
    }

    pub fn confirm_memory(&self, book: &mut Book, pending: &Pending) -> Result<usize> {
        let _guard = self.harness.try_lock().map_err(|_| Error::Busy)?;
        let root = self.check_book(book)?;
        if pending.review.operation() == Operation::Export {
            if self.plan_mode() {
                return Err(Error::Plan);
            }
            let (dest, lines) = path(root, pending.path().ok_or(Error::Path)?, true)?;
            book.export(&pending.review, &dest, lines)
        } else {
            book.apply(&pending.review)
        }
    }
}
