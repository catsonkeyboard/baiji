//! Read-only comparison of caller sets before, during and after a symbol rename.
//! If a declaration is gone, rebuild the graph with a temporary alias. The
//! alias is never stored and never reported as an actual declaration.
use super::*;
use graph::Node;
use std::collections::BTreeSet;

#[derive(Debug, Serialize)]
pub struct Migration {
    pub path: String,
    pub old_symbol: String,
    pub new_symbol: String,
    pub old_declared: bool,
    pub new_declared: bool,
    pub keep_old: bool,
    pub old_users: usize,
    pub new_users: usize,
    pub status: &'static str,
    pub limited: bool,
    pub tests_limited: bool,
    pub tests: Vec<String>,
}

impl Migration {
    pub(super) fn render(&self) -> String {
        format!(
            "\nMigration · {} · old declaration {} · replacement {} · {} old users · {} new users\nCandidate tests{}: {}\nStatic references only. Review imports, aliases, signatures and behavior before completing the change.",
            self.status,
            self.old_declared,
            self.new_declared,
            self.old_users,
            self.new_users,
            if self.tests_limited { " (partial)" } else { "" },
            self.tests.join(", ")
        )
    }
}

pub(super) fn parse(text: &str) -> Result<(&str, &str, &str, bool)> {
    let mut parts = text.split_whitespace();
    let (file, old) = parts
        .next()
        .and_then(|s| s.rsplit_once('#'))
        .ok_or_else(|| anyhow::anyhow!("expected path#old new [keep]"))?;
    let new = parts.next().unwrap_or_default();
    let mode = parts.next();
    let symbol = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            && !s.starts_with(|c: char| c.is_numeric())
    };
    ensure!(
        file.len() <= 1024
            && !file.contains(['\\', '#', ':'])
            && !file.chars().any(char::is_control)
            && file
                .split('/')
                .all(|p| !p.is_empty() && !p.starts_with('.'))
            && symbol(old)
            && symbol(new)
            && old != new
            && matches!(mode, None | Some("keep"))
            && parts.next().is_none(),
        "expected path#old new [keep]"
    );
    Ok((file, old, new, mode.is_some()))
}

impl Knowledge {
    pub(super) fn migration(mut self, req: &Request, cancel: &CancellationToken) -> Result<Report> {
        let (path, old, new, keep_old) = parse(&req.query)?;
        let mut out = Report::empty(Action::Migration);
        out.stats = self.stats.clone();
        let declarations = |name: &str| {
            self.units
                .iter()
                .enumerate()
                .filter(|(_, u)| u.path == path)
                .flat_map(|(i, u)| {
                    u.symbols.iter().enumerate().filter_map(move |(j, s)| {
                        (s.name == name && !matches!(s.kind.as_str(), "impl" | "mod" | "decl"))
                            .then_some(Node(i, Some(j)))
                    })
                })
                .collect::<Vec<_>>()
        };
        let prior = declarations(old);
        let next = declarations(new);
        let mut audit = Migration {
            path: path.into(),
            old_symbol: old.into(),
            new_symbol: new.into(),
            old_declared: !prior.is_empty(),
            new_declared: !next.is_empty(),
            keep_old,
            old_users: 0,
            new_users: 0,
            status: "unresolved",
            limited: self.stats.truncated || self.stats.skipped > 0 || !req.scopes.is_empty(),
            tests_limited: false,
            tests: Vec::new(),
        };
        for (nodes, reason) in [(&prior, "old_declaration"), (&next, "new_declaration")] {
            for &n in nodes.iter().take(8) {
                out.hits.push(Hit {
                    anchor: n.anchor(&self.units),
                    score: 0.0,
                    reason,
                });
            }
        }
        if prior.len() > 1 || next.len() > 1 || (prior.is_empty() && next.is_empty()) {
            if !out.hits.is_empty() {
                audit.status = "ambiguous";
            }
            out.more = prior.len() > 8 || next.len() > 8;
            out.migration = Some(audit);
            return Ok(out);
        }
        let file = prior.first().or(next.first()).unwrap().0;
        let mut tests = BTreeSet::new();
        let mut original = prior.first().copied();
        if original.is_none() {
            let symbols = &mut self.units[file].symbols;
            let mut alias = symbols[next[0].1.unwrap()].clone();
            alias.name = old.into();
            original = Some(Node(file, Some(symbols.len())));
            symbols.push(alias);
            self.graph = Graph::new(&self.units, cancel)?;
        }
        // A dependency on an unrelated export in this file is not evidence
        // that a test exercises this contract. Limit test traversal separately
        // from the direct caller census used by the comparison.
        for name in [old, new] {
            let impact = self.impact(&format!("{path}#{name}"), &[], cancel)?;
            audit.tests_limited |= impact.more;
            if let Some(impact) = impact.impact {
                tests.extend(impact.tests);
            }
        }
        audit.tests_limited |= tests.len() > 64;
        let mut unique = BTreeSet::new();
        for edge in &self.graph.edges {
            ensure!(!cancel.is_cancelled(), "index cancelled");
            let legacy = Some(edge.to) == original;
            if !legacy && Some(&edge.to) != next.first() {
                continue;
            }
            if edge.kind == "import" || !unique.insert((edge.from, legacy)) {
                continue;
            }
            if legacy {
                audit.old_users += 1;
            } else {
                audit.new_users += 1;
            }
            let mut anchor = edge.from.anchor(&self.units);
            // Keep the actual call line visible, including top-level uses.
            if edge.line > 0 {
                anchor.start = edge.line;
                anchor.end = edge.line;
            }
            let reason = match (legacy, audit.old_declared) {
                (true, false) => "stale_candidate",
                (true, true) => "old_user",
                (false, _) => "new_user",
            };
            if out.hits.len() < 64 {
                out.hits.push(Hit {
                    anchor,
                    score: 0.0,
                    reason,
                });
            } else {
                out.more = true;
                audit.limited = true;
            }
        }
        audit.tests = tests.into_iter().take(64).collect();
        audit.status = if !audit.new_declared {
            "replacement_missing"
        } else if keep_old && !audit.old_declared {
            "compatibility_missing"
        } else if !audit.old_declared && audit.old_users > 0 {
            "stale_candidates"
        } else if keep_old {
            "review_compatibility"
        } else if audit.old_declared {
            "old_declaration_present"
        } else if audit.limited {
            "incomplete"
        } else {
            "no_known_old_users"
        };
        out.migration = Some(audit);
        Ok(out)
    }
}
