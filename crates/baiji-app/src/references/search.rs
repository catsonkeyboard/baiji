//! Bounded, deterministic completion. Search metadata only, never file contents.
use super::*;
use std::collections::BinaryHeap;

pub struct Completion {
    pub span: Range<usize>,
    pub choices: Vec<String>,
    pub suffix: String,
    pub recent: usize,
}

pub fn complete(root: &Path, input: &str, cursor: usize) -> Result<Option<Completion>> {
    Selection::default().complete(root, input, cursor)
}

/// Prefer file names to path-only hits, then minimize gaps.
fn score(name: &str, query: &str) -> Option<(usize, usize)> {
    let name = name.to_lowercase();
    if name.starts_with(query) {
        return Some((0, 0));
    }
    if let Some(pos) = name.find(query) {
        return Some((1, pos));
    }
    let mut tail = name.as_str();
    let mut gaps = 0;
    for c in query.chars() {
        let i = tail.find(c)?;
        tail = &tail[i + c.len_utf8()..];
        gaps += i;
    }
    Some((2, gaps))
}

impl Selection {
    pub fn complete(&self, root: &Path, input: &str, cursor: usize) -> Result<Option<Completion>> {
        let Some(before) = input.get(..cursor) else {
            return Ok(None);
        };
        let Some(token) = tokens(before).last().filter(|t| t.span.end == cursor) else {
            return Ok(None);
        };
        let raw = token.path;
        let whole = tokens(input)
            .find(|t| t.span.start == token.span.start)
            .unwrap_or(token);
        let suffix = whole.suffix.to_owned();
        let span = whole.span;
        if raw == "git" || raw.starts_with("git:") {
            let choices = crate::git::PatchKind::NAMES
                .into_iter()
                .filter(|s| s.starts_with(raw) && !self.excluded(Path::new(s)))
                .map(String::from)
                .collect();
            return Ok(Some(Completion {
                span,
                choices,
                suffix,
                recent: 0,
            }));
        }
        ensure!(raw.len() <= 1024, "invalid project path");
        let (parent, prefix) = raw
            .rsplit_once('/')
            .map_or(("", raw), |(a, b)| (&raw[..a.len() + 1], b));
        let mut env = workspace(root)?;
        let parent_path = if parent.is_empty() { "." } else { parent };
        let dir = resolve(&env, parent_path)?;
        ensure!(
            dir.is_dir() && !self.excluded(dir.strip_prefix(&env.workdir)?),
            "expected an included directory"
        );
        let query = prefix.to_lowercase();
        if !query.is_empty() || parent.is_empty() && !self.recent().is_empty() {
            env.max_search_depth = 10;
        }
        let mut hits = BinaryHeap::new();
        let mut recent_count = 0;
        for entry in walk::walk(&dir, &env, None)
            .map_err(anyhow::Error::msg)?
            .take(12_000)
        {
            let Some(kind) = entry.file_type() else {
                continue;
            };
            if !(kind.is_file() || kind.is_dir()) || (kind.is_dir() && !suffix.is_empty()) {
                continue;
            }
            let relative = entry.path().strip_prefix(&env.workdir)?;
            let Some(path) = relative.to_str() else {
                continue;
            };
            if self.excluded(relative)
                || path.len() > 1024
                || path.contains(['"', '\\'])
                || path.starts_with('~')
                || path.chars().any(char::is_control)
                || path.split('/').any(sensitive)
            {
                continue;
            }
            let local = entry.path().strip_prefix(&dir)?.to_str().unwrap();
            let rank = self
                .recent()
                .iter()
                .position(|s| s == path)
                .unwrap_or(usize::MAX);
            let (tier, gaps) = if query.is_empty() {
                if parent.is_empty() && rank != usize::MAX {
                    (0, 0)
                } else if entry.depth() == 1 {
                    (1, 0)
                } else {
                    continue;
                }
            } else {
                let name = entry.file_name().to_str().unwrap();
                if let Some((tier, gaps)) = score(name, &query) {
                    (1 + tier * 2 + usize::from(entry.depth() != 1), gaps)
                } else if entry.depth() > 1
                    && kind.is_file()
                    && !local
                        .rsplit_once('/')
                        .is_some_and(|(dir, _)| score(dir, &query).is_some())
                    && let Some((_, gaps)) = score(local, &query)
                {
                    (7, gaps)
                } else {
                    continue;
                }
            };
            let mut label = format!("{parent}{local}{}", if kind.is_dir() { "/" } else { "" });
            // A real Unix filename must never turn into a virtual Git
            // attachment merely because it was picked in the file list.
            if label.starts_with("git:") {
                label.insert_str(0, "./");
            }
            hits.push((tier, if tier == 1 { 0 } else { rank }, gaps, label));
            if hits.len() > 80 {
                hits.pop();
            }
        }
        let choices = hits
            .into_sorted_vec()
            .into_iter()
            .map(|(tier, _, _, label)| {
                if tier == 0 {
                    recent_count += 1;
                }
                label
            })
            .collect();
        Ok(Some(Completion {
            span,
            choices,
            suffix,
            recent: recent_count,
        }))
    }
}
