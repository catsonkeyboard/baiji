//! Project selection is local. Construct an independent session and UI first,
//! then swap the entire App on the existing terminal event loop.
use super::*;
use crate::i18n::{Lang, projects::Word};
use baiji_app::{
    AgentService, JobState,
    projects::{self, Edit, Error, Opened, Start, Store, Target},
};
use std::path::{Path, PathBuf};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(super) struct Ready {
    opened: Opened,
    rx: UnboundedReceiver<ConfirmDialog>,
    target: Target,
}
pub(super) type Result = std::result::Result<Box<Ready>, Error>;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Current,
    Recent,
    Extra,
    Global,
}
pub(crate) struct Row {
    pub path: PathBuf,
    pub pinned: bool,
    pub available: bool,
    pub kind: Kind,
}
pub(crate) enum Review {
    Switch(Target),
    List(Edit, PathBuf),
}
#[derive(Clone, Copy)]
pub(crate) enum Input {
    Filter,
    Open,
    Attach,
}
pub(crate) struct Panel {
    store: Store,
    pub root: PathBuf,
    pub extra: Vec<PathBuf>,
    global: Vec<PathBuf>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub notice: Option<Word>,
    pub review: Option<Review>,
    pub editing: Option<Input>,
    pub input: InputBuffer,
    pub scroll: usize,
    pub max: usize,
    cancel: CancellationToken,
    worker: Option<JoinHandle<Result>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}
impl Panel {
    fn refresh(&mut self) {
        let projects = self.store.list(&self.root).unwrap_or_else(|e| {
            self.notice = Some(Word::Error(e));
            vec![]
        });
        let mut rows = vec![Row {
            path: self.root.clone(),
            pinned: projects.iter().any(|p| p.current && p.pinned),
            kind: Kind::Current,
            available: true,
        }];
        rows.extend(self.extra.iter().map(|path| Row {
            path: path.clone(),
            kind: Kind::Extra,
            pinned: false,
            available: path.is_dir(),
        }));
        rows.extend(projects.into_iter().filter(|p| !p.current).map(|p| Row {
            path: p.path,
            pinned: p.pinned,
            available: p.available,
            kind: Kind::Recent,
        }));
        rows.extend(self.global.iter().map(|path| Row {
            path: path.clone(),
            kind: Kind::Global,
            pinned: false,
            available: path.is_dir(),
        }));
        self.rows = rows;
        self.selected = 0;
    }
    pub fn visible(&self) -> Vec<&Row> {
        let query = if matches!(self.editing, None | Some(Input::Filter)) {
            self.input.text().trim().to_lowercase()
        } else {
            String::new()
        };
        self.rows
            .iter()
            .filter(|r| {
                query.is_empty() || r.path.to_string_lossy().to_lowercase().contains(&query)
            })
            .collect()
    }
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    pub(super) async fn receive(active: &mut Option<Self>) -> Result {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(job) = &mut p.worker else {
            return std::future::pending().await;
        };
        let result = job.await;
        p.worker = None;
        result.unwrap_or(Err(Error::Prepare))
    }
    pub fn paste(&mut self, text: &str) {
        if self.editing.is_some()
            && !text.chars().any(char::is_control)
            && self.input.text().len() + text.len() <= 4096
        {
            self.input.insert_str(text);
            self.selected = 0;
        }
    }
    fn ask(&mut self, review: Review) {
        self.review = Some(review);
        self.scroll = 0;
        self.notice = None;
        self.editing = None;
    }
    fn edit(&mut self, action: Input) {
        self.editing = Some(action);
        self.input.clear();
        self.selected = 0;
    }
    fn select_path(&self, tail: &str) -> PathBuf {
        let tail = tail.trim();
        let path = tail
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(tail);
        self.root.join(path)
    }
    fn change(&mut self, app: &App, what: &str, requested: &Path) -> std::result::Result<(), Word> {
        let mut extra = self.extra.clone();
        let (root, start) = match what {
            "add-dir" => {
                let dir = projects::directory(&self.root, requested).map_err(Word::Error)?;
                if self.global.contains(&dir) || self.root == dir || extra.contains(&dir) {
                    return Err(Word::Error(Error::Duplicate));
                }
                if extra.len() >= projects::MAX_EXTRA {
                    return Err(Word::Error(Error::RootLimit));
                }
                extra.push(dir);
                (self.root.clone(), Start::Resume(app.session_id.clone()))
            }
            "remove-dir" => {
                let index = extra
                    .iter()
                    .position(|p| {
                        p == requested || requested.canonicalize().as_ref().is_ok_and(|d| d == p)
                    })
                    .ok_or(Word::Invalid)?;
                extra.remove(index);
                (self.root.clone(), Start::Resume(app.session_id.clone()))
            }
            "open" | "new" => {
                let dir = projects::directory(&self.root, requested).map_err(Word::Error)?;
                if dir == self.root && what == "open" {
                    return Err(Word::Unchanged);
                }
                if dir != self.root {
                    extra.clear();
                }
                (
                    dir,
                    if what == "new" {
                        Start::New
                    } else {
                        Start::Latest
                    },
                )
            }
            "pin" | "unpin" | "forget" => {
                let path = if self.rows.iter().any(|p| p.path == requested) {
                    requested.to_owned()
                } else {
                    projects::directory(&self.root, requested).map_err(Word::Error)?
                };
                let op = if what == "forget" {
                    Edit::Forget
                } else {
                    Edit::Pin(what == "pin")
                };
                self.ask(Review::List(op, path));
                return Ok(());
            }
            _ => return Err(Word::Usage),
        };
        app.can_switch()?;
        let target = Target::review(root, extra, start, app.plan_mode).map_err(Word::Error)?;
        self.ask(Review::Switch(target));
        Ok(())
    }
    fn confirm(&mut self, app: &App) {
        match self.review.take() {
            Some(Review::List(edit, path)) => {
                self.notice = Some(match self.store.edit(&path, edit) {
                    Ok(()) => Word::Saved,
                    Err(e) => Word::Error(e),
                });
                self.refresh();
            }
            Some(Review::Switch(target)) => {
                if let Err(w) = app.can_switch() {
                    self.notice = Some(w);
                    return;
                }
                let Some(service) = app.project_service.clone() else {
                    self.notice = Some(Word::NotSupported);
                    return;
                };
                let cancel = self.cancel.clone();
                self.worker = Some(tokio::spawn(async move {
                    let (tx, rx) = mpsc::unbounded_channel();
                    let approver = Arc::new(crate::InteractiveApprover::new(tx));
                    let opened = service.open_project(&target, approver, &cancel).await?;
                    Ok(Box::new(Ready { opened, rx, target }))
                }));
            }
            None => {}
        }
    }
    fn input_key(&mut self, app: &App, mode: Input, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.editing = None;
                self.input.clear();
            }
            KeyCode::Enter => match mode {
                Input::Filter => self.editing = None,
                Input::Open | Input::Attach => {
                    let path = self.select_path(self.input.text());
                    if self.input.text().trim().is_empty() {
                        self.notice = Some(Word::Usage);
                        return;
                    }
                    let command = if matches!(mode, Input::Open) {
                        "open"
                    } else {
                        "add-dir"
                    };
                    match self.change(app, command, &path) {
                        Ok(()) => self.input.clear(),
                        Err(w) => self.notice = Some(w),
                    }
                }
            },
            _ if self.input.text().len() < 4096 || !matches!(key.code, KeyCode::Char(_)) => {
                App::edit_key(&mut self.input, key);
            }
            _ => {}
        }
        self.selected = 0;
    }
    fn key(&mut self, app: &App, key: KeyEvent) -> bool {
        if self.loading() {
            return key.code == KeyCode::Esc;
        }
        self.notice = None;
        if self.review.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') => self.review = None,
                KeyCode::Char('y')
                    if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
                {
                    self.confirm(app)
                }
                KeyCode::PageDown | KeyCode::Down => self.scroll = (self.scroll + 1).min(self.max),
                KeyCode::PageUp | KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                _ => {}
            }
            return false;
        }
        if let Some(mode) = self.editing {
            self.input_key(app, mode, key);
            return false;
        }
        let rows = self.visible();
        let end = rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc if !self.input.is_empty() => {
                self.input.clear();
                self.selected = 0;
            }
            KeyCode::Esc | KeyCode::F(8) | KeyCode::Char('q') => return true,
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(end),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => self.selected = (self.selected + 8).min(end),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = end,
            KeyCode::F(5) => self.refresh(),
            KeyCode::Char('/') => self.edit(Input::Filter),
            KeyCode::Char('o') => self.edit(Input::Open),
            KeyCode::Char('a') => self.edit(Input::Attach),
            KeyCode::Enter | KeyCode::Char('n' | 'p' | 'f' | 'd') => {
                let Some(row) = rows.get(self.selected) else {
                    return false;
                };
                let action = match key.code {
                    KeyCode::Enter => "open",
                    KeyCode::Char('n') => "new",
                    KeyCode::Char('p') => {
                        if row.pinned {
                            "unpin"
                        } else {
                            "pin"
                        }
                    }
                    KeyCode::Char('f') if matches!(row.kind, Kind::Current | Kind::Recent) => {
                        "forget"
                    }
                    KeyCode::Char('d') if row.kind == Kind::Extra => "remove-dir",
                    _ => {
                        self.notice = Some(Word::Invalid);
                        return false;
                    }
                };
                if !row.available && matches!(action, "open" | "new" | "pin") {
                    self.notice = Some(Word::Missing);
                    return false;
                }
                let path = row.path.clone();
                if let Err(word) = self.change(app, action, &path) {
                    self.notice = Some(word)
                }
            }
            _ => {}
        }
        false
    }
}

impl App {
    pub(crate) fn for_workspace(
        service: Arc<AgentService>,
        opened: Opened,
        rx: Option<UnboundedReceiver<ConfirmDialog>>,
    ) -> Self {
        let Opened { config, prepared } = opened;
        let lang = config
            .ui
            .as_ref()
            .and_then(|u| Lang::parse(&u.language))
            .unwrap_or_default();
        let theme = Theme::parse(config.ui.as_ref().map_or("dark", |u| u.theme.as_str()));
        let auto = AutoContinueConfig {
            enabled: config.policy.auto_continue,
            max_turns: config.policy.auto_continue_max_turns,
        };
        let mut app = App::new(
            prepared.session,
            theme,
            rx,
            service.home().join("config.json"),
            prepared.settings,
            config.startup_summary(),
            auto,
            Some(prepared.jobs),
            lang,
        );
        app.apply_ui(config.ui.unwrap_or_default());
        app.set_prompt_history(PromptHistory::load(projects::history_path(
            service.home(),
            &app.workdir,
        )));
        app.project_service = Some(service);
        app
    }
    pub(crate) async fn shutdown_workspace(&mut self) {
        if let Some(lsp) = self.session.lsp() {
            lsp.shutdown().await;
        }
    }
    fn can_switch(&self) -> std::result::Result<(), Word> {
        if self.agent_running
            || self.verification.running
            || self.lifecycle.pending.is_some()
            || self.pending.is_some()
            || self.awaiting_plan
        {
            return Err(Word::Busy);
        }
        if !self.input.is_empty() || !self.images.batch.is_empty() {
            return Err(Word::Draft);
        }
        if self.jobs.as_ref().is_some_and(|jobs| {
            jobs.snapshot()
                .iter()
                .any(|(_, _, _, s)| *s == JobState::Running)
        }) {
            return Err(Word::Jobs);
        }
        Ok(())
    }
    pub(super) fn open_projects(&mut self, args: &str) {
        let Some(service) = self.project_service.as_ref() else {
            self.lines.push(ChatLine::System(
                self.strings.lang.projects(Word::NotSupported).into(),
            ));
            return;
        };
        let access = self.session.project_access();
        let extra = access.map(|a| a.extra_roots.clone()).unwrap_or_default();
        let global = access
            .map(|a| {
                a.allowed_roots
                    .iter()
                    .skip(1)
                    .take(a.allowed_roots.len().saturating_sub(1 + extra.len()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut p = Panel {
            store: Store::new(service.home()),
            root: self.workdir.clone(),
            extra,
            global,
            rows: vec![],
            notice: None,
            selected: 0,
            review: None,
            editing: None,
            input: InputBuffer::new(),
            scroll: 0,
            max: 0,
            cancel: CancellationToken::new(),
            worker: None,
        };
        p.refresh();
        let (cmd, tail) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        match (cmd, tail.trim()) {
            ("" | "list", "") => {}
            ("open", "") => p.edit(Input::Open),
            ("add-dir", "") => p.edit(Input::Attach),
            ("new", "") => {
                if let Err(w) = p.change(self, "new", &self.workdir) {
                    p.notice = Some(w)
                }
            }
            (_, "") => p.notice = Some(Word::Usage),
            (action, path) => {
                let requested = p.select_path(path);
                if let Err(w) = p.change(self, action, &requested) {
                    p.notice = Some(w)
                }
            }
        }
        self.projects = Some(p);
    }
    pub(super) fn project_key(&mut self, key: KeyEvent) {
        if let Some(mut p) = self.projects.take()
            && !p.key(self, key)
        {
            self.projects = Some(p);
        }
    }
    pub(super) async fn apply_project(&mut self, result: Result) -> bool {
        let Some(service) = self.project_service.clone() else {
            return false;
        };
        let ready = match result.and_then(|ready| {
            ready.target.check()?;
            Ok(ready)
        }) {
            Ok(v) => v,
            Err(e) => {
                if let Some(p) = self.projects.as_mut() {
                    p.notice = Some(Word::Error(e));
                }
                return false;
            }
        };
        if let Err(w) = self.can_switch() {
            if let Some(p) = self.projects.as_mut() {
                p.notice = Some(w);
            }
            return false;
        }
        let Ready { opened, rx, target } = *ready;
        let mut next = Self::for_workspace(service.clone(), opened, Some(rx));
        next.load_workspace().await;
        if Store::new(service.home()).remember(&target.root).is_err() {
            next.lines.push(ChatLine::System(
                next.strings.lang.projects(Word::NotRecorded).into(),
            ));
        }
        self.shutdown_workspace().await;
        *self = next;
        true
    }
}
