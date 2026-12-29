//! Static evidence only. Ambiguous names are left unresolved rather than
//! arbitrarily selecting a similarly named file from another module.
use super::*;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Node(pub usize, pub Option<usize>);
impl Node {
    pub(super) fn anchor(self, units: &[Unit]) -> Anchor {
        units[self.0].anchor(self.1)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub from: Node,
    pub to: Node,
    pub line: usize,
    pub kind: &'static str,
}
impl Edge {
    pub(super) fn link(self, units: &[Unit]) -> Link {
        Link {
            from: self.from.anchor(units),
            to: self.to.anchor(units),
            line: self.line,
            kind: self.kind.into(),
        }
    }
}

pub(super) struct Graph {
    pub edges: Vec<Edge>,
    calls: HashMap<Node, Vec<Node>>,
}

fn segments(path: &str) -> Vec<&str> {
    let path = path
        .rsplit_once('.')
        .filter(|(_, ext)| {
            matches!(
                *ext,
                "rs" | "py"
                    | "java"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "cts"
                    | "mts"
                    | "go"
            )
        })
        .map_or(path, |(p, _)| p);
    path.split(['/', ':', '.'])
        .filter(|part| {
            !matches!(
                *part,
                "" | "mod" | "index" | "__init__" | "crate" | "self" | "super" | "*"
            )
        })
        .collect()
}

pub(super) fn module(path: &str) -> String {
    let mut parts = path.split('/').collect::<Vec<_>>();
    parts.pop();
    match parts.as_slice() {
        [] => ".".into(),
        ["crates" | "packages" | "apps" | "src", name, ..] => format!("{}/{}", parts[0], name),
        [first, ..] => first.to_string(),
    }
}

fn import_file(source: &Unit, raw: &str, paths: &HashMap<String, Vec<usize>>) -> Option<usize> {
    let unique = |key: &str| match paths.get(key)?.as_slice() {
        [one] => Some(*one),
        _ => None,
    };
    let mut parts = segments(raw);
    if parts.is_empty() {
        return None;
    }
    // In a Cargo workspace, crate:: refers only to the current package.
    // Never resolve it to an unrelated package whose suffix happens to match.
    if source.language == "Rust" && raw.starts_with("crate::") {
        let base = if source.path.starts_with("src/") {
            "/src".to_owned()
        } else if let Some((package, _)) = source.path.rsplit_once("/src/") {
            format!("/{package}/src")
        } else {
            return None;
        };
        let top_level = parts.len() == 1;
        while !parts.is_empty() {
            if let Some(file) = unique(&format!("{base}/{}", parts.join("/"))) {
                return Some(file);
            }
            parts.pop();
        }
        return if top_level {
            unique(&format!("{base}/lib"))
        } else {
            None
        };
    }
    if raw.starts_with('.') || raw.starts_with("super::") || raw.starts_with("self::") {
        let mut dir = source.path.split('/').collect::<Vec<_>>();
        dir.pop();
        let up = if source.language == "Python" {
            raw.chars()
                .take_while(|c| *c == '.')
                .count()
                .saturating_sub(1)
        } else if raw.starts_with("super::") {
            raw.split("::")
                .take_while(|s| *s == "super")
                .count()
                .saturating_sub(usize::from(!source.path.ends_with("mod.rs")))
        } else {
            raw.split('/').take_while(|c| *c == "..").count()
        };
        if up > dir.len() {
            return None;
        }
        dir.truncate(dir.len() - up);
        let mut full = dir;
        full.extend(parts.iter().copied());
        if let Some(found) = unique(&format!("/{}", full.join("/"))) {
            return Some(found);
        }
        if raw.starts_with('.') && source.language != "Rust" {
            return None;
        }
    }
    // Resolve the longest unique module path, dropping imported member names.
    while !parts.is_empty() {
        let key = parts.join("/");
        if source.language == "Rust"
            && raw.contains("::")
            && let Some(i) = unique(&format!("@rust/{key}"))
        {
            return Some(i);
        }
        if let Some(i) = unique(&key) {
            return Some(i);
        }
        parts.pop();
    }
    None
}

impl Graph {
    pub fn len(&self) -> usize {
        self.edges.len()
    }
    pub fn new(units: &[Unit], cancel: &CancellationToken) -> Result<Self> {
        let mut paths: HashMap<String, Vec<usize>> = HashMap::new();
        let mut symbols: HashMap<&str, Vec<Node>> = HashMap::new();
        for (file, u) in units.iter().enumerate() {
            let parts = segments(&u.path);
            paths
                .entry(format!("/{}", parts.join("/")))
                .or_default()
                .push(file);
            // Conventional workspace layout only. Aliases or multiple matches
            // must not create a guessed relation.
            if u.language == "Rust"
                && let [root, package, "src", rest @ ..] = parts.as_slice()
                && matches!(*root, "crates" | "packages")
                && *rest != ["main"]
            {
                let mut key = format!("@rust/{}", package.replace('-', "_"));
                if *rest != ["lib"] {
                    key.push('/');
                    key.push_str(&rest.join("/"));
                }
                paths.entry(key).or_default().push(file);
            }
            for start in 0..parts.len() {
                paths
                    .entry(parts[start..].join("/"))
                    .or_default()
                    .push(file);
            }
            for (j, s) in u.symbols.iter().enumerate() {
                if !s.name.is_empty() && !matches!(s.kind.as_str(), "impl" | "mod" | "decl") {
                    symbols
                        .entry(&s.name)
                        .or_default()
                        .push(Node(file, Some(j)));
                }
            }
        }
        let names = units
            .iter()
            .map(|u| {
                let mut names = HashSet::new();
                if let Some(stem) = segments(&u.path).last() {
                    names.insert(stem.to_lowercase());
                }
                for s in &u.symbols {
                    if matches!(
                        s.kind.as_str(),
                        "struct" | "class" | "enum" | "interface" | "type" | "trait" | "impl"
                    ) {
                        names.insert(s.name.to_lowercase());
                    }
                }
                names
            })
            .collect::<Vec<_>>();
        let mut edges = Vec::new();
        let mut calls: HashMap<Node, Vec<Node>> = HashMap::new();
        for (file, u) in units.iter().enumerate() {
            ensure!(!cancel.is_cancelled(), "index cancelled");
            let mut imports = HashSet::new();
            for raw in &u.imports {
                if let Some(to) = import_file(u, raw, &paths)
                    && file != to
                    && imports.insert(to)
                {
                    edges.push(Edge {
                        from: Node(file, None),
                        to: Node(to, None),
                        line: 0,
                        kind: "import",
                    });
                }
            }
            let mut seen = HashSet::new();
            for reference in &u.uses {
                let Some(found) = symbols.get(reference.name.as_str()) else {
                    continue;
                };
                if found.len() > 128 {
                    continue;
                }
                let receiver = reference.qualifier.as_deref();
                let qualifier = receiver.filter(|s| !s.is_empty()).map(str::to_lowercase);
                let mut best = None;
                let mut rank = 0;
                for &candidate in found {
                    let target = &units[candidate.0];
                    if target.language != u.language
                        && !([&target.language, &u.language].iter().all(|s| {
                            matches!(s.as_str(), "TypeScript" | "TypeScriptTsx" | "JavaScript")
                        }))
                    {
                        continue;
                    }
                    let symbol = &target.symbols[candidate.1.unwrap()];
                    if !reference.call && matches!(symbol.kind.as_str(), "method" | "fn" | "def") {
                        continue;
                    }
                    let imported = imports.contains(&candidate.0);
                    let qualified = qualifier
                        .as_ref()
                        .is_some_and(|part| names[candidate.0].contains(part));
                    let score = if candidate.0 == file {
                        if receiver.is_some()
                            && !qualified
                            && !matches!(receiver, Some("Self" | "self" | "this"))
                        {
                            continue;
                        }
                        5
                    } else if qualified && imported {
                        4
                    } else if imported
                        && (receiver.is_none()
                            || qualified
                            || matches!(
                                u.language.as_str(),
                                "Java" | "TypeScript" | "TypeScriptTsx" | "JavaScript" | "Python"
                            ))
                    {
                        3
                    } else if qualified {
                        2
                    } else if matches!(u.language.as_str(), "Go" | "Java")
                        && Path::new(&target.path).parent() == Path::new(&u.path).parent()
                    {
                        1
                    } else {
                        continue;
                    };
                    if score > rank {
                        rank = score;
                        best = Some(candidate);
                    } else if score == rank {
                        best = None;
                    }
                }
                let Some(to) = best else { continue };
                let from = Node(file, reference.owner);
                if to == from || !seen.insert((from, to, reference.call)) {
                    continue;
                }
                let kind = if reference.call { "call" } else { "type" };
                edges.push(Edge {
                    from,
                    to,
                    line: reference.line,
                    kind,
                });
                if reference.call && from.1.is_some() {
                    calls.entry(from).or_default().push(to);
                }
            }
        }
        Ok(Self { edges, calls })
    }

    /// Return bounded, cycle-free paths from a declared entry. Every step is
    /// backed by a call site, never by directory proximity alone.
    pub fn flows(&self, units: &[Unit], start: Node, limit: usize) -> Vec<Vec<Anchor>> {
        self.flow_nodes(start, limit)
            .into_iter()
            .map(|path| path.into_iter().map(|n| n.anchor(units)).collect())
            .collect()
    }

    pub fn flow_nodes(&self, start: Node, limit: usize) -> Vec<Vec<Node>> {
        let mut queue = VecDeque::from([vec![start]]);
        let mut seen = HashSet::from([start]);
        let mut result = Vec::new();
        while let Some(path) = queue.pop_front() {
            let current = *path.last().unwrap();
            let mut extended = false;
            if path.len() < 7
                && let Some(next) = self.calls.get(&current)
            {
                for &child in next {
                    if seen.len() >= 128 {
                        break;
                    }
                    if seen.insert(child) {
                        let mut steps = path.clone();
                        steps.push(child);
                        queue.push_back(steps);
                        extended = true;
                    }
                }
            }
            if !extended && path.len() > 1 {
                result.push(path);
                if result.len() >= limit {
                    break;
                }
            }
        }
        result
    }

    pub fn overview(&self, units: &[Unit]) -> Overview {
        let mut languages = BTreeMap::new();
        let labels = units.iter().map(|u| module(&u.path)).collect::<Vec<_>>();
        let mut groups: BTreeMap<String, (usize, usize, BTreeSet<String>)> = BTreeMap::new();
        for (u, label) in units.iter().zip(&labels) {
            *languages.entry(u.language.clone()).or_default() += 1;
            let values = groups.entry(label.clone()).or_default();
            values.0 += 1;
            values.1 += u.symbols.len();
        }
        let mut inbound = HashSet::new();
        for edge in &self.edges {
            if edge.kind == "call" {
                inbound.insert(edge.to);
            }
            let a = &labels[edge.from.0];
            let b = &labels[edge.to.0];
            if a != b {
                groups.get_mut(a).unwrap().2.insert(b.clone());
            }
        }
        let modules = groups
            .into_iter()
            .map(|(path, (files, symbols, dependencies))| Module {
                path,
                files,
                symbols,
                dependencies: dependencies.into_iter().collect(),
            })
            .collect();
        let mut roots = self.calls.keys().copied().collect::<Vec<_>>();
        roots.sort_by_cached_key(|n| {
            let u = &units[n.0];
            let name = &u.symbols[n.1.unwrap()].name;
            let role = match name.as_str() {
                "main" | "run" | "handle" | "dispatch" | "execute" | "start" => 0,
                _ if !inbound.contains(n) => 1,
                _ => 2,
            };
            (
                u.path.contains("test") || name.starts_with("test"),
                role,
                std::cmp::Reverse(self.calls[n].len()),
                *n,
            )
        });
        let mut flows = Vec::new();
        for root in roots.into_iter().take(64) {
            if let Some(flow) = self.flows(units, root, 32).into_iter().max_by_key(|flow| {
                (
                    flow.windows(2).filter(|p| p[0].path != p[1].path).count(),
                    flow.len(),
                )
            }) {
                flows.push(flow);
            }
            if flows.len() >= 12 {
                break;
            }
        }
        let mut declarations = BTreeMap::new();
        for symbol in units.iter().flat_map(|u| &u.symbols) {
            *declarations.entry(symbol.kind.clone()).or_default() += 1;
        }
        Overview {
            declarations,
            entries: BTreeMap::new(),
            languages,
            modules,
            flows,
        }
    }
}
