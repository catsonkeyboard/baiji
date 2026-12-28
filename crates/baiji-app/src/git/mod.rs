//! Workspace-scoped Git inspection shared by the TUI and explicit references.
//! A branch mutation requires a separately confirmed, revision-bound plan.
pub mod advice;
mod branch;
mod commit;
mod patch;
mod runner;
mod status;
#[cfg(test)]
mod tests;
use crate::references::LineRange;
pub use branch::{BranchAction, BranchPlan};
pub use commit::CommitPlan;
pub use patch::{Patch, PatchKind};
use runner::{bytes, decode, run, text};
pub use status::{Change, Status};
use std::path::{Component, Path, PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    NotRepository,
    InvalidPath,
    UnsafeConfig,
    TooLarge,
    Encoding,
    Timeout,
    Failed,
    NoCommit,
    InvalidBranch,
    Dirty,
    Stale,
    RootOnly,
    Operation,
    InvalidRevision,
    NoChanges,
    CommitPolicy,
    Incomplete,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::CommitPolicy=>"local commit requires a configured repository identity, an attached branch and no signing or commit hooks",
            Self::Incomplete=>"this patch is incomplete or unsuitable for a local commit",
            Self::Unavailable => "Git executable unavailable",
            Self::NotRepository => "not a Git working tree",
            Self::InvalidPath => "invalid, protected or out-of-workspace path",
            Self::UnsafeConfig => "external Git filters configured",
            Self::TooLarge => "Git output exceeds the inspection limit",
            Self::Encoding => "Git output is not UTF-8 text",
            Self::Timeout => "Git timed out; check the repository state",
            Self::Failed => "Git command failed; check repository state and paths",
            Self::NoCommit => "no commit yet",
            Self::InvalidBranch => "invalid, unavailable or duplicate local branch",
            Self::Dirty => "branch switch requires a clean working tree and index",
            Self::Stale => "repository changed after review",
            Self::RootOnly => "branch changes require the repository root",
            Self::Operation => "finish the pending Git operation first",
            Self::InvalidRevision => "expected an existing hexadecimal commit ID",
            Self::NoChanges => "no eligible changes for this Git reference",
        })
    }
}
impl std::error::Error for Error {}

const VIEW: usize = 256 * 1024;

pub struct Repository {
    dir: PathBuf,
    root: PathBuf,
    metadata: PathBuf,
}

pub struct Text {
    pub content: String,
    pub truncated: bool,
}

fn valid_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|p| matches!(p, Component::Normal(_) | Component::CurDir))
}

fn attachable(path: &Path) -> bool {
    valid_path(path)
        && path
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control) && !s.contains('\\'))
        && !path
            .iter()
            .any(|p| crate::references::sensitive(&p.to_string_lossy()))
}

impl Repository {
    pub fn open(dir: &Path) -> Result<Self> {
        let dir = dir.canonicalize().map_err(|_| Error::InvalidPath)?;
        let info = text(
            &dir,
            &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
        )
        .map_err(|e| {
            if e == Error::Failed {
                Error::NotRepository
            } else {
                e
            }
        })?;
        let mut lines = info.split('\n');
        let root = PathBuf::from(lines.next().ok_or(Error::NotRepository)?);
        let metadata = PathBuf::from(lines.next().ok_or(Error::NotRepository)?);
        if lines.next().is_some() || !dir.starts_with(&root) || !metadata.is_absolute() {
            return Err(Error::NotRepository);
        }
        let keys = bytes(&dir, &["config", "--null", "--name-only", "--list"])?;
        // Even status can invoke a clean filter. Reject repository-provided
        // drivers rather than silently changing their conversion semantics.
        if keys.split(|b| *b == 0).any(|k| {
            let key = String::from_utf8_lossy(k).to_ascii_lowercase();
            key.starts_with("filter.")
                && [".clean", ".smudge", ".process"]
                    .iter()
                    .any(|s| key.ends_with(s))
        }) {
            return Err(Error::UnsafeConfig);
        }
        Ok(Self {
            dir,
            root,
            metadata,
        })
    }

    fn path(&self, raw: &str) -> Result<()> {
        let path = Path::new(raw);
        if !attachable(path) || raw.len() > 4096 {
            return Err(Error::InvalidPath);
        }
        let mut next = self.dir.clone();
        for part in path.iter() {
            next.push(part);
            if let Ok(meta) = std::fs::symlink_metadata(&next)
                && meta.is_symlink()
            {
                return Err(Error::InvalidPath);
            }
        }
        Ok(())
    }

    fn commit(&self, revision: &str) -> Result<String> {
        if revision != "HEAD"
            && (!(7..=64).contains(&revision.len())
                || !revision.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(Error::InvalidRevision);
        }
        let id = text(
            &self.dir,
            &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        )
        .map_err(|e| match e {
            Error::Failed if revision == "HEAD" => Error::NoCommit,
            Error::Failed => Error::InvalidRevision,
            _ => e,
        })?;
        if !matches!(id.len(), 40 | 64) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::InvalidRevision);
        }
        Ok(id)
    }

    pub fn workspace(&self) -> &Path {
        &self.dir
    }

    pub fn history(&self, path: Option<&str>) -> Result<Text> {
        if let Some(p) = path {
            self.path(p)?;
        }
        let id = self.commit("HEAD")?;
        let mut args = vec![
            "log",
            "-n",
            "30",
            "--no-color",
            "--no-notes",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-textconv",
            "--format=%h  %as  %an  %s",
        ];
        if path.is_some_and(|p| self.dir.join(p).is_file()) {
            args.push("--follow");
        }
        args.extend([&id, "--", path.unwrap_or(".")]);
        self.view(&args)
    }

    pub fn blame(&self, path: &str, range: Option<LineRange>) -> Result<Text> {
        self.path(path)?;
        self.commit("HEAD")?;
        if !self.dir.join(path).is_file() {
            return Err(Error::InvalidPath);
        }
        let mut args = vec!["blame", "--no-textconv", "--date=short", "--no-progress"];
        let lines;
        if let Some(range) = range {
            if range.start == 0 || range.end < range.start {
                return Err(Error::InvalidPath);
            }
            lines = format!("{},{}", range.start, range.end);
            args.extend(["-L", &lines]);
        }
        args.extend(["--", path]);
        self.view(&args)
    }

    fn view(&self, args: &[&str]) -> Result<Text> {
        let output = run(&self.dir, args, VIEW)?;
        let value = decode(&output.data, output.truncated)?;
        if value.contains('\0') {
            return Err(Error::Encoding);
        }
        Ok(Text {
            content: value.into(),
            truncated: output.truncated,
        })
    }
}
