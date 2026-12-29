use super::*;
use graph::Node;
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Status,
    Build,
    Rebuild,
    Overview,
    Search,
    Related,
    Impact,
    Flow,
    Task,
}
impl Action {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "status" => Self::Status,
            "build" | "refresh" => Self::Build,
            "rebuild" => Self::Rebuild,
            "overview" => Self::Overview,
            "search" => Self::Search,
            "related" => Self::Related,
            "impact" => Self::Impact,
            "flow" => Self::Flow,
            "task" => Self::Task,
            _ => return None,
        })
    }
    pub fn query(self) -> bool {
        matches!(
            self,
            Self::Search | Self::Related | Self::Impact | Self::Flow | Self::Task
        )
    }
}
#[derive(Clone, Debug)]
pub struct Request {
    pub action: Action,
    pub query: String,
    pub scopes: Vec<std::path::PathBuf>,
}
impl Request {
    pub fn new(action: Action, query: &str) -> Result<Self> {
        let mut text = query.trim();
        ensure!(text.len() <= 8192, "index query too long");
        let mut scopes = Vec::new();
        while let Some(rest) = text.strip_prefix("in:") {
            let (dir, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let dir = dir.strip_suffix('/').unwrap_or(dir);
            ensure!(
                scopes.len() < 8
                    && dir.len() <= 1024
                    && !dir.contains(['\\', ':', '*', '?', '[', ']'])
                    && !dir.chars().any(char::is_control)
                    && dir.split('/').all(|c| !c.is_empty() && !c.starts_with('.')),
                "expected up to eight relative scope paths"
            );
            scopes.push(std::path::PathBuf::from(dir));
            text = tail.trim_start();
        }
        scopes.sort();
        scopes.dedup_by(|later, earlier| later.starts_with(&*earlier));
        ensure!(
            action == Action::Impact || action.query() != text.is_empty(),
            "unexpected or missing index query"
        );
        Ok(Self {
            action,
            query: text.into(),
            scopes,
        })
    }
    pub fn parse(args: &str) -> Result<Self> {
        let (name, q) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let action = Action::parse(name).ok_or_else(|| anyhow::anyhow!("unknown index action"))?;
        Self::new(action, q)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub anchor: Anchor,
    pub reason: &'static str,
    pub score: f64,
}
#[derive(Debug, Serialize)]
pub struct Report {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<std::path::PathBuf>,
    pub action: Action,
    pub stats: Stats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<Overview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<Impact>,
    pub hits: Vec<Hit>,
    pub links: Vec<Link>,
    pub flows: Vec<Vec<Anchor>>,
    pub more: bool,
}

impl Anchor {
    pub fn label(&self) -> String {
        if self.symbol.is_empty() {
            return self.path.clone();
        }
        format!(
            "{}:{}-{}  {} {}",
            self.path, self.start, self.end, self.kind, self.symbol
        )
    }
}
impl Report {
    pub(super) fn empty(action: Action) -> Self {
        Self {
            action,
            stats: Stats::default(),
            scopes: Vec::new(),
            overview: None,
            impact: None,
            hits: vec![],
            links: vec![],
            flows: vec![],
            more: false,
        }
    }
    pub fn render(&self) -> String {
        let s = &self.stats;
        let mut out = format!(
            "{} files · {} symbols · {} edges · {}\nparsed {} · reused {} · added {} · changed {} · removed {} · skipped {}",
            s.files,
            s.symbols,
            s.edges,
            if s.persisted {
                "persistent"
            } else {
                "in memory"
            },
            s.parsed,
            s.reused,
            s.added,
            s.changed,
            s.removed,
            s.skipped
        );
        if !self.scopes.is_empty() {
            let paths = self
                .scopes
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>();
            let _ = write!(
                out,
                "\nScope only · {} · dependencies outside this selection are omitted",
                paths.join(", ")
            );
        }
        if s.flow_warnings > 0 {
            let _ = write!(
                out,
                "\nUnresolved project flow entries: {}",
                s.flow_warnings
            );
        }
        if s.truncated {
            out.push_str("\nINDEX INCOMPLETE: safety limit reached");
        }
        if s.recovered {
            out.push_str("\nInvalid or outdated snapshot rebuilt");
        }
        if self.action == Action::Status && !s.persisted {
            out.push_str("\nNo saved index. Run baiji index build to enable persistence.");
        }
        let mut flows = &self.flows;
        if let Some(overview) = &self.overview {
            let _ = write!(out, "\nLanguages  {:?}", overview.languages);
            let _ = write!(out, "\nDeclarations  {:?}", overview.declarations);
            for (name, entry) in &overview.entries {
                let _ = write!(out, "\n{name} → {}", entry.label());
            }
            for module in overview.modules.iter().take(40) {
                let _ = write!(
                    out,
                    "\n{}  ({} files, {} symbols) → {}",
                    module.path,
                    module.files,
                    module.symbols,
                    module
                        .dependencies
                        .iter()
                        .take(10)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            flows = &overview.flows;
        }
        if let Some(impact) = &self.impact {
            out.push_str(&impact.render());
        }
        for (i, hit) in self.hits.iter().enumerate() {
            let _ = write!(out, "\n{}  {}  [{}]", i + 1, hit.anchor.label(), hit.reason);
        }
        for edge in &self.links {
            let _ = write!(
                out,
                "\n{}  {}{} → {}",
                edge.kind,
                edge.from.label(),
                if edge.line > 0 {
                    format!(" (L{})", edge.line)
                } else {
                    String::new()
                },
                edge.to.label()
            );
        }
        for flow in flows {
            let _ = write!(
                out,
                "\nPossible flow  {}",
                flow.iter()
                    .map(Anchor::label)
                    .collect::<Vec<_>>()
                    .join(" → ")
            );
        }
        if self.impact.is_none() && self.action.query() && self.hits.is_empty() {
            out.push_str("\nNo matching code");
        }
        if self.more {
            out.push_str("\nMore results available. Narrow the query.");
        }
        out
    }
}

impl Knowledge {
    fn rank(&self, q: &str) -> Vec<(Node, f64)> {
        let query = q.trim_matches('"').to_lowercase();
        if query.is_empty() {
            return vec![];
        }
        if let Some((file, line)) = q.rsplit_once("#L")
            && let Ok(start) = line.parse::<usize>()
        {
            let mut exact = Vec::new();
            for (i, unit) in self
                .units
                .iter()
                .enumerate()
                .filter(|(_, u)| u.path == file)
            {
                for (j, s) in unit
                    .symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.line_start == start)
                {
                    exact.push((
                        Node(i, Some(j)),
                        if matches!(s.kind.as_str(), "fn" | "method" | "def") {
                            1100.0
                        } else {
                            1000.0
                        },
                    ));
                }
            }
            exact.sort_by_key(|(_, s)| std::cmp::Reverse(*s as usize));
            return exact;
        }
        if let Some((path, symbol)) = q.rsplit_once('#') {
            let roots = self.exact_targets(q);
            if !roots.is_empty()
                || (path.contains('.') && !q.contains(char::is_whitespace) && !symbol.is_empty())
            {
                return roots.into_iter().map(|node| (node, 1000.0)).collect();
            }
        }
        let mut docs = Vec::new();
        let mut boost = Vec::new();
        for (i, u) in self.units.iter().enumerate() {
            let path = u.path.to_lowercase();
            if path == query {
                return vec![(Node(i, None), 1000.0)];
            }
            docs.push((Node(i, None), u.path.as_str()));
            if path.contains(&query) {
                boost.push((Node(i, None), 12.0));
            }
            for (j, s) in u.symbols.iter().enumerate() {
                if s.name.is_empty() {
                    continue;
                }
                let node = Node(i, Some(j));
                docs.push((node, &s.name));
                let name = s.name.to_lowercase();
                if name == query {
                    boost.push((
                        node,
                        if matches!(s.kind.as_str(), "impl" | "mod") {
                            800.0
                        } else {
                            1000.0
                        },
                    ));
                } else if name.contains(&query) {
                    boost.push((node, 30.0));
                } else if name.chars().count() >= 3 && query.contains(&name) {
                    boost.push((node, 25.0));
                }
            }
        }
        let mut scores = BTreeMap::<Node, f64>::new();
        for (i, score) in
            crate::tools::search::rank_names(q, docs.iter().map(|(_, text)| *text), 256)
        {
            scores.insert(docs[i].0, score);
        }
        for (node, extra) in boost {
            *scores.entry(node).or_default() += extra;
        }
        let mut ranked = scores.into_iter().collect::<Vec<_>>();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked
    }

    fn neighbors(&self, node: Node) -> impl Iterator<Item = (&graph::Edge, Node)> {
        self.graph.edges.iter().filter_map(move |e| {
            let matches = |n: Node| n == node || (node.1.is_none() && n.0 == node.0);
            if matches(e.from) {
                Some((e, e.to))
            } else if matches(e.to) {
                Some((e, e.from))
            } else {
                None
            }
        })
    }
    pub(super) fn report(self, request: &Request, cancel: &CancellationToken) -> Result<Report> {
        let mut result = Report::empty(request.action);
        result.stats = self.stats.clone();
        if !request.action.query() {
            result.overview = Some(self.overview);
            return Ok(result);
        }
        let mut ranked = self.rank(&request.query);
        let mut named = false;
        if request.action != Action::Search {
            let q = request.query.to_lowercase();
            if let Some((_, entry)) = self
                .overview
                .entries
                .iter()
                .filter(|(name, _)| {
                    q == name.to_lowercase()
                        || request.action == Action::Task && q.contains(&name.to_lowercase())
                })
                .max_by_key(|(name, _)| name.len())
                && let Some(file) = self.units.iter().position(|u| u.path == entry.path)
                && let Some(symbol) = self.units[file]
                    .symbols
                    .iter()
                    .position(|s| s.line_start == entry.start && s.name == entry.symbol)
            {
                named = true;
                ranked.clear();
                ranked.push((Node(file, Some(symbol)), 1000.0));
            }
        }
        let Some(&(first, top)) = ranked.first() else {
            return Ok(result);
        };
        let hit = |n: Node, score: f64, reason| Hit {
            anchor: n.anchor(&self.units),
            score: (score * 100.0).round() / 100.0,
            reason,
        };
        match request.action {
            Action::Search => {
                result.more = ranked.len() > 40;
                result.hits = ranked
                    .into_iter()
                    .take(40)
                    .map(|(n, score)| hit(n, score, "match"))
                    .collect();
            }
            Action::Task => {
                let mut used = HashSet::new();
                let mut add = |n: Node, score: f64, why| {
                    if result.hits.len() < 8 && used.insert(n.0) {
                        result.hits.push(hit(n, score, why));
                    }
                };
                add(first, top, "match");
                // Reserve space for structural evidence instead of spending
                // nearly every slot on lexical matches.
                for (n, score) in ranked.iter().skip(1).take(2) {
                    if *score >= top * 0.5 {
                        add(*n, *score, "match");
                    }
                }
                if named {
                    for node in self.graph.flow_nodes(first, 4).into_iter().flatten() {
                        add(node, 0.0, "flow");
                    }
                }
                // A strong unambiguous match may be tested indirectly through
                // callers. Reserve one normal preview slot, never execute it.
                if first.1.is_some()
                    && (named
                        || (top >= 25.0 && ranked.get(1).is_none_or(|(_, score)| *score < top)))
                {
                    let anchor = first.anchor(&self.units);
                    let target = format!("{}#L{}", anchor.path, anchor.start);
                    let reverse = self.impact(&target, &[], cancel)?;
                    if let Some(test) = reverse.hits.into_iter().find(|h| h.reason == "test")
                        && let Some(file) =
                            self.units.iter().position(|u| u.path == test.anchor.path)
                        && let Some(symbol) = self.units[file].symbols.iter().position(|s| {
                            s.line_start == test.anchor.start && s.name == test.anchor.symbol
                        })
                    {
                        add(Node(file, Some(symbol)), 0.0, "test");
                    }
                }
                let mut adjacent = self.neighbors(first).collect::<Vec<_>>();
                adjacent.sort_by_key(|(e, n)| {
                    let test = impact::test_path(&self.units[n.0].path);
                    (e.kind == "import", !test, e.to != first)
                });
                for (e, n) in adjacent {
                    add(n, 0.0, e.kind);
                }
                for (n, score) in ranked {
                    add(n, score, "match");
                }
            }
            Action::Related | Action::Flow => {
                let mut seen = BTreeSet::new();
                for (n, score) in ranked
                    .into_iter()
                    .take_while(|(_, score)| *score == top)
                    .take(8)
                {
                    if seen.insert(n) {
                        result.hits.push(hit(n, score, "match"));
                    }
                    if request.action == Action::Flow {
                        let roots = if n.1.is_some() {
                            vec![n]
                        } else {
                            (0..self.units[n.0].symbols.len())
                                .map(|j| Node(n.0, Some(j)))
                                .collect()
                        };
                        for root in roots {
                            if result.flows.len() >= 12 {
                                result.more = true;
                                break;
                            }
                            result.flows.extend(self.graph.flows(
                                &self.units,
                                root,
                                (12 - result.flows.len()).min(4),
                            ));
                        }
                        for node in result.flows.iter().flatten() {
                            if !result.hits.iter().any(|h| h.anchor == *node) {
                                result.hits.push(Hit {
                                    anchor: node.clone(),
                                    score: 0.0,
                                    reason: "call",
                                });
                            }
                        }
                    } else {
                        for (edge, other) in self.neighbors(n) {
                            if result.links.len() >= 64 {
                                result.more = true;
                                break;
                            }
                            result.links.push(edge.link(&self.units));
                            if seen.insert(other) {
                                result.hits.push(hit(other, 0.0, edge.kind));
                            }
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(result)
    }
}
