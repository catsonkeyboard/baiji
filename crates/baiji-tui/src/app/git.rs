//! Local Git requests run off the terminal event loop. Only a separate,
//! unmodified 'y' on a reviewed branch plan can enter the mutation path.
use super::{App, ChatLine};
use crate::i18n::Lang;
use baiji_app::{
    changes::{ChangeHistory, WriteEvidence},
    git::{BranchAction, BranchPlan, Error, PatchKind, Repository, Result, Status},
    references::LineRange,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::task::JoinHandle;

pub(super) fn local(cmd: &str) -> bool {
    matches!(cmd, "git" | "branch" | "history" | "blame")
}

#[derive(Clone)]
enum Query {
    Status,
    Patch(PatchKind, Option<String>),
    History(Option<String>),
    Show(String),
    Blame(String, Option<LineRange>),
    Branches,
    Branch(BranchAction, String),
}

fn path(arg: &str) -> Option<String> {
    let raw = arg.trim();
    let raw = raw
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(raw);
    (!raw.is_empty()).then(|| raw.into())
}

impl Query {
    fn parse(cmd: &str, args: &str) -> Option<Self> {
        let (verb, tail) = args
            .split_once(char::is_whitespace)
            .map_or((args, ""), |(a, b)| (a, b.trim()));
        match (cmd, verb) {
            ("git", "" | "status") if tail.is_empty() => Some(Self::Status),
            ("git", "diff") => Some(Self::Patch(PatchKind::Diff, path(tail))),
            ("git", "staged") => Some(Self::Patch(PatchKind::Staged, path(tail))),
            ("history", "show") if !tail.is_empty() => Some(Self::Show(tail.into())),
            ("history", "show") => None,
            ("history", _) => Some(Self::History(path(args))),
            ("blame", _) => {
                let (file, range) = if let Some(at) = args.rfind("#L") {
                    (path(&args[..at])?, LineRange::parse(&args[at..]).ok()?)
                } else {
                    (path(args)?, None)
                };
                Some(Self::Blame(file, range))
            }
            ("branch", "" | "list") if tail.is_empty() => Some(Self::Branches),
            ("branch", "create" | "switch") if !tail.is_empty() => Some(Self::Branch(
                if verb == "create" {
                    BranchAction::Create
                } else {
                    BranchAction::Switch
                },
                tail.into(),
            )),
            _ => None,
        }
    }

    fn adjacent(&self, next: bool) -> Option<Self> {
        match (self, next) {
            (Self::Status, true) | (Self::Patch(PatchKind::Staged, None), false) => {
                Some(Self::Patch(PatchKind::Diff, None))
            }
            (Self::Status, false) | (Self::Patch(PatchKind::Diff, None), true) => {
                Some(Self::Patch(PatchKind::Staged, None))
            }
            (Self::Patch(_, None), _) => Some(Self::Status),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub panel: Option<Panel>,
    pub branches: Vec<String>,
    pub paths: Vec<String>,
    pub commits: Vec<String>,
    baseline: Option<Arc<BTreeSet<PathBuf>>>,
    generation: u64,
}

pub(crate) enum Panel {
    Loading {
        job: JoinHandle<Result<Loaded>>,
        applying: bool,
    },
    View(Box<View>),
}

pub(crate) struct View {
    query: Query,
    plan: Option<BranchPlan>,
    pub title: String,
    pub body: String,
    pub rendered: Option<(usize, Vec<ratatui::text::Line<'static>>)>,
    pub truncated: bool,
    pub omitted: usize,
    pub scroll: usize,
    pub max: usize,
    pub page: usize,
}
impl View {
    pub fn confirming(&self) -> bool {
        self.plan.is_some()
    }
    pub fn tabs(&self) -> bool {
        self.query.adjacent(true).is_some()
    }
}

pub(crate) struct Loaded {
    view: Box<View>,
    status: Option<Status>,
    branches: Option<Vec<String>>,
    commits: Option<Vec<String>>,
    switched: bool,
}

fn status_text(
    status: &Status,
    workspace: &Path,
    initial: Option<&BTreeSet<PathBuf>>,
    history: Option<&ChangeHistory>,
    lang: Lang,
) -> String {
    let words = lang.git();
    let head = status
        .head
        .as_ref()
        .map(|s| s.chars().take(10).collect::<String>())
        .unwrap_or_else(|| words.initial.into());
    let mut title = format!(
        "{}  ·  {head}",
        status.branch.as_deref().unwrap_or(words.detached)
    );
    if let Some(upstream) = &status.upstream {
        title.push_str(&format!(
            "  →  {upstream}  ↑{} ↓{}",
            status.ahead, status.behind
        ));
    }
    let entries = &status.changes;
    if entries.is_empty() {
        return format!("{title}\n\n{}", words.clean);
    }
    let writes = history
        .map(ChangeHistory::write_evidence)
        .unwrap_or_default();
    let mut lines = vec![
        title,
        format!(
            "{} {}   {} {}   {} {}   {} {}",
            words.staged,
            entries.iter().filter(|e| e.staged()).count(),
            words.work,
            entries.iter().filter(|e| e.unstaged()).count(),
            words.untracked,
            entries.iter().filter(|e| e.untracked()).count(),
            words.conflicts,
            entries.iter().filter(|e| e.conflict).count()
        ),
        words.legend.to_string(),
        String::new(),
    ];
    for item in entries {
        let evidence = writes.get(&workspace.join(&item.path));
        let existed = initial.map_or(evidence.is_none(), |s| {
            s.contains(&item.path) || item.original.as_ref().is_some_and(|p| s.contains(p))
        });
        let mut labels = Vec::new();
        if existed {
            labels.push(words.before);
        }
        if item.staged() {
            labels.push(words.staged);
        }
        if item.unstaged() {
            labels.push(words.work);
        }
        if item.untracked() {
            labels.push(words.untracked);
        }
        if item.conflict {
            labels.push(words.conflicts);
        }
        match evidence {
            Some(WriteEvidence::Current) => labels.push("Baiji"),
            Some(WriteEvidence::Mixed) => {
                labels.push("Baiji");
                labels.push(words.mixed);
            }
            Some(WriteEvidence::ChangedSince) => labels.push(words.changed),
            None if !existed => labels.push(words.other),
            None => {}
        }
        let old = item
            .original
            .as_ref()
            .map_or_else(String::new, |p| format!("{p:?} → "));
        lines.push(format!(
            "{}{}  {old}{:?}   [{}]",
            item.index,
            item.worktree,
            item.path,
            labels.join(" · ")
        ));
    }
    lines.join("\n")
}

fn read(
    root: &Path,
    query: Query,
    initial: Option<Arc<BTreeSet<PathBuf>>>,
    history: Option<ChangeHistory>,
    lang: Lang,
) -> Result<Loaded> {
    let repo = Repository::open(root)?;
    let words = lang.git();
    let mut status = None;
    let mut branches = None;
    let mut commits = None;
    let mut omitted = 0;
    let mut truncated = false;
    let mut plan = None;
    let (title, body) = match &query {
        Query::Status => {
            let snapshot = repo.status()?;
            let body = status_text(
                &snapshot,
                repo.workspace(),
                initial.as_deref(),
                history.as_ref(),
                lang,
            );
            status = Some(snapshot);
            (words.status.to_owned(), body)
        }
        Query::Patch(_, _) | Query::Show(_) => {
            let (title, patch) = match &query {
                Query::Patch(kind, filter) => {
                    let title = if *kind == PatchKind::Staged {
                        words.staged
                    } else {
                        words.work
                    };
                    (
                        format!("Git · {title}"),
                        repo.patch(*kind, filter.as_deref())?,
                    )
                }
                Query::Show(id) => (format!("{} · {id}", words.history), repo.show(id)?),
                _ => unreachable!(),
            };
            omitted = patch.omitted;
            truncated = patch.truncated;
            (title, patch.content)
        }
        Query::History(filter) => {
            let output = repo.history(filter.as_deref())?;
            truncated = output.truncated;
            commits = Some(
                output
                    .content
                    .lines()
                    .filter_map(|s| s.split_whitespace().next())
                    .filter(|s| s.bytes().all(|c| c.is_ascii_hexdigit()))
                    .map(String::from)
                    .collect(),
            );
            (words.history.to_string(), output.content)
        }
        Query::Blame(file, range) => {
            let output = repo.blame(file, *range)?;
            truncated = output.truncated;
            (format!("{} · {file}", words.blame), output.content)
        }
        Query::Branches => {
            let snapshot = repo.status()?;
            let local = repo.branches()?;
            let body = local
                .iter()
                .map(|(name, id)| {
                    let marker = if Some(name) == snapshot.branch.as_ref() {
                        "*"
                    } else {
                        " "
                    };
                    format!(
                        "{marker}  {name}  ·  {}",
                        id.chars().take(10).collect::<String>()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            branches = Some(local.into_iter().map(|(s, _)| s).collect());
            status = Some(snapshot);
            (words.branches.to_owned(), body)
        }
        Query::Branch(action, name) => {
            let preview = repo.branch_plan(*action, name)?;
            let body = format!(
                "{}\n\n{}  {}\n→ {}  {}",
                lang.branch_question(*action),
                preview.source(),
                preview.head(),
                preview.target(),
                preview.destination()
            );
            plan = Some(preview);
            (words.branches.to_owned(), body)
        }
    };
    let mut body = if body.is_empty() {
        words.empty.to_string()
    } else {
        body
    };
    if body.len() > 256 * 1024 {
        body.truncate(body.floor_char_boundary(256 * 1024));
        truncated = true;
    }
    let view = View {
        rendered: None,
        query,
        plan,
        title,
        body,
        truncated,
        omitted,
        scroll: 0,
        max: 0,
        page: 1,
    };
    Ok(Loaded {
        view: Box::new(view),
        status,
        branches,
        commits,
        switched: false,
    })
}

impl App {
    pub(super) fn git_command(&mut self, cmd: &str, args: &str) {
        let Some(query) = Query::parse(cmd, args) else {
            self.lines
                .push(ChatLine::System(self.strings.lang.git().usage.into()));
            return;
        };
        if matches!(query, Query::Branch(..))
            && (self.agent_running || self.plan_mode || self.pending.is_some())
        {
            let note = if self.plan_mode {
                self.strings.lang.git().plan
            } else {
                self.strings.cmd_blocked_running
            };
            self.lines.push(ChatLine::System(note.into()));
            return;
        }
        self.load_git(query);
    }

    fn load_git(&mut self, query: Query) {
        let root = self.workdir.clone();
        let initial = self.git.baseline.clone();
        let history = self.session.change_history().cloned();
        let lang = self.strings.lang;
        self.git.panel = Some(Panel::Loading {
            applying: false,
            job: tokio::task::spawn_blocking(move || read(&root, query, initial, history, lang)),
        });
    }

    pub(super) async fn receive_git(state: &mut State) -> Result<Loaded> {
        let Some(Panel::Loading { job, .. }) = &mut state.panel else {
            return std::future::pending().await;
        };
        job.await.map_err(|_| Error::Failed)?
    }

    pub(super) fn show_git(&mut self, result: Result<Loaded>) {
        let applying = matches!(self.git.panel, Some(Panel::Loading { applying: true, .. }));
        self.git.panel = None;
        match result {
            Err(error) => {
                self.lines.push(ChatLine::System(format!(
                    "Git · {}",
                    self.strings.lang.git_error(error)
                )));
                self.jump_to_bottom();
                if applying {
                    self.spawn_dirty_refresh();
                }
            }
            Ok(loaded) => {
                self.input.clear();
                if loaded.switched {
                    self.workspace_changed();
                    self.awaiting_plan = false;
                    self.git.baseline = None;
                    self.git.commits.clear();
                }
                if let Some(status) = loaded.status {
                    self.git.generation += 1;
                    self.update_git(Some(status));
                }
                if let Some(names) = loaded.branches {
                    self.git.branches = names;
                }
                if let Some(ids) = loaded.commits {
                    self.git.commits = ids;
                }
                self.git.panel = Some(Panel::View(loaded.view));
            }
        }
    }

    pub(super) fn git_key(&mut self, key: KeyEvent) {
        if self.pending.is_some() && key.code != KeyCode::Esc {
            return;
        }
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q' | 'n')) {
            if !matches!(self.git.panel, Some(Panel::Loading { applying: true, .. })) {
                self.git.panel = None;
            }
            return;
        }
        let Some(Panel::View(view)) = &mut self.git.panel else {
            return;
        };
        match key.code {
            KeyCode::Up => view.scroll = view.scroll.saturating_sub(1),
            KeyCode::Down => view.scroll = (view.scroll + 1).min(view.max),
            KeyCode::Home => view.scroll = 0,
            KeyCode::End => view.scroll = view.max,
            KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(view.page),
            KeyCode::PageDown => view.scroll = (view.scroll + view.page).min(view.max),
            KeyCode::Char('y')
                if key.modifiers == KeyModifiers::NONE
                    && !self.agent_running
                    && !self.plan_mode
                    && self.pending.is_none() =>
            {
                let Some(plan) = view.plan.take() else { return };
                let root = self.workdir.clone();
                let lang = self.strings.lang;
                let switched = plan.action() == BranchAction::Switch;
                let name = plan.target().to_owned();
                let job = tokio::task::spawn_blocking(move || {
                    plan.apply()?;
                    let mut page = read(&root, Query::Branches, None, None, lang)?;
                    let words = lang.git();
                    let notice = if switched {
                        format!("{}  {name}\n{}", words.updated, words.reload)
                    } else {
                        format!("{}  {name}", words.created)
                    };
                    page.view.body = format!("{notice}\n\n{}", page.view.body);
                    page.switched = switched;
                    Ok(page)
                });
                self.git.panel = Some(Panel::Loading {
                    applying: true,
                    job,
                });
            }
            KeyCode::Char('r') if !view.confirming() => {
                let q = view.query.clone();
                self.load_git(q);
            }
            KeyCode::Left | KeyCode::Right => {
                if let Some(q) = view.query.adjacent(key.code == KeyCode::Right) {
                    self.load_git(q);
                }
            }
            _ => {}
        }
    }

    fn update_git(&mut self, status: Option<Status>) {
        self.git_branch = status.as_ref().and_then(Status::label);
        self.git_dirty = status.as_ref().map(|s| s.changes.len());
        if let Some(snapshot) = status {
            self.git.baseline.get_or_insert_with(|| {
                Arc::new(snapshot.changes.iter().map(|c| c.path.clone()).collect())
            });
            self.git.paths = snapshot
                .changes
                .into_iter()
                .filter_map(|e| e.path.to_str().map(String::from))
                .filter(|p| !p.chars().any(char::is_control))
                .collect();
        } else {
            self.git.paths.clear();
        }
    }

    pub(super) fn spawn_dirty_refresh(&mut self) {
        let Some(tx) = self.dirty_tx.clone() else {
            return;
        };
        self.git.generation += 1;
        let generation = self.git.generation;
        let root = self.workdir.clone();
        tokio::task::spawn_blocking(move || {
            let repo = Repository::open(&root).ok();
            let status = repo.as_ref().and_then(|r| r.status().ok());
            let names = repo
                .and_then(|r| r.branches().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            let _ = tx.send((generation, status, names));
        });
    }

    pub(super) fn refreshed(&mut self, (generation, status, names): Refresh) {
        if generation == self.git.generation {
            self.update_git(status);
            self.git.branches = names;
        }
    }
}
pub(super) type Refresh = (u64, Option<Status>, Vec<String>);
