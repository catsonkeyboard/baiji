use super::*;
use reqwest::Url;
use serde_json::{Value, json};
use std::io::Read;

const LIMIT: u64 = 1024 * 1024;
#[derive(Clone, Copy, Debug)]
pub(super) enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}
impl Encoding {
    fn width(self, c: char) -> usize {
        match self {
            Self::Utf8 => c.len_utf8(),
            Self::Utf16 => c.len_utf16(),
            Self::Utf32 => 1,
        }
    }
    pub fn units(self, s: &str) -> usize {
        s.chars().map(|c| self.width(c)).sum()
    }
}

#[derive(Clone)]
pub(super) struct Document {
    pub path: String,
    pub uri: String,
    pub text: String,
    pub language_id: &'static str,
}
impl Document {
    fn line(&self, line: usize) -> Result<&str> {
        let text = self
            .text
            .split('\n')
            .nth(line.checked_sub(1).ok_or(Error::Position)?)
            .ok_or(Error::Position)?;
        Ok(text.strip_suffix('\r').unwrap_or(text))
    }
    pub fn position(&self, line: usize, column: usize, encoding: Encoding) -> Result<Value> {
        let row = self.line(line)?;
        if column == 0 || column - 1 > row.chars().count() {
            return Err(Error::Position);
        }
        let offset = row
            .chars()
            .take(column - 1)
            .map(|c| encoding.width(c))
            .sum::<usize>();
        Ok(json!({"line":line-1,"character":offset}))
    }
    pub fn point(&self, value: &Value, encoding: Encoding) -> Result<(usize, usize)> {
        let n = |key: &str| {
            value[key]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or(Error::Protocol)
        };
        let line = n("line")?.checked_add(1).ok_or(Error::Position)?;
        let row = self.line(line)?;
        let offset = n("character")?;
        let mut pos = 0;
        let mut column = 1;
        for c in row.chars() {
            if pos >= offset {
                break;
            }
            pos += encoding.width(c);
            if pos > offset {
                return Err(Error::Position);
            }
            column += 1;
        }
        Ok((line, column))
    }
}

/// Both user-selected sources and server-returned URIs pass the same check.
/// Additional tool roots never extend language-server navigation.
fn allowed(root: &Path, path: &Path) -> Result<(String, PathBuf)> {
    use std::path::Component;
    let path = if path.is_absolute() {
        path.strip_prefix(root).map_err(|_| Error::Path)?
    } else {
        path
    };
    let mut full = root.to_owned();
    for component in path.components() {
        let name = match component {
            Component::CurDir => continue,
            Component::Normal(s) => s.to_str().ok_or(Error::Path)?,
            _ => return Err(Error::Path),
        };
        if name.starts_with('.')
            || name.contains('\\')
            || name.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            || crate::walk::SKIP_DIRS.contains(&name)
        {
            return Err(Error::Path);
        }
        full.push(name);
        if full
            .symlink_metadata()
            .map_err(|_| Error::Path)?
            .is_symlink()
        {
            return Err(Error::Path);
        }
    }
    if full.canonicalize().map_err(|_| Error::Path)? != full {
        return Err(Error::Path);
    }
    let relative = full
        .strip_prefix(root)
        .map_err(|_| Error::Path)?
        .to_str()
        .ok_or(Error::Path)?
        .to_owned();
    Ok((relative, full))
}
pub(super) fn load(root: &Path, input: &str) -> Result<Document> {
    if input.len() > 2048 {
        return Err(Error::Path);
    }
    let (path, full) = allowed(root, Path::new(input))?;
    let lang = Language::detect(&path).ok_or(Error::Language)?;
    let meta = full.symlink_metadata().map_err(|_| Error::Path)?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(Error::Path);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut text = String::new();
    options
        .open(&full)
        .map_err(|_| Error::Path)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| Error::Path)?;
    if text.contains('\0') || text.len() as u64 > LIMIT {
        return Err(Error::Path);
    }
    let uri = Url::from_file_path(&full)
        .map_err(|_| Error::Path)?
        .to_string();
    let language_id = if path.ends_with(".tsx") {
        "typescriptreact"
    } else {
        lang.name()
    };
    Ok(Document {
        path,
        uri,
        text,
        language_id,
    })
}
pub(super) fn uri_path(root: &Path, uri: &str) -> Result<String> {
    let url = Url::parse(uri).map_err(|_| Error::Path)?;
    if url.scheme() != "file" || url.query().is_some() || url.fragment().is_some() {
        return Err(Error::Path);
    }
    let path = url.to_file_path().map_err(|_| Error::Path)?;
    let (relative, _) = allowed(root, &path)?;
    Ok(relative)
}

pub fn excerpt(root: &Path, path: &str, line: usize) -> Result<Vec<(usize, String)>> {
    let doc = load(&root.canonicalize().map_err(|_| Error::Path)?, path)?;
    doc.line(line)?;
    let start = line.saturating_sub(5);
    Ok(doc
        .text
        .split('\n')
        .enumerate()
        .skip(start)
        .take(9)
        .map(|(i, s)| (i + 1, protocol::clean(s, 300)))
        .collect())
}
