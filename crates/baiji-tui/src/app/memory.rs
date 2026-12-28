//! Management drafts and review confirmations stay out of the conversation.
use super::*;
use baiji_app::memory::{
    Book, Choice, Edit, Entry, Error, Expiry, Filter, Kind, MAX_ENTRY_CHARS, Operation, Pending,
};

type Checked<T> = Result<T, Error>;
const KINDS: [Kind; 4] = [Kind::Fact, Kind::Decision, Kind::Preference, Kind::Gotcha];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Browse,
    Search,
    Text,
    Expiry,
    File(Operation),
    Review,
}

pub(crate) struct Draft {
    pub id: Option<String>,
    pub kind: Kind,
    pub local_only: bool,
    pub pinned: bool,
    pub text: String,
}

pub(crate) struct Panel {
    pub book: Book,
    pub mode: Mode,
    pub input: InputBuffer,
    pub query: String,
    pub kind: Option<Kind>,
    pub filter: Filter,
    pub hits: Vec<usize>,
    pub selected: usize,
    pub draft: Option<Draft>,
    pub pending: Option<Pending>,
    pub pos: usize,
    pub scroll: usize,
    pub max: usize,
    pub page: usize,
    pub error: Option<Error>,
    pub saved: Option<(Operation, usize)>,
    pub usage: bool,
}

impl Panel {
    fn new(book: Book) -> Self {
        let mut p = Self {
            book,
            mode: Mode::Browse,
            input: InputBuffer::new(),
            query: String::new(),
            kind: None,
            filter: Filter::All,
            hits: vec![],
            selected: 0,
            draft: None,
            pending: None,
            pos: 0,
            scroll: 0,
            max: 0,
            page: 1,
            error: None,
            saved: None,
            usage: false,
        };
        p.find(None);
        p
    }
    fn find(&mut self, focus: Option<&str>) {
        self.hits = self.book.find(&self.query, self.kind, self.filter);
        self.selected = self
            .hits
            .iter()
            .position(|&i| Some(self.book.entries()[i].id.as_str()) == focus)
            .unwrap_or_default();
        self.scroll = 0;
    }
    pub fn current(&self) -> Option<&Entry> {
        self.hits
            .get(self.selected)
            .map(|&i| &self.book.entries()[i])
    }
    fn current_id(&self) -> Checked<String> {
        self.current().map(|e| e.id.clone()).ok_or(Error::NotFound)
    }
    fn reset_filter(&mut self) {
        self.query.clear();
        self.kind = None;
        self.filter = Filter::All;
        self.find(None);
    }
    fn browse(&mut self) {
        self.mode = Mode::Browse;
        self.input.clear();
        self.draft = None;
        self.pending = None;
        self.pos = 0;
        self.scroll = 0;
    }
    fn review(&mut self, pending: Pending) {
        self.browse();
        self.mode = Mode::Review;
        self.pos = pending
            .review
            .changes()
            .iter()
            .position(|c| c.choice() == Choice::Pending)
            .unwrap_or(0);
        self.pending = Some(pending);
    }
    fn edit(&mut self, id: Option<&str>, expiry: bool) -> Checked<()> {
        let e = id.map(|id| self.book.entry(id)).transpose()?;
        self.draft = Some(Draft {
            id: e.map(|e| e.id.clone()),
            text: e.map(|e| e.fact.clone()).unwrap_or_default(),
            local_only: e.is_some_and(|e| e.local_only),
            pinned: e.is_some_and(|e| e.pinned),
            kind: e.map(|e| e.kind).or(self.kind).unwrap_or(Kind::Fact),
        });
        if expiry {
            self.mode = Mode::Expiry;
            self.input.clear();
        } else {
            self.mode = Mode::Text;
            self.input.set(&self.draft.as_ref().unwrap().text);
        }
        self.scroll = 0;
        Ok(())
    }
    fn file(&mut self, op: Operation, name: &str, session: &SessionManager) -> Checked<()> {
        if name.is_empty() {
            self.mode = Mode::File(op);
            self.input.clear();
            self.scroll = 0;
            return Ok(());
        }
        let path = name
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(name);
        self.review(session.memory_transfer(&self.book, op, path)?);
        Ok(())
    }
    fn command(&mut self, args: &str, session: &SessionManager) -> Checked<()> {
        let (verb, tail) = args
            .split_once(char::is_whitespace)
            .map_or((args, ""), |(v, s)| (v, s.trim()));
        match verb {
            "" => {}
            "search" => {
                self.query = tail.into();
                self.find(None);
                if tail.is_empty() {
                    self.mode = Mode::Search;
                }
            }
            "add" => {
                let (word, rest) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
                self.kind = Kind::parse(word);
                self.edit(None, false)?;
                self.input.set(if self.kind.is_some() {
                    rest.trim()
                } else {
                    tail
                });
            }
            "list" => {
                if !tail.is_empty() {
                    let Some(kind) = Kind::parse(tail) else {
                        self.usage = true;
                        return Ok(());
                    };
                    self.kind = Some(kind);
                    self.find(None);
                }
            }
            "edit" => self.edit(Some(tail), false)?,
            "pin" | "private" | "delete" => {
                let op = match verb {
                    "pin" => Operation::Pin,
                    "delete" => Operation::Delete,
                    _ => Operation::Privacy,
                };
                self.review(self.book.action(tail, op)?.into());
            }
            "local" | "expired" | "pinned" if tail.is_empty() => {
                self.filter = match verb {
                    "local" => Filter::Local,
                    "expired" => Filter::Expired,
                    _ => Filter::Pinned,
                };
                self.find(None);
            }
            "merge" if tail.is_empty() => self.review(self.book.merge_duplicates()?.into()),
            "purge" if tail.is_empty() => self.review(self.book.purge()?.into()),
            "import" => self.file(Operation::Import, tail, session)?,
            "export" => self.file(Operation::Export, tail, session)?,
            _ => self.usage = true,
        }
        Ok(())
    }
    pub(super) fn paste(&mut self, text: &str) {
        if !matches!(
            self.mode,
            Mode::Text | Mode::Search | Mode::File(_) | Mode::Expiry
        ) {
            return;
        }
        if text.len() + self.input.text().len() > MAX_ENTRY_CHARS * 4 {
            self.error = Some(Error::Invalid);
            return;
        }
        self.input
            .insert_str(&sanitize_paste(text.trim_end_matches(['\n', '\r'])).replace('\n', " "));
        self.changed();
    }
    fn changed(&mut self) {
        self.error = None;
        if self.mode == Mode::Search {
            self.query = self.input.text().to_owned();
            self.find(None);
        }
        if self.mode == Mode::Text && self.input.text().chars().count() > MAX_ENTRY_CHARS {
            self.error = Some(Error::Invalid);
        }
    }
    fn edit_key(&mut self, key: KeyEvent, session: &SessionManager) -> Checked<()> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                if self.mode == Mode::Search {
                    self.query.clear();
                    self.find(None);
                }
                self.browse();
            }
            KeyCode::Tab if let Some(d) = self.draft.as_mut() => {
                let i = KINDS.iter().position(|k| *k == d.kind).unwrap_or(0);
                d.kind = KINDS[(i + 1) % KINDS.len()];
            }
            KeyCode::BackTab if self.mode == Mode::Expiry => {
                self.mode = Mode::Text;
                self.input.set(&self.draft.as_ref().unwrap().text);
            }
            KeyCode::Char('l') if ctrl && let Some(d) = self.draft.as_mut() => {
                d.local_only = !d.local_only
            }
            KeyCode::Char('p') if ctrl && let Some(d) = self.draft.as_mut() => d.pinned = !d.pinned,
            KeyCode::Enter => match self.mode {
                Mode::Search => self.browse(),
                Mode::Text => {
                    let text = self.input.text().trim();
                    if text.is_empty() || text.chars().count() > MAX_ENTRY_CHARS {
                        return Err(Error::Invalid);
                    }
                    self.draft.as_mut().unwrap().text = text.to_owned();
                    self.input.clear();
                    self.mode = Mode::Expiry;
                }
                Mode::Expiry => {
                    let d = self.draft.as_ref().unwrap();
                    let edit = Edit {
                        fact: d.text.clone(),
                        kind: d.kind,
                        expiry: Expiry::parse(self.input.text())?,
                        pinned: d.pinned,
                        local_only: d.local_only,
                    };
                    self.review(self.book.edit(d.id.as_deref(), edit)?.into());
                }
                Mode::File(op) => {
                    let name = self.input.text().trim().to_owned();
                    if name.is_empty() {
                        return Err(Error::Path);
                    }
                    self.file(op, &name, session)?;
                }
                _ => {}
            },
            _ => {
                if self.input.text().len() >= MAX_ENTRY_CHARS * 4
                    && matches!(key.code, KeyCode::Char(_))
                    && !ctrl
                {
                    return Err(Error::Invalid);
                }
                if App::edit_key(&mut self.input, key) {
                    self.changed();
                }
            }
        }
        Ok(())
    }

    fn navigate(&mut self, key: KeyCode, session: &SessionManager) -> Checked<()> {
        match key {
            KeyCode::Tab | KeyCode::BackTab => {
                let n = KINDS.len() + 1;
                let i = KINDS
                    .iter()
                    .position(|k| Some(*k) == self.kind)
                    .map_or(0, |i| i + 1);
                self.kind = ((i + if key == KeyCode::Tab { 1 } else { n - 1 }) % n)
                    .checked_sub(1)
                    .map(|i| KINDS[i]);
                self.find(None);
            }
            KeyCode::Char('s') => {
                self.filter = self.filter.next();
                self.find(None);
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.input.set(&self.query);
            }
            KeyCode::Char('n') => self.edit(None, false)?,
            KeyCode::Enter | KeyCode::Char('e' | 't') => {
                self.edit(Some(&self.current_id()?), key == KeyCode::Char('t'))?
            }
            KeyCode::Char('d' | 'p' | 'l') => {
                let op = match key {
                    KeyCode::Char('d') => Operation::Delete,
                    KeyCode::Char('p') => Operation::Pin,
                    _ => Operation::Privacy,
                };
                self.review(self.book.action(&self.current_id()?, op)?.into());
            }
            KeyCode::Char('i') => self.file(Operation::Import, "", session)?,
            KeyCode::Char('o') => self.file(Operation::Export, "", session)?,
            KeyCode::Char('m') => self.review(self.book.merge_duplicates()?.into()),
            KeyCode::Char('x') => self.review(self.book.purge()?.into()),
            KeyCode::F(5) => {
                let focus = self.current_id().ok();
                self.book.refresh()?;
                self.find(focus.as_deref());
            }
            _ => {}
        }
        Ok(())
    }
    fn review_key(&mut self, key: KeyEvent, session: &SessionManager) -> Checked<()> {
        if !key.modifiers.is_empty() || key.kind != KeyEventKind::Press {
            return Ok(());
        }
        let pending = self.pending.as_mut().unwrap();
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => self.browse(),
            KeyCode::Char('k' | 'u' | 'm' | 'b') => {
                pending.review.choose(
                    self.pos,
                    match key.code {
                        KeyCode::Char('k') => Choice::Keep,
                        KeyCode::Char('u') => Choice::Replace,
                        KeyCode::Char('m') => Choice::Merge,
                        _ => Choice::Both,
                    },
                )?;
                self.scroll = 0;
            }
            KeyCode::Char('y') => {
                if let Some(index) = pending
                    .review
                    .changes()
                    .iter()
                    .position(|c| c.choice() == Choice::Pending)
                {
                    self.pos = index;
                    self.scroll = 0;
                    return Err(Error::Unresolved);
                }
                let op = pending.review.operation();
                let focus = pending
                    .review
                    .changes()
                    .get(self.pos)
                    .and_then(|c| c.after().or_else(|| c.before()))
                    .map(|e| e.id.clone());
                let result = session.confirm_memory(&mut self.book, pending);
                self.browse();
                let count = result?;
                if matches!(op, Operation::Add | Operation::Edit | Operation::Import) {
                    self.reset_filter();
                }
                self.find(focus.as_deref());
                self.saved = Some((op, count));
            }
            _ => {}
        }
        Ok(())
    }
    fn key(&mut self, key: KeyEvent, session: &SessionManager) -> Checked<bool> {
        self.saved = None;
        self.error = None;
        self.usage = false;
        if !matches!(self.mode, Mode::Browse | Mode::Review) {
            self.edit_key(key, session)?;
            return Ok(false);
        }
        if matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Left
                | KeyCode::Right
        ) {
            let (pos, len) = if let Some(p) = self.pending.as_ref() {
                (&mut self.pos, p.review.changes().len())
            } else {
                (&mut self.selected, self.hits.len())
            };
            *pos = match key.code {
                KeyCode::Up | KeyCode::Left => pos.saturating_sub(1),
                KeyCode::Down | KeyCode::Right => (*pos + 1).min(len.saturating_sub(1)),
                KeyCode::Home => 0,
                _ => len.saturating_sub(1),
            };
            self.scroll = 0;
        } else if key.code == KeyCode::PageUp {
            self.scroll = self.scroll.saturating_sub(self.page);
        } else if key.code == KeyCode::PageDown {
            self.scroll = (self.scroll + self.page).min(self.max);
        } else if self.mode == Mode::Review {
            self.review_key(key, session)?;
        } else if key.code == KeyCode::Esc {
            if self.query.is_empty() && self.kind.is_none() && self.filter == Filter::All {
                return Ok(true);
            }
            self.reset_filter();
        } else if key.modifiers.is_empty() || key.code == KeyCode::BackTab {
            self.navigate(key.code, session)?;
        }
        Ok(false)
    }
}

impl App {
    pub(super) fn open_memory(&mut self, args: &str) {
        self.input.clear();
        if self.agent_running || self.verification.running || self.lifecycle.pending.is_some() {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return;
        }
        let mut panel = match self.session.memory_book() {
            Ok(book) => Panel::new(book),
            Err(e) => {
                self.lines
                    .push(ChatLine::System(self.strings.lang.memory_error(e)));
                return;
            }
        };
        if let Err(e) = panel.command(args.trim(), &self.session) {
            panel.error = Some(e);
        }
        self.memory_panel = Some(panel);
    }
    pub(super) fn memory_key(&mut self, key: KeyEvent) {
        let Some(mut p) = self.memory_panel.take() else {
            return;
        };
        match p.key(key, &self.session) {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => p.error = Some(e),
        }
        self.memory_panel = Some(p);
    }
}
