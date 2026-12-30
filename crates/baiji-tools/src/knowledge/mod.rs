//! Local project knowledge. Disk records contain structure, never source
//! bodies, declaration text, user queries or absolute workspace paths.
mod graph;
mod impact;
pub use impact::{Affected, Impact, ReviewGroup};
mod migration;
pub use migration::Migration;
mod query;
mod store;
mod task;
#[cfg(test)]
mod tests;

use crate::{
    ExecutionEnv,
    index::{CodeIndex, FileEntry},
    signatures::{Symbol, Use},
};
use anyhow::{Result, ensure};
use graph::Graph;
pub use query::{Action, Hit, Report, Request};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stats {
    pub files: usize,
    pub symbols: usize,
    pub edges: usize,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub reused: usize,
    pub parsed: usize,
    pub skipped: usize,
    pub truncated: bool,
    pub persisted: bool,
    pub recovered: bool,
    pub flow_warnings: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Module {
    pub path: String,
    pub files: usize,
    pub symbols: usize,
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Anchor {
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub start: usize,
    pub end: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Link {
    pub from: Anchor,
    pub to: Anchor,
    pub line: usize,
    pub kind: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Overview {
    pub languages: BTreeMap<String, usize>,
    pub declarations: BTreeMap<String, usize>,
    pub entries: BTreeMap<String, Anchor>,
    pub modules: Vec<Module>,
    pub flows: Vec<Vec<Anchor>>,
}

#[derive(Serialize, Deserialize)]
struct Unit {
    path: String,
    digest: String,
    language: String,
    lines: usize,
    symbols: Vec<Symbol>,
    imports: Vec<String>,
    uses: Vec<Use>,
    limited: bool,
}

impl Unit {
    fn anchor(&self, index: Option<usize>) -> Anchor {
        let s = index.and_then(|i| self.symbols.get(i));
        Anchor {
            path: self.path.clone(),
            symbol: s.map_or_else(String::new, |d| d.name.clone()),
            kind: s.map_or_else(|| "file".into(), |d| d.kind.clone()),
            start: s.map_or(1, |d| d.line_start),
            end: s.map_or(self.lines.max(1), |d| d.line_end),
        }
    }
}

pub struct Knowledge {
    units: Vec<Unit>,
    graph: Graph,
    pub stats: Stats,
    pub overview: Overview,
}
impl Knowledge {
    pub fn query(
        env: &ExecutionEnv,
        request: &Request,
        exclude: &[std::path::PathBuf],
        cancel: &CancellationToken,
    ) -> Result<Report> {
        Self::query_with_changes(env, request, exclude, cancel, &[])
    }

    /// Only the application layer supplies repository paths. Queries by the
    /// model never invoke Git or interpret a query as a filesystem operation.
    pub fn query_with_changes(
        env: &ExecutionEnv,
        request: &Request,
        exclude: &[std::path::PathBuf],
        cancel: &CancellationToken,
        changes: &[std::path::PathBuf],
    ) -> Result<Report> {
        let root = env.workdir.canonicalize()?;
        if request.action == Action::Status {
            return store::status(&root, env, &request.scopes);
        }
        let mut book = store::scan(&root, env, request.action, &request.scopes, cancel)?;
        ensure!(!cancel.is_cancelled(), "index cancelled");
        if !exclude.is_empty() {
            book.units
                .retain(|u| !exclude.iter().any(|e| Path::new(&u.path).starts_with(e)));
            book.graph = Graph::new(&book.units, cancel)?;
            book.overview = book.graph.overview(&book.units);
            book.stats.flow_warnings = store::named_entries(&root, &book.units, &mut book.overview);
            book.stats.files = book.units.len();
            book.stats.symbols = book.units.iter().map(|f| f.symbols.len()).sum();
            book.stats.edges = book.graph.len();
        }
        let mut report = if request.action == Action::Migration {
            book.migration(request, cancel)?
        } else if request.action == Action::Impact {
            let selected;
            let targets = if request.scopes.is_empty() {
                changes
            } else {
                selected = changes
                    .iter()
                    .filter(|path| request.scopes.iter().any(|s| path.starts_with(s)))
                    .cloned()
                    .collect::<Vec<_>>();
                &selected
            };
            book.impact(&request.query, targets, cancel)?
        } else {
            book.report(request, cancel)?
        };
        report.scopes.clone_from(&request.scopes);
        Ok(report)
    }

    pub(crate) fn into_code_index(self, root: &Path) -> CodeIndex<Arc<FileEntry>> {
        CodeIndex {
            truncated: self.stats.truncated,
            entries: self
                .units
                .into_iter()
                .map(|u| {
                    Arc::new(FileEntry {
                        path: root.join(u.path),
                        symbols: u.symbols,
                        imports: u.imports,
                    })
                })
                .collect(),
        }
    }
}

pub(crate) fn cached(root: &Path, env: &ExecutionEnv) -> Option<Knowledge> {
    env.index_dir.as_ref()?;
    let canonical = root.canonicalize().ok()?;
    if canonical != env.workdir.canonicalize().ok()? || !store::exists(&canonical, env) {
        return None;
    }
    store::scan(
        &canonical,
        env,
        Action::Overview,
        &[],
        &CancellationToken::new(),
    )
    .ok()
}
