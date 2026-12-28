use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchKind {
    Diff,
    Working,
    Staged,
    Last,
}

impl PatchKind {
    pub const NAMES: [&'static str; 3] = ["git:diff", "git:staged", "git:last"];
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "git:diff" => Some(Self::Diff),
            "git:staged" => Some(Self::Staged),
            "git:last" => Some(Self::Last),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Delta {
    pub path: String,
    pub mode: String,
    pub oid: String,
}

pub struct Patch {
    pub(super) files: Vec<Delta>,
    pub content: String,
    pub truncated: bool,
    pub omitted: usize,
}

// With -z and --no-renames each raw record is "metadata NUL path NUL".
// A second NUL separates the complete file table from the patch body.
// Reject unmerged entries, gitlinks and symlinks before returning any text.
pub(super) fn records(
    mut data: &[u8],
    mut visit: impl FnMut(&[u8], bool, &str, &str) -> Result<()>,
) -> Result<()> {
    while !data.is_empty() {
        let end = data.iter().position(|b| *b == 0).ok_or(Error::Failed)?;
        let header = std::str::from_utf8(&data[..end]).map_err(|_| Error::Encoding)?;
        let mut parts = header.strip_prefix(':').ok_or(Error::Failed)?.split(' ');
        let regular = |m| matches!(m, Some("000000" | "100644" | "100755"));
        let old = parts.next();
        let new = parts.next();
        let mode = new.ok_or(Error::Failed)?;
        let oid = parts.nth(1).ok_or(Error::Failed)?;
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Failed);
        }
        let ok =
            regular(old) && regular(new) && matches!(parts.next(), Some("M" | "A" | "D" | "T"));
        data = &data[end + 1..];
        let end = data.iter().position(|b| *b == 0).ok_or(Error::Failed)?;
        visit(&data[..end], ok, mode, oid)?;
        data = &data[end + 1..];
    }
    Ok(())
}

impl Repository {
    pub fn patch(&self, kind: PatchKind, path: Option<&str>) -> Result<Patch> {
        self.filtered_patch(kind, path, None, VIEW, |_| true)
    }

    pub fn show(&self, id: &str) -> Result<Patch> {
        self.filtered_patch(PatchKind::Last, None, Some(id), VIEW, |_| true)
    }

    pub(crate) fn filtered_patch(
        &self,
        kind: PatchKind,
        path: Option<&str>,
        revision: Option<&str>,
        limit: usize,
        include: impl Fn(&Path) -> bool,
    ) -> Result<Patch> {
        if let Some(p) = path {
            self.path(p)?;
        }
        let mut base = match kind {
            PatchKind::Diff | PatchKind::Working => vec!["diff"],
            PatchKind::Staged => vec!["diff", "--cached"],
            PatchKind::Last => vec![
                "show",
                "--root",
                "--no-notes",
                "--no-show-signature",
                "--format=",
                "--diff-merges=first-parent",
            ],
        };
        base.extend([
            "--raw",
            "--no-abbrev",
            "-z",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--relative",
            "--ignore-submodules=all",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        let head = if kind == PatchKind::Last {
            Some(self.commit(revision.unwrap_or("HEAD"))?)
        } else if kind == PatchKind::Working {
            Some(match self.commit("HEAD") {
                Ok(id) => id,
                Err(Error::NoCommit) => text(&self.dir, &["hash-object", "-t", "tree", "--stdin"])?,
                Err(e) => return Err(e),
            })
        } else {
            None
        };
        let mut names = base.clone();
        names.extend(head.as_deref());
        names.extend(["--", path.unwrap_or(".")]);
        let raw = bytes(&self.dir, &names)?;
        let mut paths = BTreeSet::new();
        let mut omitted = 0;
        let mut size = 0;
        let mut clipped = false;
        records(&raw, |name, regular, _, _| {
            let Ok(name) = std::str::from_utf8(name) else {
                omitted += 1;
                return Ok(());
            };
            let relative = Path::new(name);
            if !regular || !attachable(relative) || !include(relative) {
                omitted += 1;
            } else if paths.len() >= 512 || size + name.len() > 64 * 1024 {
                clipped = true;
                omitted += 1;
            } else {
                size += name.len();
                paths.insert(name.to_owned());
            }
            Ok(())
        })?;
        if paths.is_empty() {
            return Ok(Patch {
                files: Vec::new(),
                content: String::new(),
                truncated: false,
                omitted,
            });
        }
        base.push("--patch");
        base.extend(head.as_deref());
        base.push("--");
        base.extend(paths.iter().map(String::as_str));
        let output = run(&self.dir, &base, runner::METADATA + limit)?;
        if output.data.is_empty() {
            return Err(Error::Stale);
        }
        let split = output
            .data
            .windows(2)
            .position(|pair| pair == [0, 0])
            .ok_or(Error::Failed)?;
        // A selected file could become a directory between the two commands.
        // Validate the exact paths emitted together with this patch.
        let mut files = Vec::new();
        let mut checked = paths.clone();
        records(&output.data[..=split], |name, regular, mode, oid| {
            if !regular || !checked.remove(std::str::from_utf8(name).map_err(|_| Error::Encoding)?)
            {
                return Err(Error::Stale);
            }
            files.push(Delta {
                path: std::str::from_utf8(name)
                    .map_err(|_| Error::Encoding)?
                    .to_owned(),
                mode: mode.into(),
                oid: oid.into(),
            });
            Ok(())
        })?;
        if !checked.is_empty() {
            return Err(Error::Stale);
        }
        let body = &output.data[split + 2..];
        let mut content = head.map_or_else(String::new, |id| format!("commit {id}\n"));
        let space = limit.saturating_sub(content.len());
        let more = output.truncated || body.len() > space;
        let text = decode(&body[..body.len().min(space)], more)?;
        if text.contains('\0') {
            return Err(Error::Encoding);
        }
        content.push_str(text);
        content.truncate(content.floor_char_boundary(limit.min(content.len())));
        Ok(Patch {
            files,
            content,
            truncated: more || clipped,
            omitted,
        })
    }
}
