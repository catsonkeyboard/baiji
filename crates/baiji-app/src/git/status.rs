use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub changes: Vec<Change>,
}
impl Status {
    pub fn label(&self) -> Option<String> {
        self.branch
            .clone()
            .or_else(|| self.head.as_ref().map(|s| s.chars().take(10).collect()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub original: Option<PathBuf>,
    pub index: char,
    pub worktree: char,
    pub conflict: bool,
}

impl Change {
    pub fn untracked(&self) -> bool {
        self.index == '?'
    }
    pub fn staged(&self) -> bool {
        !self.conflict && !self.untracked() && self.index != '.'
    }
    pub fn unstaged(&self) -> bool {
        !self.conflict && !self.untracked() && self.worktree != '.'
    }
}

#[cfg(unix)]
fn path(raw: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}
#[cfg(not(unix))]
fn path(raw: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(raw).as_ref())
}

impl Repository {
    pub fn status(&self) -> Result<Status> {
        let raw = bytes(
            &self.dir,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--renames",
                "--ignore-submodules=all",
                "--untracked-files=all",
                "--",
                ".",
            ],
        )?;
        let mut result = Status::default();
        let mut parts = raw.split(|b| *b == 0);
        let prefix = self
            .dir
            .strip_prefix(&self.root)
            .map_err(|_| Error::InvalidPath)?;
        let relative = |p: &[u8]| path(p).strip_prefix(prefix).ok().map(Path::to_owned);
        while let Some(item) = parts.next() {
            if item.is_empty() {
                continue;
            }
            if item.starts_with(b"# ") {
                let header = String::from_utf8_lossy(item);
                if let Some(s) = header.strip_prefix("# branch.head ")
                    && s != "(detached)"
                {
                    result.branch = Some(s.into());
                }
                if let Some(s) = header.strip_prefix("# branch.oid ")
                    && s != "(initial)"
                {
                    result.head = Some(s.into());
                }
                if let Some(s) = header.strip_prefix("# branch.upstream ") {
                    result.upstream = Some(s.into());
                }
                if let Some(s) = header.strip_prefix("# branch.ab ")
                    && let Some((a, b)) = s.split_once(' ')
                {
                    result.ahead = a.trim_start_matches('+').parse().unwrap_or(0);
                    result.behind = b.trim_start_matches('-').parse().unwrap_or(0);
                }
                continue;
            }
            let fields = match item[0] {
                b'1' => 9,
                b'2' => 10,
                b'u' => 11,
                b'?' => 2,
                _ => return Err(Error::Failed),
            };
            let name = item
                .splitn(fields, |b| *b == b' ')
                .nth(fields - 1)
                .ok_or(Error::Failed)?;
            let original = if item[0] == b'2' {
                relative(parts.next().ok_or(Error::Failed)?)
            } else {
                None
            };
            let Some(path) = relative(name) else { continue };
            let (index, worktree) = if item[0] == b'?' {
                ('?', '?')
            } else {
                let xy = item.get(2..4).ok_or(Error::Failed)?;
                (xy[0] as char, xy[1] as char)
            };
            result.changes.push(Change {
                path,
                original,
                index,
                worktree,
                conflict: item[0] == b'u',
            });
        }
        Ok(result)
    }
}
