//! Local-only index queries and explicit handoff to workspace reference review.
use crate::references::{self, References, Selection};
use anyhow::{Context, Result, ensure};
pub use baiji_tools::knowledge::{Action, Anchor, Hit, Knowledge, Report, Request, Stats};
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub fn query(
    root: &Path,
    home: &Path,
    selection: &Selection,
    req: &Request,
    cancel: &CancellationToken,
) -> Result<Report> {
    let env =
        baiji_tools::ExecutionEnv::new(root.canonicalize()?).with_index_dir(home.join("index"));
    if req.action == Action::Impact && req.query.is_empty() {
        ensure!(!cancel.is_cancelled(), "index cancelled");
        let changes = crate::git::Repository::open(&env.workdir)?
            .status()?
            .changes;
        let paths = changes
            .into_iter()
            .flat_map(|c| std::iter::once(c.path).chain(c.original))
            .filter(|p| {
                !selection
                    .exclusions()
                    .iter()
                    .any(|skip| p.starts_with(skip))
            })
            .collect::<Vec<_>>();
        Knowledge::query_with_changes(&env, req, selection.exclusions(), cancel, &paths)
    } else {
        Knowledge::query(&env, req, selection.exclusions(), cancel)
    }
}

/// Convert only validated, relative paths to regular file references. The
/// selected range and bytes are read again under the current access policy.
pub fn suggested(
    root: &Path,
    selection: &Selection,
    text: &str,
    anchors: &[Anchor],
) -> Result<References> {
    selection.prepare_with_suggestions(root, text, &selectors(anchors)?)
}

pub fn selectors(anchors: &[Anchor]) -> Result<Vec<String>> {
    ensure!(
        !anchors.is_empty() && anchors.len() <= references::MAX_ITEMS,
        "select 1–8 code locations"
    );
    let mut suggestions = Vec::new();
    for anchor in anchors {
        let path = &anchor.path;
        ensure!(
            !path.contains(['"', '\\'])
                && !path.starts_with("git:")
                && !path.chars().any(char::is_control),
            "unsupported code path"
        );
        let end = anchor.end.min(anchor.start.saturating_add(79));
        let label = format!("{}#L{}-{}", references::mention(path), anchor.start, end);
        suggestions.push(label);
    }
    Ok(suggestions)
}

pub fn for_task(root: &Path, home: &Path, task: &str, explicit: bool) -> Result<References> {
    let select = Selection::default();
    let req = Request::new(Action::Task, task)?;
    let report = query(root, home, &select, &req, &CancellationToken::new())?;
    let anchors = report
        .hits
        .into_iter()
        .map(|h| h.anchor)
        .collect::<Vec<_>>();
    if anchors.is_empty() && explicit {
        return select.prepare(root, task);
    }
    suggested(root, &select, if explicit { task } else { "" }, &anchors)
        .context("no eligible task references; inspect baiji index task first")
}

/// Compare caller identities, never raw source or line numbers that shift under edits.
#[derive(serde::Serialize)]
pub struct MigrationCheck {
    pub expected: usize,
    pub migrated: usize,
    pub missing: Vec<String>,
    pub status: &'static str,
    pub passed: bool,
}

pub fn compare_migration(file: &Path, current: &Report) -> Result<MigrationCheck> {
    use std::{collections::BTreeMap, fs, io::Read};
    #[derive(serde::Deserialize)]
    struct Baseline {
        action: String,
        migration: Previous,
        hits: Vec<Location>,
        more: bool,
        #[serde(default)]
        scopes: Vec<String>,
        stats: Snapshot,
    }
    #[derive(serde::Deserialize)]
    struct Snapshot {
        truncated: bool,
        skipped: usize,
    }
    #[derive(serde::Deserialize)]
    struct Previous {
        path: String,
        old_symbol: String,
        new_symbol: String,
        keep_old: bool,
        old_declared: bool,
        new_declared: bool,
        old_users: usize,
        limited: bool,
        status: String,
    }
    #[derive(serde::Deserialize)]
    struct Location {
        reason: String,
        anchor: Anchor,
    }
    let now = current
        .migration
        .as_ref()
        .context("expected a migration query")?;
    let meta = fs::symlink_metadata(file)?;
    const LIMIT: u64 = 1024 * 1024;
    ensure!(
        meta.is_file() && meta.len() <= LIMIT,
        "expected a bounded migration report"
    );
    let mut buf = Vec::new();
    fs::File::open(file)?
        .take(LIMIT + 1)
        .read_to_end(&mut buf)?;
    ensure!(
        buf.len() as u64 == meta.len(),
        "migration report size changed"
    );
    let raw = baiji_ai::parse_unique_json(&buf)
        .ok()
        .context("invalid migration JSON")?;
    let data: Baseline = serde_json::from_value(raw)
        .ok()
        .context("invalid migration report")?;
    let prior = data.migration;
    ensure!(
        data.action == "migration"
            && prior.path == now.path
            && prior.old_symbol == now.old_symbol
            && prior.new_symbol == now.new_symbol
            && prior.keep_old == now.keep_old,
        "migration target or compatibility requirement changed"
    );
    ensure!(
        prior.status == "replacement_missing"
            && prior.old_declared
            && !prior.new_declared
            && !data.more
            && !prior.limited
            && data.scopes.is_empty()
            && !data.stats.truncated
            && data.stats.skipped == 0
            && (1..64).contains(&prior.old_users)
            && data.hits.len() == prior.old_users + 1,
        "expected a complete, unambiguous pre-migration report with callers"
    );
    let declaration = &data.hits[0];
    ensure!(
        declaration.reason == "old_declaration"
            && declaration.anchor.path == prior.path
            && declaration.anchor.symbol == prior.old_symbol,
        "inconsistent original declaration"
    );

    let key = |a: &Anchor| (a.path.clone(), a.kind.clone(), a.symbol.clone());
    let mut found = BTreeMap::<_, usize>::new();
    for h in &current.hits {
        if h.reason == "new_user" {
            *found.entry(key(&h.anchor)).or_default() += 1;
        }
    }
    let mut missing = Vec::new();
    for user in &data.hits[1..] {
        let a = &user.anchor;
        ensure!(
            user.reason == "old_user"
                && !a.path.is_empty()
                && a.path
                    .split('/')
                    .all(|c| !c.is_empty() && !c.starts_with('.'))
                && !a.path.contains(['\\', ':'])
                && a.start > 0
                && a.end >= a.start
                && [&a.path, &a.kind, &a.symbol]
                    .iter()
                    .all(|s| s.len() <= 1024 && !s.chars().any(char::is_control)),
            "invalid caller in migration report"
        );
        let k = key(a);
        match found.get_mut(&k) {
            Some(n) if *n > 0 => *n -= 1,
            _ => missing.push(format!("{}#{}", a.path, a.symbol)),
        }
    }
    let status = if now.limited || current.more {
        "incomplete"
    } else if now.status == "ambiguous" || !now.new_declared {
        "check_declaration"
    } else if now.old_declared != now.keep_old {
        "check_compatibility"
    } else if !current
        .hits
        .iter()
        .any(|h| h.reason == "new_declaration" && h.anchor.kind == declaration.anchor.kind)
        || (now.keep_old
            && !current
                .hits
                .iter()
                .any(|h| h.reason == "old_declaration" && h.anchor.kind == declaration.anchor.kind))
    {
        "declaration_kind"
    } else if now.old_users > 0 {
        "legacy_users"
    } else if !missing.is_empty() {
        "missing_callers"
    } else {
        "matched"
    };
    Ok(MigrationCheck {
        expected: prior.old_users,
        migrated: prior.old_users - missing.len(),
        missing,
        status,
        passed: status == "matched",
    })
}
