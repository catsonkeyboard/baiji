//! The local index is queried on a worker. Only a normal reference preview
//! can submit selected task snippets. Index commands never enter chat history.
use super::*;
use crate::i18n::knowledge::Word;
use baiji_app::{
    knowledge::{self, Action, Anchor, Report, Request},
    references::{self, Selection},
};
use std::{collections::BTreeSet, path::PathBuf};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) struct Panel {
    pub report: Option<Report>,
    pub input: InputBuffer,
    pub editing: Option<Action>,
    pub selected: usize,
    pub marked: BTreeSet<usize>,
    pub scroll: usize,
    pub max: usize,
    pub page: usize,
    pub notice: Option<Word>,
    pub request: Request,
    root: PathBuf,
    home: PathBuf,
    selection: Selection,
    cancel: CancellationToken,
    worker: Option<JoinHandle<anyhow::Result<Report>>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(job) = self.worker.take() {
            job.abort();
        }
    }
}
impl Panel {
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    fn run(&mut self, mut req: Request) {
        if req.scopes.is_empty() {
            req.scopes.clone_from(&self.request.scopes);
        }
        let (root, home, selection) =
            (self.root.clone(), self.home.clone(), self.selection.clone());
        let cancel = self.cancel.clone();
        self.request = req.clone();
        self.worker = Some(tokio::task::spawn_blocking(move || {
            knowledge::query(&root, &home, &selection, &req, &cancel)
        }));
        self.scroll = 0;
        self.selected = 0;
        self.marked.clear();
        self.notice = None;
        self.editing = None;
        self.report = None;
    }
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(job) = &mut p.worker else {
            return std::future::pending().await;
        };
        let result = job.await;
        p.worker = None;
        match result {
            Ok(Ok(report)) => {
                if report.action == Action::Task {
                    p.marked.extend(0..report.hits.len());
                }
                p.report = Some(report);
            }
            _ => p.notice = Some(Word::Failure),
        }
    }
    pub fn current(&self) -> Option<&Anchor> {
        self.report
            .as_ref()?
            .hits
            .get(self.selected)
            .map(|h| &h.anchor)
    }
    fn anchors(&self) -> Vec<Anchor> {
        let Some(r) = self.report.as_ref() else {
            return Vec::new();
        };
        if self.marked.is_empty() && self.request.action != Action::Task {
            return self.current().cloned().into_iter().collect();
        }
        self.marked
            .iter()
            .filter_map(|&i| r.hits.get(i))
            .map(|h| h.anchor.clone())
            .collect()
    }
    pub fn paste(&mut self, text: &str) {
        if self.editing.is_some() && self.input.text().len() + text.len() <= 8192 {
            self.input.insert_str(&sanitize_paste(text));
        }
    }
    fn edit(&mut self, action: Action) {
        self.editing = Some(action);
        self.input.clear();
    }
    fn key(&mut self, key: KeyEvent) {
        self.notice = None;
        if let Some(action) = self.editing {
            match key.code {
                KeyCode::Esc => self.editing = None,
                KeyCode::Enter => match Request::new(action, self.input.text()) {
                    Ok(request) => self.run(request),
                    Err(_) => self.notice = Some(Word::Usage),
                },
                _ => {
                    App::edit_key(&mut self.input, key);
                }
            }
            return;
        }
        let count = self.report.as_ref().map_or(0, |r| r.hits.len());
        let previous = self.selected;
        match key.code {
            KeyCode::Char('b') => self.run(Request::new(Action::Build, "").unwrap()),
            KeyCode::Char('R') => self.run(Request::new(Action::Rebuild, "").unwrap()),
            KeyCode::Char('o') => self.run(Request::new(Action::Overview, "").unwrap()),
            KeyCode::F(5) => self.run(self.request.clone()),
            KeyCode::Char('/') => self.edit(Action::Search),
            KeyCode::Char('t') => self.edit(Action::Task),
            KeyCode::Char('r' | 'f' | 'i') => {
                let action = match key.code {
                    KeyCode::Char('r') => Action::Related,
                    KeyCode::Char('i') => Action::Impact,
                    _ => Action::Flow,
                };
                if let Some(anchor) = self.current() {
                    let target = if anchor.symbol.is_empty() {
                        anchor.path.clone()
                    } else {
                        format!("{}#L{}", anchor.path, anchor.start)
                    };
                    if let Ok(req) = Request::new(action, &target) {
                        self.run(req)
                    }
                } else {
                    self.edit(action)
                }
            }
            KeyCode::Char(' ') if count > 0 => {
                if !self.marked.remove(&self.selected) {
                    if self.marked.len() >= references::MAX_ITEMS {
                        self.notice = Some(Word::Limit);
                    } else {
                        self.marked.insert(self.selected);
                    }
                }
            }
            KeyCode::Char('a') => {
                if self.marked.is_empty() {
                    self.marked.extend(0..count.min(references::MAX_ITEMS));
                } else {
                    self.marked.clear();
                }
            }
            KeyCode::Down if count > 0 => self.selected = (self.selected + 1).min(count - 1),
            KeyCode::Up if count > 0 => self.selected = self.selected.saturating_sub(1),
            KeyCode::Home => {
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::End => {
                self.selected = count.saturating_sub(1);
                self.scroll = self.max;
            }
            KeyCode::PageDown => self.scroll = (self.scroll + self.page).min(self.max),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page),
            KeyCode::Down => self.scroll = (self.scroll + 1).min(self.max),
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            _ => {}
        }
        if previous != self.selected {
            self.scroll = 0;
        }
    }
}

impl App {
    fn start_index(&mut self, request: Request) {
        if self.agent_running
            || self.lifecycle.pending.is_some()
            || self.verification.running
            || !self.images.batch.is_empty()
        {
            self.lines.push(ChatLine::System(
                self.strings.lang.index_word(Word::Busy).into(),
            ));
            return;
        }
        let mut panel = Panel {
            report: None,
            editing: None,
            input: InputBuffer::new(),
            selected: 0,
            marked: BTreeSet::new(),
            scroll: 0,
            page: 1,
            max: 0,
            notice: None,
            request: request.clone(),
            root: self.workdir.clone(),
            home: self
                .config_path
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_owned(),
            selection: self.selection.clone(),
            cancel: CancellationToken::new(),
            worker: None,
        };
        panel.run(request);
        self.knowledge = Some(panel);
    }
    pub(super) fn open_index(&mut self, args: &str) {
        self.input.clear();
        match Request::parse(if args.is_empty() { "overview" } else { args }) {
            Ok(request) => self.start_index(request),
            Err(_) => self.lines.push(ChatLine::System(
                self.strings.lang.index_word(Word::Usage).into(),
            )),
        }
    }
    pub(super) fn index_draft(&mut self) {
        let text = self.input.expanded();
        if text.trim().is_empty() {
            self.open_index("");
            return;
        }
        if split_slash(text.trim()).is_some() || references::split_images(&text).is_some() {
            self.lines.push(ChatLine::System(
                self.strings.lang.index_word(Word::Plain).into(),
            ));
            return;
        }
        match Request::new(Action::Task, &text) {
            Ok(r) => self.start_index(r),
            Err(_) => self.lines.push(ChatLine::System(
                self.strings.lang.index_word(Word::Usage).into(),
            )),
        }
    }
    pub(super) fn index_key(&mut self, key: KeyEvent) {
        let Some(mut p) = self.knowledge.take() else {
            return;
        };
        if p.editing.is_none() && key.code == KeyCode::Esc {
            return;
        }
        if !p.loading() {
            if p.editing.is_none() && key.code == KeyCode::Enter {
                let anchors = p.anchors();
                if anchors.is_empty() {
                    p.notice = Some(Word::Empty);
                } else if p.request.action == Action::Task {
                    let text = p.request.query.clone();
                    if split_slash(&text).is_some() || references::split_images(&text).is_some() {
                        p.notice = Some(Word::Plain);
                    } else {
                        let root = p.root.clone();
                        let selection = p.selection.clone();
                        let session = self.session.clone();
                        self.input.set(&text);
                        self.reference_panel = Some(super::references::Panel::Loading(
                            tokio::task::spawn_blocking(move || {
                                let refs =
                                    knowledge::suggested(&root, &selection, &text, &anchors)?;
                                Ok(super::references::Loaded::Review(
                                    text,
                                    refs,
                                    session.context_report(),
                                ))
                            }),
                        ));
                        return;
                    }
                } else if let Ok(items) = knowledge::selectors(&anchors) {
                    if !self.input.is_empty() {
                        self.input.insert_char(' ');
                    }
                    self.input.insert_str(&items.join(" "));
                    self.input.insert_char(' ');
                    return;
                } else {
                    p.notice = Some(Word::Failure);
                }
            } else {
                p.key(key);
            }
        }
        self.knowledge = Some(p);
    }
}
