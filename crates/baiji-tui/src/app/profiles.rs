//! Local model library. Only a confirmed request owns a network future.
//! Closing the panel drops the future and any unfinished secret editor.
use super::*;
use crate::i18n::profiles::Word;
use baiji_ai::{ModelInfo, ProviderErrorKind};
use baiji_app::profiles::{
    self, Change, Check, Draft, Error, FIELDS, Field, Filter, Library, Preview, Report, Request,
};
use std::collections::HashMap;

pub(crate) enum Mode {
    Browse,
    Search,
    Manual,
    Form(usize),
    Review(Box<Preview>),
    Consent(Box<Request>),
    Waiting,
}

pub(crate) struct Measurement {
    pub check: Check,
    pub model: Option<String>,
    pub ms: u128,
    pub error: Option<ProviderErrorKind>,
    pub count: usize,
}

pub(crate) struct Panel {
    pub library: Library,
    pub name: String,
    pub running: Option<String>,
    pub mode: Mode,
    pub input: InputBuffer,
    pub draft: Draft,
    pub query: String,
    pub filter: Filter,
    pub results: Vec<ModelInfo>,
    pub selected: usize,
    pub error: Option<Error>,
    pub notice: Option<Word>,
    pub measured: Option<Measurement>,
    discovered: HashMap<String, Vec<ModelInfo>>,
    pending: Option<futures::future::BoxFuture<'static, Report>>,
    checking: Option<String>,
}

impl Panel {
    fn new(library: Library, running: Option<String>) -> Self {
        let name = library.active().to_owned();
        let mut p = Self {
            library,
            name,
            running,
            mode: Mode::Browse,
            input: InputBuffer::new(),
            draft: Draft::default(),
            query: String::new(),
            filter: Filter::All,
            results: vec![],
            selected: 0,
            error: None,
            notice: None,
            measured: None,
            discovered: HashMap::new(),
            pending: None,
            checking: None,
        };
        p.search(None);
        p
    }

    pub fn current(&self) -> Option<&str> {
        self.results.get(self.selected).map(|m| m.id.as_str())
    }

    fn search(&mut self, focus: Option<&str>) {
        self.results.clear();
        self.selected = 0;
        match self.library.card(&self.name) {
            Ok(card) => {
                let running = if self.name == self.library.active() {
                    self.running.as_deref()
                } else {
                    None
                };
                self.results = profiles::models(
                    &card,
                    self.discovered.get(&self.name).map_or(&[], Vec::as_slice),
                    self.library.favorites(&self.name),
                    running,
                    &self.query,
                    self.filter,
                );
                self.selected = self
                    .results
                    .iter()
                    .position(|m| Some(m.id.as_str()) == focus)
                    .unwrap_or(0);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn choose(&mut self, name: String) {
        self.name = name;
        self.query.clear();
        self.filter = Filter::All;
        self.measured = None;
        self.search(None);
    }

    fn browse(&mut self) {
        self.mode = Mode::Browse;
        self.input.clear();
        self.draft = Draft::default();
        self.pending = None;
        self.checking = None;
    }

    fn form(&mut self, i: usize) {
        self.mode = Mode::Form(i);
        let field = FIELDS[i];
        if field == Field::Key {
            self.draft.set(field, "");
        }
        self.input.set(self.draft.value(field));
    }

    fn begin(&mut self, edit: bool) -> Result<(), Error> {
        self.draft = self.library.draft(edit.then_some(&self.name))?;
        self.form(0);
        Ok(())
    }

    fn review(&mut self, preview: Preview) {
        self.input.clear();
        self.mode = Mode::Review(Box::new(preview));
    }

    fn changed(&mut self) {
        self.error = None;
        match self.mode {
            Mode::Search => {
                self.query = self.input.text().to_owned();
                self.search(None);
            }
            Mode::Form(i) => self.draft.set(FIELDS[i], self.input.text()),
            _ => {}
        }
    }

    pub fn paste(&mut self, text: &str) {
        if !matches!(self.mode, Mode::Manual | Mode::Search | Mode::Form(_)) {
            return;
        }
        let s = text.trim_end_matches(['\n', '\r']);
        if s.chars().any(char::is_control) || s.len() + self.input.text().len() > 4096 {
            self.error = Some(Error::Invalid);
            return;
        }
        self.input.insert_str(s);
        self.changed();
    }

    fn edit(&mut self, key: KeyEvent) -> Result<(), Error> {
        match key.code {
            KeyCode::Esc => {
                if matches!(self.mode, Mode::Search) {
                    self.query.clear();
                    self.search(None);
                }
                self.browse();
            }
            KeyCode::BackTab if let Mode::Form(i) = self.mode => {
                if i <= Field::Key as usize + 1 {
                    self.draft.set(Field::Key, "");
                }
                self.form(i.saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Down if let Mode::Form(i) = self.mode => {
                let choices = self.draft.choices(FIELDS[i]);
                let n = choices.len();
                if n > 0 {
                    let index = choices
                        .iter()
                        .position(|s| *s == self.input.text())
                        .unwrap_or_default();
                    self.input.set(
                        choices[(index + if key.code == KeyCode::Down { 1 } else { n - 1 }) % n],
                    );
                    self.changed();
                }
            }
            KeyCode::Enter => match self.mode {
                Mode::Search => self.browse(),
                Mode::Manual => {
                    let preview = self
                        .library
                        .select(&self.name, Some(self.input.text().trim()))?;
                    self.review(preview);
                }
                Mode::Form(i) => {
                    self.library.validate(&self.draft, FIELDS[i])?;
                    if i + 1 < FIELDS.len() {
                        self.form(i + 1);
                    } else {
                        let prepared = self.library.prepare(&self.draft)?;
                        self.review(prepared);
                    }
                }
                _ => {}
            },
            _ => {
                if matches!(key.code, KeyCode::Char(_))
                    && key.modifiers.is_empty()
                    && self.input.text().len() >= 4096
                {
                    return Err(Error::Limit);
                }
                if App::edit_key(&mut self.input, key) {
                    self.changed();
                }
            }
        }
        Ok(())
    }

    fn navigate(&mut self, key: KeyEvent) -> Result<(), Error> {
        let last = self.results.len().saturating_sub(1);
        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left => {
                let names = self.library.names();
                let pos = names
                    .iter()
                    .position(|n| *n == self.name)
                    .unwrap_or_default();
                let offset = if matches!(key.code, KeyCode::Left | KeyCode::BackTab) {
                    names.len() - 1
                } else {
                    1
                };
                self.choose(names[(pos + offset) % names.len()].clone());
            }
            KeyCode::Down => self.selected = (self.selected + 1).min(last),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::PageDown => self.selected = (self.selected + 8).min(last),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.input.set(&self.query);
            }
            KeyCode::Char('s') => {
                self.filter = self.filter.next();
                self.search(None);
            }
            KeyCode::Char('m') => self.mode = Mode::Manual,
            KeyCode::Char('n' | 'e') => self.begin(key.code == KeyCode::Char('e'))?,
            KeyCode::Enter => self.review(
                self.library
                    .select(&self.name, Some(self.current().ok_or(Error::Model)?))?,
            ),
            KeyCode::Char('f') => self.review(
                self.library
                    .favorite(&self.name, self.current().ok_or(Error::Model)?)?,
            ),
            KeyCode::Char('x') => self.review(self.library.remove(&self.name)?),
            KeyCode::Char('r' | 't') => {
                let (check, model) = if key.code == KeyCode::Char('r') {
                    (Check::List, None)
                } else {
                    (Check::Inference, Some(self.current().ok_or(Error::Model)?))
                };
                self.mode =
                    Mode::Consent(Box::new(self.library.request(&self.name, model, check)?));
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(request) = p.pending.as_mut() else {
            return std::future::pending().await;
        };
        let report = request.await;
        let focus = p.current().map(str::to_owned);
        let model = p.checking.take();
        p.browse();
        let mut measurement = Measurement {
            check: report.check,
            model,
            ms: report.elapsed.as_millis(),
            error: None,
            count: 0,
        };
        match report.result {
            Ok(list) if report.check == Check::List => {
                measurement.count = list.len();
                p.discovered.insert(p.name.clone(), list);
                p.search(focus.as_deref());
            }
            Ok(_) => {}
            Err(error) => measurement.error = Some(error),
        }
        p.measured = Some(measurement);
    }
}

impl App {
    fn profiles_busy(&self) -> bool {
        self.agent_running || self.verification.running || self.lifecycle.pending.is_some()
    }

    pub(super) fn open_profiles(&mut self, args: &str) {
        self.input.clear();
        let lang = self.strings.lang;
        if self.profiles_busy() {
            self.lines
                .push(ChatLine::System(lang.profile_error(Error::Busy).into()));
            return;
        }
        let library = match Library::open(&self.config_path, &self.workdir) {
            Ok(lib) => lib,
            Err(e) => {
                self.lines
                    .push(ChatLine::System(lang.profile_error(e).into()));
                return;
            }
        };
        let mut p = Panel::new(library, self.settings.model.clone());
        let parts: Vec<_> = args.split_whitespace().collect();
        let result = match parts.as_slice() {
            [] => Ok(()),
            ["add"] => p.begin(false),
            ["show", name] if p.library.names().iter().any(|n| n == name) => {
                p.choose(name.to_string());
                Ok(())
            }
            ["use", name, ..] if parts.len() <= 3 => p
                .library
                .select(name, parts.get(2).copied())
                .map(|preview| {
                    p.choose(name.to_string());
                    p.review(preview);
                }),
            _ => {
                self.lines
                    .push(ChatLine::System(lang.profile(Word::Usage).into()));
                return;
            }
        };
        if let Err(e) = result {
            p.error = Some(e);
        }
        self.profiles = Some(p);
    }

    fn publish_profile(&mut self, p: &mut Panel, preview: Preview) -> Result<(), Error> {
        if self.profiles_busy() {
            return Err(Error::Busy);
        }
        let change = preview.change;
        let applies = preview.applies;
        let name = preview.card.name.clone();
        let focus = preview.card.model.clone();
        let found = p.discovered.get(&name).map_or(&[][..], Vec::as_slice);
        self.session
            .save_profile(&mut p.library, preview, &mut self.settings, found)?;
        if applies {
            p.running = self.settings.model.clone();
            self.status_hint = settings::status_hint(&self.settings);
            self.context_budget = self.session.context_budget() as u64;
            self.context_tokens = 0;
        }
        if matches!(change, Change::Edit | Change::Remove) {
            p.discovered.clear();
        }
        if matches!(change, Change::Favorite | Change::Unfavorite) {
            p.search(focus.as_deref());
        } else {
            p.choose(if change == Change::Remove {
                p.library.active().into()
            } else {
                name
            });
            p.search(focus.as_deref());
        }
        p.notice = Some(if applies {
            Word::Activated
        } else {
            Word::Saved
        });
        Ok(())
    }

    pub(super) fn profiles_key(&mut self, key: KeyEvent) {
        let Some(mut p) = self.profiles.take() else {
            return;
        };
        p.error = None;
        p.notice = None;
        let result = match p.mode {
            Mode::Search | Mode::Manual | Mode::Form(_) => p.edit(key),
            Mode::Review(_) | Mode::Consent(_) => {
                if key.code == KeyCode::Char('y')
                    && key.modifiers.is_empty()
                    && key.kind == KeyEventKind::Press
                {
                    let mode = std::mem::replace(&mut p.mode, Mode::Browse);
                    p.browse();
                    match mode {
                        Mode::Review(preview) => self.publish_profile(&mut p, *preview),
                        Mode::Consent(request) => p.library.unchanged().map(|()| {
                            p.checking = request.card.model.clone();
                            p.mode = Mode::Waiting;
                            p.measured = None;
                            p.pending = Some(Box::pin(request.execute()));
                        }),
                        _ => unreachable!(),
                    }
                } else {
                    if matches!(key.code, KeyCode::Esc | KeyCode::Char('n')) {
                        p.browse();
                    }
                    Ok(())
                }
            }
            Mode::Waiting => {
                if key.code == KeyCode::Esc {
                    p.browse();
                    p.notice = Some(Word::Cancelled);
                }
                Ok(())
            }
            Mode::Browse if key.code == KeyCode::Esc => {
                if p.query.is_empty() && p.filter == Filter::All {
                    return;
                }
                p.query.clear();
                p.filter = Filter::All;
                p.search(None);
                Ok(())
            }
            Mode::Browse if key.code == KeyCode::F(5) => {
                self.open_profiles("");
                return;
            }
            Mode::Browse => p.navigate(key),
        };
        if let Err(e) = result {
            p.error = Some(e);
        }
        self.profiles = Some(p);
    }
}
