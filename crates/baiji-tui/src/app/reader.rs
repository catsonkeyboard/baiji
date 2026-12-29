//! Local search and reading. Keep selection stable while the agent streams.
use super::*;
use crate::i18n::reader::Word;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use tokio::task::JoinHandle;

pub(crate) const TABS: [Word; 5] = [
    Word::Chat,
    Word::Tools,
    Word::Code,
    Word::Prompts,
    Word::Keys,
];
const MAX_TEXT: usize = 512 * 1024;
const MAX_SNAPSHOT: usize = 16 * 1024 * 1024;
const MAX_ITEMS: usize = 5000;

/// Apply both size bounds to the displayed bytes, including redaction
/// expansion. Look just beyond the cutoff to mask a key spanning it.
pub(super) fn bounded_preview(text: &str, secret: &str, limit: usize) -> (String, bool, bool) {
    const MASK: &str = "[REDACTED]";
    let end = text.floor_char_boundary(text.len().min(limit));
    let mut result = String::with_capacity(end);
    let mut cursor = 0;
    if !secret.is_empty() {
        let scan = text.floor_char_boundary(text.len().min(end.saturating_add(secret.len())));
        for (at, _) in text[..scan].match_indices(secret) {
            if at >= end {
                break;
            }
            let head = &text[cursor..at];
            if result.len() + head.len() + MASK.len() > limit {
                result.push_str(
                    &head[..head.floor_char_boundary((limit - result.len()).min(head.len()))],
                );
                return (result, true, true);
            }
            result.push_str(head);
            result.push_str(MASK);
            cursor = at + secret.len();
        }
    }
    let stop = text.floor_char_boundary(end.min(cursor + (limit - result.len())));
    if cursor < stop {
        result.push_str(&text[cursor..stop]);
    }
    (result, stop < text.len(), cursor != 0)
}

pub(crate) struct Item {
    pub id: Option<u64>,
    pub kind: Word,
    pub title: String,
    pub text: String,
    pub cut: bool,
    copyable: bool,
}
pub(crate) struct Row {
    pub number: usize,
    pub text: String,
    pub matched: bool,
    start: usize,
}
pub(crate) struct Panel {
    pub tab: Word,
    pub items: Vec<Item>,
    pub matches: Vec<usize>,
    pub selected: usize,
    pub query: InputBuffer,
    pub editing: bool,
    pub full: bool,
    pub notice: Option<Word>,
    pub confirm: bool,
    pub limited: bool,
    pub rows: Vec<Row>,
    pub scroll: usize,
    hit: Option<usize>,
    // One navigation stop per matching display row, with its first matching byte.
    hits: Vec<(usize, usize)>,
    anchor: Option<usize>,
    applied: String,
    matcher: Option<regex::Regex>,
    pub page: usize,
    pub list: Rect,
    pub detail: Rect,
    pub offset: usize,
    pub tabs: Vec<(Rect, Word)>,
    width: usize,
    bytes: usize,
    worker: Option<JoinHandle<Word>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(job) = self.worker.take() {
            job.abort();
        }
    }
}
impl Panel {
    fn new(app: &App, tab: Word, initial: &str, editing: bool) -> Self {
        Self::snapshot(app, tab, initial, editing, None)
    }
    fn snapshot(app: &App, tab: Word, initial: &str, editing: bool, anchor: Option<u64>) -> Self {
        let mut p = Self {
            tab,
            items: vec![],
            matches: vec![],
            selected: 0,
            query: InputBuffer::new(),
            editing,
            full: false,
            notice: None,
            confirm: false,
            limited: false,
            rows: vec![],
            scroll: 0,
            hit: None,
            hits: vec![],
            anchor: None,
            applied: String::new(),
            matcher: None,
            page: 1,
            list: Rect::default(),
            detail: Rect::default(),
            offset: 0,
            tabs: vec![],
            width: 0,
            bytes: 0,
            worker: None,
        };
        p.query
            .set(&initial[..initial.floor_char_boundary(initial.len().min(2048))]);
        let lang = app.strings.lang;
        let w = |word| lang.reader(word);
        let secret = &app.settings.api_key;
        match tab {
            Word::Prompts => {
                for s in app.history.entries().iter().rev() {
                    if !p.push(None, Word::Prompts, String::new(), s, false, secret) {
                        break;
                    }
                }
            }
            Word::Keys => {
                for &(name, _) in baiji_app::config::SHORTCUTS {
                    let binding = app.ui.binding(name).to_uppercase();
                    let text = format!(
                        "{}\n{binding}\n/ui shortcuts\n{{\"{name}\":\"{}\"}}",
                        lang.shortcut_name(name),
                        app.ui.binding(name)
                    );
                    p.push(
                        None,
                        Word::Keys,
                        format!("{binding:<9}  {name}"),
                        &text,
                        false,
                        secret,
                    );
                }
            }
            Word::Code => {
                'messages: for (i, line) in app.lines.iter().enumerate().rev() {
                    if let ChatLine::Assistant(text) = line {
                        for (n, block) in
                            crate::markdown::blocks(text).into_iter().enumerate().rev()
                        {
                            let title = format!(
                                "{} {} · {}",
                                w(Word::Code),
                                n + 1,
                                crate::markdown::sanitize(&block.language)
                            );
                            if !p.push(
                                Some(app.lines.group(i)),
                                Word::Code,
                                title,
                                &block.text,
                                !block.complete,
                                secret,
                            ) {
                                break 'messages;
                            }
                        }
                    }
                }
            }
            _ => {
                for (i, line) in app.lines.iter().enumerate().rev() {
                    if !app.lines.is_head(i) {
                        continue;
                    }
                    let id = app.lines.group(i);
                    if anchor.is_some_and(|target| target != id) {
                        continue;
                    }
                    let (kind, text) = match line {
                        ChatLine::User(s) => (Word::User, s),
                        ChatLine::Assistant(s) => (Word::Assistant, s),
                        ChatLine::System(s) => (Word::System, s),
                        ChatLine::Tool(s) | ChatLine::ToolCall { text: s, .. } => (Word::Tool, s),
                        ChatLine::Diff(_) => continue,
                    };
                    if tab == Word::Tools && kind != Word::Tool {
                        continue;
                    }
                    let mut title = w(kind).to_string();
                    let (body, cut) = if kind == Word::Tool {
                        title.push_str("  ");
                        title.push_str(text);
                        if let Some(detail) = app.lines.output(id) {
                            detail
                        } else {
                            let summary = app
                                .lines
                                .iter()
                                .enumerate()
                                .skip(i + 1)
                                .take_while(|(j, _)| app.lines.group(*j) == id)
                                .find_map(|(_, l)| match l {
                                    ChatLine::Tool(s) => Some(s.as_str()),
                                    _ => None,
                                });
                            if let Some(summary) = summary {
                                title.push_str(&format!(" · {}", w(Word::Missing)));
                                (summary, false)
                            } else {
                                (w(Word::NoResult), false)
                            }
                        }
                    } else {
                        (text.as_str(), false)
                    };
                    if !p.push(Some(id), kind, title, body, cut, secret) {
                        break;
                    }
                }
            }
        }
        p.matches.extend(0..p.items.len());
        p.filter();
        p
    }

    fn push(
        &mut self,
        id: Option<u64>,
        kind: Word,
        title: String,
        text: &str,
        cut: bool,
        secret: &str,
    ) -> bool {
        if self.items.len() >= MAX_ITEMS || self.bytes >= MAX_SNAPSHOT {
            self.limited = true;
            return false;
        }
        let (text, clipped, redacted) = bounded_preview(text, secret, MAX_TEXT);
        if self.bytes + text.len() > MAX_SNAPSHOT {
            self.limited = true;
            return false;
        }
        self.bytes += text.len();
        let cut = cut || clipped;
        let mut title = crate::markdown::sanitize(&title);
        if !secret.is_empty() && title.contains(secret) {
            title = title.replace(secret, "[REDACTED]");
        }
        self.items.push(Item {
            id,
            kind,
            title,
            text,
            cut,
            copyable: kind == Word::Code && !cut && !redacted,
        });
        true
    }

    pub fn current(&self) -> Option<&Item> {
        self.items.get(*self.matches.get(self.selected)?)
    }
    fn filter(&mut self) {
        let query = self.query.text().trim();
        // Cursor motion, accepting the filter, and trailing spaces leave the
        // result set and the user's position unchanged.
        if query == self.applied {
            return;
        }
        if !query.starts_with(&self.applied) {
            self.matches.clear();
            self.matches.extend(0..self.items.len());
        }
        self.matcher = (!query.is_empty()).then(|| {
            // Literal, Unicode-aware search. The input is bounded to 2 KiB.
            regex::RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
                .expect("bounded escaped reader query")
        });
        if let Some(pattern) = &self.matcher {
            self.matches.retain(|&i| {
                let item = &self.items[i];
                pattern.is_match(&item.title) || pattern.is_match(&item.text)
            });
        }
        self.applied = query.to_owned();
        self.select(0);
    }

    fn select(&mut self, pos: usize) {
        self.selected = pos.min(self.matches.len().saturating_sub(1));
        self.width = 0;
        self.scroll = 0;
        self.anchor = None;
        self.rows.clear();
        self.hits.clear();
        self.hit = None;
    }

    fn position(&self) -> Option<usize> {
        self.anchor
            .or_else(|| self.hit.map(|index| self.hits[index].1))
            .or_else(|| self.rows.get(self.scroll).map(|row| row.start))
    }

    fn refresh(&self, app: &App) -> Self {
        let mut next = Self::new(app, self.tab, self.query.text(), false);
        if let Some(current) = self.current()
            && let Some(pos) = next.matches.iter().position(|&i| {
                let item = &next.items[i];
                item.id == current.id
                    && match item.id {
                        Some(_) => self.tab != Word::Code || item.title == current.title,
                        None => item.text == current.text,
                    }
            })
        {
            next.select(pos);
            next.full = self.full;
            next.anchor = self.position();
        }
        next
    }

    pub fn layout(&mut self, width: usize, height: usize) {
        self.page = height.saturating_sub(1).max(1);
        let width = width.max(1);
        if self.width != width {
            let previous = self.position();
            let mut rows = Vec::new();
            let mut hits = Vec::new();
            let mut start = 0;
            if let Some(item) = self.current() {
                for (index, line) in item.text.split('\n').enumerate() {
                    let line = crate::markdown::sanitize(line);
                    let mut matches = self
                        .matcher
                        .iter()
                        .flat_map(|re| re.find_iter(&line))
                        .peekable();
                    let mut offset = 0;
                    for (i, text) in crate::markdown::wrap_clean(&line, width)
                        .into_iter()
                        .enumerate()
                    {
                        let end = offset + text.len();
                        let first = matches.next_if(|m| m.start() < end);
                        let matched = first.is_some();
                        if let Some(found) = first {
                            hits.push((rows.len(), start + found.start()));
                            while matches.next_if(|m| m.start() < end).is_some() {}
                        }
                        rows.push(Row {
                            number: if i == 0 { index + 1 } else { 0 },
                            start: start + offset,
                            text,
                            matched,
                        });
                        offset = end;
                    }
                    start += line.len() + 1;
                }
            }
            // A byte anchor in the displayed text survives resizing, toggling
            // full screen and inserting newer messages on F5.
            let row = previous.map(|at| rows.partition_point(|r| r.start <= at).saturating_sub(1));
            self.hit = match row {
                Some(n) => hits.binary_search_by_key(&n, |&(line, _)| line).ok(),
                None => (!hits.is_empty()).then_some(0),
            };
            self.scroll = row.or_else(|| hits.first().map(|h| h.0)).unwrap_or(0);
            self.anchor = None;
            self.rows = rows;
            self.hits = hits;
            self.width = width;
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(height));
    }

    pub(crate) fn match_position(&self) -> Option<(usize, usize)> {
        Some((self.hit? + 1, self.hits.len()))
    }

    fn next_match(&mut self, reverse: bool) {
        if self.hits.is_empty() {
            return;
        }
        let current = self.hit.map_or(self.scroll, |n| self.hits[n].0);
        let n = if reverse {
            self.hits
                .partition_point(|&(r, _)| r < current)
                .checked_sub(1)
                .unwrap_or(self.hits.len() - 1)
        } else {
            self.hits.partition_point(|&(r, _)| r <= current) % self.hits.len()
        };
        self.hit = Some(n);
        self.scroll = self.hits[n].0;
    }
    pub fn paste(&mut self, text: &str) {
        if self.editing && self.query.text().len() + text.len() <= 2048 {
            self.query
                .insert_str(&sanitize_paste(text).replace('\n', " "));
            self.filter();
        }
    }
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(job) = &mut p.worker else {
            return std::future::pending().await;
        };
        p.notice = Some(job.await.unwrap_or(Word::Unavailable));
        p.worker = None;
    }
    fn copy(&mut self, mode: &str) {
        use crate::clipboard;
        let Some(item) = self.current() else { return };
        if mode == "disabled" {
            self.notice = Some(Word::Disabled);
            return;
        }
        if !item.copyable || !clipboard::safe(&item.text, mode == "terminal") {
            self.notice = Some(Word::Unsafe);
            return;
        }
        if !self.confirm {
            self.confirm = true;
            return;
        }
        if mode == "terminal" {
            self.notice = Some(clipboard::terminal(&mut std::io::stdout(), &item.text));
        } else {
            self.worker = Some(tokio::spawn(clipboard::system(item.text.clone())));
        }
        self.confirm = false;
    }
    fn move_by(&mut self, step: isize, detail: bool) {
        if detail {
            self.hit = None;
            self.scroll = self
                .scroll
                .saturating_add_signed(step)
                .min(self.rows.len().saturating_sub(1));
        } else {
            self.select(self.selected.saturating_add_signed(step));
        }
    }
    pub(super) fn mouse(&mut self, event: MouseEvent) {
        if self.confirm || self.loading() || self.editing {
            return;
        }
        let (x, y) = (event.column, event.row);
        let inside = |a: Rect| x >= a.x && y >= a.y && x < a.right() && y < a.bottom();
        let detail = inside(self.detail);
        match event.kind {
            MouseEventKind::ScrollUp if detail || inside(self.list) => self.move_by(-3, detail),
            MouseEventKind::ScrollDown if detail || inside(self.list) => self.move_by(3, detail),
            MouseEventKind::Down(MouseButton::Left) if inside(self.list) => {
                self.select(self.offset + (y - self.list.y) as usize)
            }
            _ => {}
        }
    }
}

impl App {
    pub(crate) fn reader_view(&mut self) -> Option<(&mut Panel, &crate::ui::ChatHistory)> {
        Some((self.reader.as_mut()?, &self.lines))
    }
    pub(super) fn open_reader(&mut self, command: &str, args: &str) {
        let tab = match command {
            "prompts" => Word::Prompts,
            "copy" => Word::Code,
            "keys" => Word::Keys,
            _ => Word::Chat,
        };
        let editing = command == "search" || (command == "prompts" && args.is_empty());
        self.reader = Some(Panel::new(self, tab, args, editing));
    }
    pub(super) fn open_entry(&mut self, id: u64) {
        let mut p = Panel::snapshot(self, Word::Chat, "", false, Some(id));
        if let Some(index) = p.items.iter().position(|item| item.id == Some(id)) {
            p.select(index);
            p.full = true;
        }
        self.reader = Some(p);
    }
    pub(super) fn reader_mouse(&mut self, event: MouseEvent) {
        if let Some(p) = self.reader.as_mut() {
            if event.kind == MouseEventKind::Down(MouseButton::Left)
                && !p.confirm
                && !p.loading()
                && !p.editing
            {
                let (x, y) = (event.column, event.row);
                if let Some((_, word)) = p
                    .tabs
                    .iter()
                    .find(|(a, _)| x >= a.x && y >= a.y && x < a.right() && y < a.bottom())
                {
                    let word = *word;
                    self.reader = Some(Panel::new(self, word, "", false));
                    return;
                }
            }
            p.mouse(event);
        }
    }
    pub(super) fn reader_key(&mut self, key: KeyEvent) {
        let Some(mut p) = self.reader.take() else {
            return;
        };
        if self.pending.is_some() {
            if key.code != KeyCode::Esc {
                p.confirm = false;
                self.reader = Some(p);
            }
            return;
        }
        if p.loading() {
            self.reader = Some(p);
            return;
        }
        p.notice = None;
        if p.confirm {
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') => p.confirm = false,
                KeyCode::Char('y')
                    if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
                {
                    p.copy(&self.ui.clipboard)
                }
                _ => {}
            }
        } else if p.editing {
            match key.code {
                KeyCode::Esc => {
                    p.editing = false;
                    p.query.clear();
                }
                KeyCode::Enter => p.editing = false,
                KeyCode::Up => p.move_by(-1, false),
                KeyCode::Down => p.move_by(1, false),
                _ if p.query.text().len() < 2048 || !matches!(key.code, KeyCode::Char(_)) => {
                    App::edit_key(&mut p.query, key);
                }
                _ => {}
            }
            p.filter();
        } else {
            let current = TABS.iter().position(|v| *v == p.tab).unwrap_or(0);
            match key.code {
                KeyCode::Esc | KeyCode::Enter if p.full => {
                    p.full = false;
                    p.width = 0;
                }
                KeyCode::Esc | KeyCode::Char('q') => return,
                KeyCode::Enter if p.tab == Word::Prompts => {
                    if let Some(item) = p.current() {
                        self.history.keep_draft(self.input.expanded());
                        self.input.set(&item.text);
                        return;
                    }
                }
                KeyCode::Enter if p.current().is_some() => {
                    p.full = true;
                    p.width = 0;
                }
                KeyCode::Char('/') => p.editing = true,
                KeyCode::Char('c') if p.tab == Word::Code => p.copy(&self.ui.clipboard),
                KeyCode::Char('j') => {
                    if let Some(id) = p.current().and_then(|item| item.id) {
                        if self.lines.folded(id) {
                            self.lines.toggle(id);
                        }
                        self.jump_message = Some((id, 0));
                        return;
                    }
                }
                KeyCode::Char(' ') if matches!(p.tab, Word::Chat | Word::Tools) => {
                    if let Some(id) = p.current().and_then(|item| item.id) {
                        self.lines.toggle(id);
                    }
                }
                KeyCode::Char('f') if matches!(p.tab, Word::Chat | Word::Tools) => {
                    self.lines.fold_tools(true)
                }
                KeyCode::Char('e') if matches!(p.tab, Word::Chat | Word::Tools) => {
                    self.lines.fold_tools(false)
                }
                KeyCode::Char('n' | 'N') => p.next_match(key.code == KeyCode::Char('N')),
                KeyCode::Up => p.move_by(-1, p.full),
                KeyCode::Down => p.move_by(1, p.full),
                KeyCode::PageUp => p.move_by(-(p.page as isize), true),
                KeyCode::PageDown => p.move_by(p.page as isize, true),
                KeyCode::Home => p.move_by(isize::MIN, p.full),
                KeyCode::End => p.move_by(isize::MAX, p.full),
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('1'..='5') => {
                    let next = match key.code {
                        KeyCode::Char(n) => n as usize - '1' as usize,
                        KeyCode::Tab => (current + 1) % TABS.len(),
                        _ => (current + TABS.len() - 1) % TABS.len(),
                    };
                    p = Panel::new(self, TABS[next], "", false);
                }
                KeyCode::F(5) => p = p.refresh(self),
                _ => {}
            }
        }
        self.reader = Some(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_obeys_preview_budget_and_masks_across_the_boundary() {
        let (text, clipped, masked) = bounded_preview(&"x".repeat(MAX_TEXT), "x", MAX_TEXT);
        assert!(clipped && masked && text.len() <= MAX_TEXT);
        assert!(text.ends_with("[REDACTED]"));
        let data = "中".repeat(MAX_TEXT / 3 - 1) + "not-for-copy";
        let (text, clipped, masked) = bounded_preview(&data, "not-for-copy", MAX_TEXT);
        assert!(clipped && masked && !text.contains("not"));
        assert_eq!(
            bounded_preview("safe 示例", "", MAX_TEXT),
            ("safe 示例".to_owned(), false, false)
        );
    }
}
