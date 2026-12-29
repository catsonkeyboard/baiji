use super::*;
use crate::{
    index,
    signatures::{self, Lang},
};
use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
};

const VERSION: u32 = 1;
const MAX_STORAGE: u64 = 48 * 1024 * 1024;
const MAX_SOURCE: u64 = 128 * 1024 * 1024;
const MAX_ITEMS: usize = 240_000;

#[derive(Deserialize)]
struct Saved {
    overview: Overview,
    version: u32,
    project: String,
    units: Vec<Unit>,
    stats: Stats,
}
#[derive(Serialize)]
struct Snapshot<'a> {
    version: u32,
    project: &'a str,
    units: &'a [Unit],
    stats: &'a Stats,
    overview: &'a Overview,
}

fn key(root: &Path, scopes: &[PathBuf]) -> String {
    let mut digest = Sha256::new();
    digest.update(root.as_os_str().as_encoded_bytes());
    for path in scopes {
        digest.update([0]);
        digest.update(path.as_os_str().as_encoded_bytes());
    }
    format!("{:x}", digest.finalize())
}
fn location(root: &Path, env: &ExecutionEnv, scopes: &[PathBuf]) -> Option<PathBuf> {
    env.index_dir
        .as_ref()
        .map(|dir| dir.join(format!("{}.json", key(root, scopes))))
}
pub(super) fn exists(root: &Path, env: &ExecutionEnv) -> bool {
    location(root, env, &[]).is_some_and(|p| p.is_file())
}

fn regular(path: &Path) -> Result<File> {
    ensure!(path.symlink_metadata()?.is_file(), "not a regular file");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "not a regular file");
    Ok(file)
}
fn load(file: &Path, project: &str) -> Result<Option<Saved>> {
    match file.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) => ensure!(
            meta.is_file() && meta.len() <= MAX_STORAGE,
            "unsafe or oversized index"
        ),
        Err(e) => return Err(e.into()),
    }
    let mut bytes = Vec::new();
    regular(file)?
        .take(MAX_STORAGE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_STORAGE, "oversized index");
    let saved: Saved = serde_json::from_slice(&bytes).context("invalid index")?;
    ensure!(
        saved.version == VERSION
            && saved.project == project
            && saved.units.len() <= index::MAX_FILES,
        "index version or workspace mismatch"
    );
    Ok(Some(saved))
}
// An unrelated fork may inherit a descriptor until exec. Release the advisory
// lock explicitly so a subsequent independent query can refresh immediately.
struct IndexLock(File);
impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn lock(file: &Path) -> Result<IndexLock> {
    let dir = file.parent().context("no index directory")?;
    fs::create_dir_all(dir)?;
    ensure!(dir.symlink_metadata()?.is_dir(), "unsafe index directory");
    for p in [file.to_owned(), file.with_extension("lock")] {
        if let Ok(m) = p.symlink_metadata() {
            ensure!(m.is_file(), "unsafe index target");
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let guard = options.open(file.with_extension("lock"))?;
    guard.try_lock().context("index busy")?;
    Ok(IndexLock(guard))
}
fn publish(path: &Path, project: &str, book: &Knowledge, cancel: &CancellationToken) -> Result<()> {
    let dir = path.parent().context("no index directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    {
        let mut writer = std::io::BufWriter::new(&mut tmp);
        serde_json::to_writer(
            &mut writer,
            &Snapshot {
                version: VERSION,
                project,
                units: &book.units,
                stats: &book.stats,
                overview: &book.overview,
            },
        )?;
        writer.flush()?;
    }
    ensure!(
        tmp.as_file().metadata()?.len() <= MAX_STORAGE,
        "index exceeds storage limit"
    );
    tmp.as_file().sync_all()?;
    ensure!(!cancel.is_cancelled(), "index cancelled");
    tmp.persist(path)?;
    Ok(())
}

pub(super) fn status(root: &Path, env: &ExecutionEnv, scopes: &[PathBuf]) -> Result<Report> {
    let mut report = Report::empty(Action::Status);
    report.scopes = scopes.to_vec();
    if let Some(path) = location(root, env, scopes) {
        if path.parent().is_some_and(|p| p.is_symlink()) {
            bail!("unsafe index directory")
        }
        if let Some(saved) = load(&path, &key(root, scopes))
            .map_err(|_| anyhow::anyhow!("invalid index, run index rebuild"))?
        {
            report.stats = saved.stats;
        }
    }
    Ok(report)
}

fn read_source(path: &Path, limit: u64) -> Option<String> {
    if path.canonicalize().ok()? != path {
        return None;
    }
    let file = regular(path).ok()?;
    let meta = file.metadata().ok()?;
    if meta.len() > limit {
        return None;
    }
    let mut text = String::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 != meta.len() || text.contains('\0') || text.len() as u64 > limit {
        return None;
    }
    Some(text)
}

fn safe_name(name: &str) -> bool {
    name.len() <= 160
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_$:#<>, &[]-'".contains(c))
}
fn safe_import(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.contains("://")
        && value.len() <= 300
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || "_./:@-*".contains(c))
}
fn valid(unit: &Unit, lines: usize) -> bool {
    unit.lines == lines
        && unit.language
            == format!(
                "{:?}",
                Lang::detect(Path::new(&unit.path)).expect("visible source language")
            )
        && unit.symbols.len() <= 500
        && unit.imports.len() <= 100
        && unit.uses.len() <= signatures::MAX_USES
        && unit.imports.iter().all(|s| safe_import(s))
        && unit.symbols.iter().all(|s| {
            safe_name(&s.name)
                && safe_name(&s.kind)
                && s.line_start > 0
                && s.line_start <= s.line_end
                && s.line_end <= lines
        })
        && unit.uses.iter().all(|r| {
            r.owner.is_none_or(|i| i < unit.symbols.len())
                && r.line > 0
                && r.line <= lines
                && safe_name(&r.name)
                && r.qualifier.as_deref().is_none_or(safe_name)
        })
}

fn parse(path: String, digest: String, lang: Lang, source: &str, lines: usize) -> Unit {
    let (mut symbols, uses) = signatures::analyze(source, lang, true);
    for s in &mut symbols {
        if !safe_name(&s.name) {
            s.name.clear();
        }
        s.line_end = s.line_end.min(lines);
    }
    let imports = index::extract_imports(source, Some(lang))
        .into_iter()
        .filter(|s| safe_import(s))
        .collect::<Vec<_>>();
    let limited =
        symbols.len() >= 500 || uses.len() >= signatures::MAX_USES || imports.len() >= 100;
    Unit {
        path,
        digest,
        language: format!("{lang:?}"),
        lines,
        symbols,
        imports,
        uses,
        limited,
    }
}

pub(super) fn scan(
    root: &Path,
    env: &ExecutionEnv,
    action: Action,
    scopes: &[PathBuf],
    cancel: &CancellationToken,
) -> Result<Knowledge> {
    ensure!(
        root.is_dir() && root == env.workdir.canonicalize()?,
        "invalid workspace"
    );
    ensure!(!cancel.is_cancelled(), "index cancelled");
    let project = key(root, scopes);
    let explicit = matches!(action, Action::Build | Action::Rebuild);
    let dest = location(root, env, scopes).filter(|p| explicit || p.exists());
    ensure!(!explicit || dest.is_some(), "index storage unavailable");
    let _guard = match dest.as_deref() {
        Some(path) => match lock(path) {
            Ok(f) => Some(f),
            Err(e) if explicit => return Err(e),
            Err(_) => None,
        },
        None => None,
    };
    let mut stats = Stats::default();
    let mut previous = HashMap::new();
    let mut old_stats = None;
    let mut old_entries = BTreeMap::new();
    if let Some(path) = dest.as_deref()
        // Publication uses atomic rename. Concurrent readers may reuse the
        // last complete snapshot after rechecking each digest, but never publish.
        && path.parent().is_some_and(|p| p.symlink_metadata().is_ok_and(|m|m.is_dir()))
        && action != Action::Rebuild
    {
        match load(path, &project) {
            Ok(Some(saved)) => {
                old_stats = Some(saved.stats);
                old_entries = saved.overview.entries;
                previous = saved
                    .units
                    .into_iter()
                    .map(|u| (u.path.clone(), u))
                    .collect();
            }
            Ok(None) => {}
            Err(_) => stats.recovered = true,
        }
    }
    let mut units = Vec::new();
    let mut remaining = MAX_SOURCE;
    let mut items = 0;
    for entry in crate::walk::walk_scoped(root, env, None, scopes).map_err(anyhow::Error::msg)? {
        ensure!(!cancel.is_cancelled(), "index cancelled");
        let path = entry.path();
        let Some(lang) = Lang::detect(path) else {
            continue;
        };
        if units.len() >= index::MAX_FILES || items >= MAX_ITEMS || remaining == 0 {
            stats.truncated = true;
            break;
        }
        let Some(rel) = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .filter(|s| s.len() <= 1024 && !s.chars().any(char::is_control))
        else {
            stats.skipped += 1;
            continue;
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            stats.skipped += 1;
            continue;
        }
        let Some(source) = read_source(path, env.max_file_size.min(remaining)) else {
            stats.skipped += 1;
            if remaining < env.max_file_size {
                stats.truncated = true;
            }
            continue;
        };
        remaining -= source.len() as u64;
        let digest = format!("{:x}", Sha256::digest(source.as_bytes()));
        let lines = source.lines().count().max(1);
        let old = previous.remove(rel);
        let mut unit = match old {
            Some(u) if u.digest == digest && valid(&u, lines) => {
                stats.reused += 1;
                u
            }
            other => {
                if other.is_some() {
                    stats.changed += 1;
                } else {
                    stats.added += 1;
                }
                stats.parsed += 1;
                parse(rel.into(), digest, lang, &source, lines)
            }
        };
        // Rehydrate declaration text from the validated bytes for BM25.
        // It is deliberately absent from the serialized snapshot.
        let mut starts = source.lines().enumerate().peekable();
        let mut line_text = None;
        for symbol in &mut unit.symbols {
            while starts.peek().is_some_and(|(i, _)| *i < symbol.line_start) {
                line_text = starts.next().map(|(_, s)| s);
            }
            symbol.signature = line_text
                .unwrap_or_default()
                .trim()
                .chars()
                .take(120)
                .collect();
        }
        stats.truncated |= unit.limited;
        stats.symbols += unit.symbols.len();
        items += unit.symbols.len() + unit.uses.len() + unit.imports.len();
        units.push(unit);
    }
    stats.files = units.len();
    stats.removed = previous.len();
    let graph = Graph::new(&units, cancel)?;
    let mut overview = graph.overview(&units);
    stats.flow_warnings = named_entries(root, &units, &mut overview);
    stats.edges = graph.len();
    stats.persisted = _guard.is_some();
    let mut book = Knowledge {
        units,
        graph,
        stats,
        overview,
    };
    if let Some(file) = dest
        && book.stats.persisted
        && (book.stats.parsed > 0
            || book.stats.removed > 0
            || old_entries != book.overview.entries
            || old_stats.is_none_or(|old| {
                old.skipped != book.stats.skipped
                    || old.truncated != book.stats.truncated
                    || old.flow_warnings != book.stats.flow_warnings
            }))
        && let Err(e) = publish(&file, &project, &book, cancel)
    {
        if explicit || cancel.is_cancelled() {
            return Err(e);
        }
        book.stats.persisted = false;
    }
    ensure!(!cancel.is_cancelled(), "index cancelled");
    Ok(book)
}

/// Optional domain labels may only name a unique, already indexed declaration.
/// No path from the mapping is ever opened, executed or interpreted as a glob.
pub(super) fn named_entries(root: &Path, units: &[Unit], overview: &mut Overview) -> usize {
    let dir = root.join(".baiji");
    if dir.is_symlink() {
        return 1;
    }
    let path = dir.join("flows.json");
    if !path.exists() {
        return 0;
    }
    let Some(text) = read_source(&path, 16 * 1024) else {
        return 1;
    };
    let Ok(entries) = serde_json::from_str::<BTreeMap<String, String>>(&text) else {
        return 1;
    };
    if entries.len() > 32 {
        return 1;
    }
    let mut skipped = 0;
    for (label, target) in entries {
        let entry = || {
            if label.trim().is_empty()
                || label.trim() != label
                || label.chars().count() > 80
                || !label
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -_".contains(c))
            {
                return None;
            }
            let (path, name) = target.rsplit_once('#')?;
            let file = units.iter().find(|f| f.path == path)?;
            let mut matches = file.symbols.iter().enumerate().filter(|(_, s)| {
                s.name == name && matches!(s.kind.as_str(), "fn" | "method" | "def")
            });
            let (i, _) = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            Some(file.anchor(Some(i)))
        };
        if let Some(anchor) = entry() {
            overview.entries.insert(label, anchor);
        } else {
            skipped += 1;
        }
    }
    skipped
}
