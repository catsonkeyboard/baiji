//! Per-session reference preferences. Keep selectors only, never file bytes.
use super::*;
use crate::git::{PatchKind, Repository};
use std::collections::HashSet;

#[derive(Clone, Default)]
pub struct Selection {
    pins: Vec<String>,
    excluded: Vec<PathBuf>,
    recent: Vec<String>,
}

fn relative(raw: &str) -> Result<PathBuf> {
    ensure!(
        !raw.is_empty()
            && raw.len() <= 1024
            && !raw.chars().any(char::is_control)
            && !raw.contains(['\\', '"'])
            && !raw.starts_with('~'),
        "invalid project path"
    );
    let mut path = PathBuf::new();
    for part in Path::new(raw).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(s) => path.push(s),
            _ => bail!("use a relative path inside the project"),
        }
    }
    Ok(path)
}

fn selector(text: &str) -> Result<Token<'_>> {
    let token = tokens(text).next().context("expected @path")?;
    ensure!(
        token.closed && token.span == (0..text.len()) && !token.path.is_empty(),
        "expected one @path"
    );
    Ok(token)
}

fn normalized(path: &str, lines: Option<LineRange>) -> Result<String> {
    let literal = !path.starts_with("git:");
    let path = relative(path)?;
    let spelling = path.to_str().context("invalid UTF-8 path")?;
    let escaped = format!("./{spelling}");
    let mut value = mention(if path.as_os_str().is_empty() {
        "."
    } else if literal && spelling.starts_with("git:") {
        &escaped
    } else {
        spelling
    });
    if let Some(lines) = lines {
        value.push_str(&lines.to_string());
    }
    Ok(value)
}

impl Selection {
    pub fn pins(&self) -> &[String] {
        &self.pins
    }
    pub fn exclusions(&self) -> &[PathBuf] {
        &self.excluded
    }
    pub fn recent(&self) -> &[String] {
        &self.recent
    }

    pub(crate) fn excluded(&self, path: &Path) -> bool {
        self.excluded.iter().any(|root| path.starts_with(root))
    }

    pub fn pinned(&self, item: &Attachment) -> bool {
        normalized(&item.path, item.lines).is_ok_and(|s| self.pins.contains(&s))
    }

    pub fn remember(&mut self, refs: &References) {
        for item in refs
            .items()
            .iter()
            .rev()
            .filter(|item| !item.directory && PatchKind::parse(&item.path).is_none())
        {
            let path = relative(&item.path)
                .expect("previously validated")
                .to_string_lossy()
                .into_owned();
            self.recent.retain(|s| s != &path);
            self.recent.insert(0, path);
        }
        self.recent.truncate(16);
    }

    /// Pinning from the review pane must not re-read the previewed file.
    pub fn toggle_pin(&mut self, item: &Attachment) -> Result<()> {
        let key = normalized(&item.path, item.lines)?;
        if self.pins.contains(&key) {
            self.pins.retain(|s| s != &key);
        } else {
            ensure!(!self.excluded(&relative(&item.path)?), "excluded path");
            ensure!(
                self.pins.len() < MAX_ITEMS,
                "at most {MAX_ITEMS} pinned references"
            );
            self.pins.push(key);
        }
        Ok(())
    }

    /// Remove every range of the excluded path, its descendants and any
    /// ancestor listing that could still expose the selected entry.
    pub fn exclude_preview(&mut self, refs: &mut References, index: usize) -> Result<()> {
        let raw = &refs.items.get(index).context("missing attachment")?.path;
        let path = relative(raw)?;
        let is_git = PatchKind::parse(raw).is_some();
        self.exclude(raw)?;
        refs.retain(|item| {
            let other = relative(&item.path).expect("previously validated");
            !(other.starts_with(&path)
                || item.directory && path.starts_with(other)
                || PatchKind::parse(&item.path).is_some() && !is_git)
        });
        Ok(())
    }

    fn exclude(&mut self, path: &str) -> Result<()> {
        let path = relative(path)?;
        ensure!(!path.as_os_str().is_empty(), "cannot exclude project root");
        if self.excluded.contains(&path) {
            return Ok(());
        }
        ensure!(self.excluded.len() < 64, "at most 64 exclusions");
        self.pins
            .retain(|s| !Path::new(selector(s).unwrap().path).starts_with(&path));
        self.recent.retain(|s| !Path::new(s).starts_with(&path));
        self.excluded.push(path);
        Ok(())
    }

    /// Raw relative paths and a single explicit mention are both accepted.
    /// Unpin/include work even if the file has been removed or replaced.
    pub fn update(&mut self, root: &Path, action: &str, arg: &str) -> Result<()> {
        let input = if arg.starts_with('@') {
            arg.to_owned()
        } else {
            format!("@{arg}")
        };
        let token = selector(&input)?;
        let lines = LineRange::parse(token.suffix)?;
        let key = normalized(token.path, lines)?;
        match action {
            "pin" => {
                if !self.pins.contains(&key) {
                    let mut single = self.clone();
                    single.pins.clear();
                    let refs = single.prepare(root, &input)?;
                    self.toggle_pin(&refs.items[0])?;
                }
            }
            "unpin" => {
                ensure!(self.pins.contains(&key), "reference not pinned");
                self.pins.retain(|s| s != &key);
            }
            "exclude" | "include" => {
                ensure!(
                    lines.is_none(),
                    "specify a file or directory without a line range"
                );
                if action == "exclude" {
                    self.exclude(token.path)?;
                } else {
                    let path = relative(token.path)?;
                    ensure!(self.excluded.contains(&path), "path not excluded");
                    self.excluded.retain(|p| p != &path);
                }
            }
            _ => bail!("expected pin, unpin, exclude or include"),
        }
        Ok(())
    }

    pub fn prepare(&self, root: &Path, text: &str) -> Result<References> {
        self.prepare_with_suggestions(root, text, &[])
    }

    pub(crate) fn prepare_with_suggestions(
        &self,
        root: &Path,
        text: &str,
        suggestions: &[String],
    ) -> Result<References> {
        let env = workspace(root)?;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut remaining = MAX_TOTAL;
        let explicit = tokens(text).chain(self.pins.iter().flat_map(|s| tokens(s)));
        for (token, optional) in explicit.map(|t| (t, false)).chain(
            suggestions
                .iter()
                .flat_map(|s| tokens(s))
                .map(|t| (t, true)),
        ) {
            if optional && (remaining == 0 || items.len() >= MAX_ITEMS) {
                break;
            }
            ensure!(token.closed, "missing closing quote after @");
            let raw = token.path;
            if raw.is_empty() && token.suffix.is_empty() {
                continue;
            }
            let lines = LineRange::parse(token.suffix)?;
            ensure!(!self.excluded(&relative(raw)?), "excluded reference @{raw}");
            if raw.starts_with("git:") {
                let kind = PatchKind::parse(raw)
                    .context("expected @git:diff, @git:staged or @git:last")?;
                ensure!(lines.is_none(), "Git references cannot select lines");
                if !seen.insert((PathBuf::from(raw), None)) {
                    continue;
                }
                ensure!(
                    items.len() < MAX_ITEMS && remaining > 0,
                    "reference limit reached"
                );
                let patch = Repository::open(&env.workdir)?.filtered_patch(
                    kind,
                    None,
                    None,
                    remaining.min(MAX_FILE),
                    |p| !self.excluded(p),
                )?;
                ensure!(!patch.content.is_empty(), "@{raw}: no eligible Git changes");
                remaining -= patch.content.len();
                items.push(Attachment {
                    path: raw.into(),
                    lines: None,
                    directory: false,
                    truncated: patch.truncated,
                    omitted: patch.omitted,
                    content: patch.content,
                });
                continue;
            }
            let path = resolve(&env, raw).with_context(|| format!("@{raw}"))?;
            if !seen.insert((path.clone(), lines)) {
                continue;
            }
            ensure!(
                items.len() < MAX_ITEMS,
                "at most {MAX_ITEMS} different references"
            );
            ensure!(
                remaining > 0,
                "references exceed 32 KiB, select fewer files"
            );
            let item = read(
                &env,
                &path,
                raw.to_owned(),
                lines,
                remaining.min(MAX_FILE),
                self,
            )
            .with_context(|| format!("@{raw}"))?;
            remaining -= item.content.len();
            items.push(item);
        }
        ensure!(!items.is_empty(), "no @path found");
        let context = encode(&items)?;
        Ok(References { items, context })
    }
}
