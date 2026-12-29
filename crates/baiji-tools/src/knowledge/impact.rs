//! Bounded reverse traversal. Every candidate has a concrete shortest path
//! back to a selected target. Never treat a text search hit as a dependency.
use super::{
    Action, Anchor, Hit, Knowledge, Link, Report,
    graph::{Edge, Node, module},
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fmt::Write,
    path::PathBuf,
};
use tokio_util::sync::CancellationToken;

const MAX_HOPS: usize = 4;
const MAX_FILES: usize = 64;
const MAX_NODES: usize = 1024;

#[derive(Debug, Default, Serialize)]
pub struct Impact {
    pub targets: usize,
    pub unmatched: usize,
    pub ambiguous: bool,
    pub direct: usize,
    pub indirect: usize,
    pub modules: BTreeSet<String>,
    pub tests: Vec<String>,
    pub affected: Vec<Affected>,
    pub review_groups: Vec<ReviewGroup>,
}

/// Suggested small read-only assignments. Distance is not a build order.
#[derive(Debug, Serialize)]
pub struct ReviewGroup {
    pub module: String,
    pub depth: usize,
    pub test: bool,
    pub focus: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Affected {
    pub path: String,
    pub depth: usize,
    pub test: bool,
    /// Consumer first, selected target last.
    pub via: Vec<Link>,
}

pub(super) fn test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/')
        .any(|s| matches!(s, "tests" | "test" | "__tests__" | "spec"))
        || name.starts_with("test_")
        || name.starts_with("spec_")
        || name.contains(".test.")
        || name.contains("_test.")
        || name.contains(".spec.")
        || name.ends_with("Test.java")
        || name.ends_with("Tests.java")
}

impl Impact {
    pub(super) fn render(&self) -> String {
        if self.ambiguous {
            return "\nAmbiguous target. Select a declaration with path#L<number>.".into();
        }
        if self.targets == 0 && self.unmatched == 0 {
            return "\nNo changed paths in scope.".into();
        }
        let mut text = format!(
            "\nStatic impact · {} targets · {} direct files · {} indirect files · {} unindexed",
            self.targets, self.direct, self.indirect, self.unmatched
        );
        if !self.modules.is_empty() {
            let _ = write!(
                text,
                "\nAffected modules: {}",
                self.modules.iter().cloned().collect::<Vec<_>>().join(", ")
            );
        }
        for path in &self.tests {
            let _ = write!(text, "\nCandidate test: {path}");
        }
        if self.review_groups.len() > 1 {
            let _ = write!(
                text,
                "\nSuggested review groups ({} total; distance, not execution order)",
                self.review_groups.len()
            );
            for group in self.review_groups.iter().take(8) {
                let _ = write!(
                    text,
                    "\n  {} · {} · {} · {}",
                    group.module,
                    group.depth,
                    if group.test { "test" } else { "source" },
                    group.focus.join(", ")
                );
            }
        }
        for item in &self.affected {
            let _ = write!(text, "\n{} hop(s) · {}", item.depth, item.path);
            for link in &item.via {
                let _ = write!(
                    text,
                    "\n  {}{} {} → {}",
                    link.from.label(),
                    if link.line == 0 {
                        String::new()
                    } else {
                        format!(" L{}", link.line)
                    },
                    link.kind,
                    link.to.label()
                );
            }
        }
        text.push_str("\nStatic candidates only. Check dynamic callers and run applicable tests.");
        text
    }
}

impl Knowledge {
    pub(super) fn exact_targets(&self, raw: &str) -> Vec<Node> {
        let query = raw
            .trim_matches('"')
            .strip_prefix("./")
            .unwrap_or(raw.trim_matches('"'));
        if let Some(i) = self.units.iter().position(|u| u.path == query) {
            return vec![Node(i, None)];
        }
        let (path, name) = query
            .rsplit_once('#')
            .map_or((None, query), |(p, n)| (Some(p), n));
        let line = path.and_then(|_| name.strip_prefix('L')?.parse::<usize>().ok());
        let mut roots = Vec::new();
        for (i, u) in self.units.iter().enumerate() {
            if path.is_some_and(|p| p != u.path) {
                continue;
            }
            for (j, s) in u.symbols.iter().enumerate() {
                if s.name.is_empty() || matches!(s.kind.as_str(), "mod" | "impl" | "decl") {
                    continue;
                }
                if line.map_or(s.name == name, |n| n == s.line_start) {
                    roots.push(Node(i, Some(j)));
                }
            }
        }
        roots
    }

    pub(super) fn impact(
        &self,
        raw: &str,
        changes: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<Report> {
        let mut report = Report::empty(Action::Impact);
        report.stats = self.stats.clone();
        let mut impact = Impact::default();
        let mut roots = if raw.is_empty() {
            let mut pending = changes.iter().collect::<BTreeSet<_>>();
            let matched = self
                .units
                .iter()
                .enumerate()
                .filter_map(|(i, u)| {
                    pending
                        .remove(&PathBuf::from(&u.path))
                        .then_some(Node(i, None))
                })
                .collect::<Vec<_>>();
            impact.unmatched = pending.len();
            matched
        } else {
            let nodes = self.exact_targets(raw);
            impact.ambiguous = nodes.len() > 1;
            impact.unmatched = usize::from(nodes.is_empty());
            nodes
        };
        if roots.len() > MAX_FILES {
            report.more = true;
            roots.truncate(MAX_FILES);
        }
        let hit = |anchor: Anchor, reason| Hit {
            anchor,
            reason,
            score: 0.0,
        };
        for node in &roots {
            report.hits.push(hit(
                node.anchor(&self.units),
                if impact.ambiguous {
                    "candidate"
                } else {
                    "target"
                },
            ));
        }
        if roots.is_empty() || impact.ambiguous {
            report.impact = Some(impact);
            return Ok(report);
        }
        impact.targets = roots.len();
        let by_file = roots[0].1.is_none();
        let key = |node: Node| if by_file { Node(node.0, None) } else { node };
        let mut reverse = HashMap::<Node, Vec<Edge>>::new();
        for &e in &self.graph.edges {
            if key(e.to) != key(e.from) {
                reverse.entry(key(e.to)).or_default().push(e);
            }
        }
        let mut files = roots.iter().map(|n| n.0).collect::<HashSet<_>>();
        let mut seen = roots.iter().copied().collect::<HashSet<_>>();
        let mut queue = roots
            .into_iter()
            .map(|n| (n, Vec::<Edge>::new()))
            .collect::<VecDeque<_>>();
        'search: while let Some((at, path)) = queue.pop_front() {
            ensure!(!cancel.is_cancelled(), "index cancelled");
            let Some(incoming) = reverse.get_mut(&at) else {
                continue;
            };
            // A call site is stronger evidence than a file import.
            incoming.sort_by_key(|e| (e.kind == "import", e.kind != "call", e.from, e.line));
            for &edge in incoming.iter() {
                let from = key(edge.from);
                if seen.contains(&from) {
                    continue;
                }
                if path.len() >= MAX_HOPS {
                    report.more = true;
                    continue;
                }
                if seen.len() >= MAX_NODES || impact.affected.len() >= MAX_FILES {
                    report.more = true;
                    break 'search;
                }
                seen.insert(from);
                let mut chain = vec![edge];
                chain.extend_from_slice(&path);
                if files.insert(from.0) {
                    let unit = &self.units[from.0];
                    let test = test_path(&unit.path);
                    let depth = chain.len();
                    if depth == 1 {
                        impact.direct += 1;
                    } else {
                        impact.indirect += 1;
                    }
                    impact.modules.insert(module(&unit.path));
                    if test {
                        impact.tests.push(unit.path.clone());
                    }
                    report.hits.push(hit(
                        edge.from.anchor(&self.units),
                        if test {
                            "test"
                        } else if depth == 1 {
                            "direct"
                        } else {
                            "indirect"
                        },
                    ));
                    impact.affected.push(Affected {
                        path: unit.path.clone(),
                        depth,
                        test,
                        via: chain.iter().map(|e| e.link(&self.units)).collect(),
                    });
                }
                queue.push_back((from, chain));
            }
        }
        let mut groups = BTreeMap::<_, Vec<String>>::new();
        for hit in &report.hits[..impact.targets] {
            let p = &hit.anchor.path;
            groups
                .entry((test_path(p), 0, module(p)))
                .or_default()
                .push(p.clone());
        }
        for file in &impact.affected {
            groups
                .entry((file.test, file.depth, module(&file.path)))
                .or_default()
                .push(file.path.clone());
        }
        for ((test, depth, module), paths) in groups {
            for focus in paths.chunks(8) {
                impact.review_groups.push(ReviewGroup {
                    test,
                    depth,
                    module: module.clone(),
                    focus: focus.to_vec(),
                });
            }
        }
        report.impact = Some(impact);
        Ok(report)
    }
}
