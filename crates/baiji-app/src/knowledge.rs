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
