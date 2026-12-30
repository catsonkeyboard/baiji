//! Select a small set of structural evidence for one foreground request.
//! Keep source out of the index. Reading suggested ranges still requires the
//! caller's normal reference preview or explicit --auto-refs opt-in.
use super::*;
use crate::tools::search::tokenize;
use graph::Node;
use std::collections::HashSet;

const MAX_FILES: usize = 8;
const MAX_ROOTS: usize = 3;

fn add(out: &mut Report, anchor: Anchor, score: f64, reason: &'static str) {
    if out.hits.iter().any(|h| h.anchor.path == anchor.path) {
        return;
    }
    if out.hits.len() >= MAX_FILES {
        out.more = true;
        return;
    }
    out.hits.push(Hit {
        anchor,
        score: (score * 100.0).round() / 100.0,
        reason,
    });
}

impl Knowledge {
    fn task_rank(&self, query: &str) -> Vec<(Node, f64)> {
        let lower = query.to_lowercase();
        if query.contains('#') {
            let direct = self.exact_targets(query);
            if !direct.is_empty() {
                return direct.into_iter().map(|n| (n, 2000.0)).collect();
            }
        }
        let mut explicit = Vec::new();
        let mut qualified = false;
        for term in query
            .split_whitespace()
            .map(|w| w.trim_matches(['`', '"', '\'', ',', '，', '。', '(', ')']))
        {
            if term
                .split_once('#')
                .is_some_and(|(path, s)| path.contains('.') && !s.is_empty())
            {
                qualified = true;
                explicit.extend(self.exact_targets(term).into_iter().map(|n| (n, 2000.0)));
                if explicit.len() >= MAX_FILES {
                    break;
                }
            }
        }
        // Never fall back to a same-named symbol from another scope.
        if qualified {
            return explicit;
        }
        let mut entries = self
            .overview
            .entries
            .iter()
            .filter(|(name, _)| lower.contains(&name.to_lowercase()))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        for (_, entry) in entries.into_iter().take(MAX_FILES) {
            if let Some((i, u)) = self
                .units
                .iter()
                .enumerate()
                .find(|(_, u)| u.path == entry.path)
                && let Some(j) = u
                    .symbols
                    .iter()
                    .position(|s| s.line_start == entry.start && s.name == entry.symbol)
            {
                explicit.push((Node(i, Some(j)), 1500.0));
            }
        }
        if !explicit.is_empty() {
            return explicit;
        }

        let mut ranked = self.rank(query);
        let terms = tokenize(query).into_iter().take(64).collect::<HashSet<_>>();
        let identifiers = lower
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| s.len() >= 3)
            .take(64)
            .collect::<HashSet<_>>();
        let mut affinity = BTreeMap::new();
        for (n, score) in &mut ranked {
            let unit = &self.units[n.0];
            let Some(i) = n.1 else {
                continue;
            };
            let symbol = &unit.symbols[i];
            if identifiers.contains(symbol.name.to_ascii_lowercase().as_str()) {
                *score += 100.0;
            }
            // Context terms that also occur in a module path can break ties
            // between declarations. Do not multiply boosts for repeated terms.
            *score += *affinity.entry(n.0).or_insert_with(|| {
                tokenize(&unit.path)
                    .into_iter()
                    .filter(|t| t.len() >= 3 && terms.contains(t))
                    .collect::<HashSet<_>>()
                    .len()
                    .min(4) as f64
                    * 6.0
            });
        }
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked
    }

    pub(super) fn task_report(
        &self,
        query: &str,
        out: &mut Report,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let ranked = self.task_rank(query);
        let Some(&(_, top)) = ranked.first() else {
            return Ok(());
        };
        let mut roots = Vec::new();
        let mut names = HashSet::new();
        let mut counts = BTreeMap::new();
        for &(n, score) in ranked.iter().take_while(|(_, s)| *s >= top * 0.5) {
            if let Some(j) = n.1 {
                *counts
                    .entry((score.to_bits(), self.units[n.0].symbols[j].name.as_str()))
                    .or_insert(0usize) += 1;
            }
        }
        for &(n, score) in &ranked {
            if roots.len() == MAX_ROOTS || score < top * 0.5 || out.hits.len() >= MAX_FILES {
                break;
            }
            if out
                .hits
                .iter()
                .any(|h| h.anchor.path == self.units[n.0].path)
            {
                continue;
            }
            let anchor = n.anchor(&self.units);
            let ambiguous = score < 1500.0
                && counts
                    .get(&(score.to_bits(), anchor.symbol.as_str()))
                    .is_some_and(|n| *n > 1);
            if !ambiguous
                && score < 1500.0
                && !anchor.symbol.is_empty()
                && !names.insert(anchor.symbol.clone())
            {
                continue;
            }
            add(
                out,
                anchor,
                score,
                if ambiguous { "candidate" } else { "match" },
            );
            if !ambiguous {
                roots.push(n);
            }
        }
        let mut routes = Vec::new();
        let mut adjacent = Vec::new();
        for &root in &roots {
            ensure!(!cancel.is_cancelled(), "index cancelled");
            let a = root.anchor(&self.units);
            let target = if root.1.is_none() {
                a.path
            } else {
                format!("{}#L{}", a.path, a.start)
            };
            let reverse = self.impact(&target, &[], cancel)?;
            if let Some(info) = reverse.impact
                && let Some(test) = info.affected.iter().find(|a| a.test)
                && let Some(edge) = test.via.first()
            {
                add(out, edge.from.clone(), 0.0, "test");
                for edge in test.via.iter().rev() {
                    routes.push(edge.from.clone());
                    if !out.links.contains(edge) {
                        out.links.push(edge.clone());
                    }
                }
            }
            // Reserve one neighbor per anchor before filling from the busiest one.
            let mut nearby = self.neighbors(root).collect::<Vec<_>>();
            nearby.sort_by_key(|(edge, n)| {
                (
                    edge.kind == "import",
                    edge.from != root,
                    !impact::test_path(&self.units[n.0].path),
                    *n,
                )
            });
            adjacent.push(nearby);
        }
        for nodes in &adjacent {
            if let Some((edge, n)) = nodes.iter().find(|(_, n)| {
                !out.hits
                    .iter()
                    .any(|h| h.anchor.path == self.units[n.0].path)
            }) {
                add(out, n.anchor(&self.units), 0.0, edge.kind);
                let link = edge.link(&self.units);
                if !out.links.contains(&link) {
                    out.links.push(link);
                }
            }
        }
        for a in routes {
            add(out, a, 0.0, "caller");
        }
        for &root in &roots {
            for node in self.graph.flow_nodes(root, 4).into_iter().flatten() {
                add(out, node.anchor(&self.units), 0.0, "flow");
            }
        }
        for nodes in adjacent {
            for (edge, n) in nodes {
                add(out, n.anchor(&self.units), 0.0, edge.kind);
                if out.more {
                    break;
                }
            }
        }
        for (n, score) in ranked {
            // A weak substring or a lower-ranked homonym is not another
            // implementation just because the evidence budget has room.
            if top >= 100.0 && score < top * 0.5 {
                break;
            }
            let anchor = n.anchor(&self.units);
            if score < 1500.0 && names.contains(&anchor.symbol) {
                continue;
            }
            add(out, anchor, score, "match");
            if out.more {
                break;
            }
        }
        Ok(())
    }
}
