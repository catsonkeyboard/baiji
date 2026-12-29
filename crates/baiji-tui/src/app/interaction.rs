//! Main composer bindings and hit testing. Overlay input, approval keys and
//! Ctrl+C take priority and can never be rebound to an affirmative action.
use super::*;
use baiji_app::config::{SHORTCUTS, UiConfig};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

#[derive(Default)]
pub(crate) struct HitMap {
    pub chat: Rect,
    pub todo: Rect,
    pub composer: Rect,
}

fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x && y >= area.y && x < area.right() && y < area.bottom()
}

impl App {
    pub(super) fn apply_ui(&mut self, ui: UiConfig) {
        self.theme = Theme::from_config(&ui);
        self.strings = crate::i18n::Strings::for_lang(
            crate::i18n::Lang::parse(&ui.language).unwrap_or_default(),
        );
        self.lines.configure(ui.layout == "compact", ui.fold_tools);
        self.ui = ui;
    }
    pub(super) fn shortcut(&mut self, key: KeyEvent) -> bool {
        let pressed = match key.code {
            KeyCode::F(n) if key.modifiers.is_empty() => format!("f{n}"),
            KeyCode::Char(c) if key.modifiers == KeyModifiers::CONTROL => format!("ctrl+{c}"),
            _ => return false,
        };
        let Some((action, _)) = SHORTCUTS
            .iter()
            .find(|(name, _)| self.ui.binding(name).eq_ignore_ascii_case(&pressed))
        else {
            return false;
        };
        match *action {
            "help" => self.open_help(""),
            "chat" | "search" | "copy" | "prompts" => self.open_reader(action, ""),
            "sessions" if !self.images.batch.is_empty() => self.image_blocked(),
            "sessions" => self.open_picker(""),
            "images" => self.image_command(""),
            "index" => self.index_draft(),
            "usage" => self.open_usage(""),
            "subagents" => self.open_subagents(""),
            "projects" => self.open_projects(""),
            "settings" => {
                let draft = std::mem::take(&mut self.input);
                self.open_settings("ui");
                self.input = draft;
            }
            _ => return false,
        }
        true
    }

    /// Wheel navigation only. Never synthesize confirmation, editing or
    /// submit keys. The reader has its own pane-aware wheel handling.
    pub(super) fn wheel_key(&self, event: MouseEvent) -> Option<KeyEvent> {
        if !self.ui.mouse
            || !event.modifiers.is_empty()
            || self.pending.is_some()
            || self.reader.is_some()
            || self.storage_prompt.is_some()
            || self.wizard.is_some()
            || self.preview.is_some()
        {
            return None;
        }
        if !(self.usage.is_some()
            || self.subagents_panel.is_some()
            || self.picker.is_some()
            || self.menu.is_some()
            || self.lsp.is_some()
            || self.skills.is_some()
            || self.btw.is_some()
            || self.projects.is_some()
            || self
                .preferences
                .as_ref()
                .is_some_and(|p| p.step == preferences::Step::Browse))
        {
            return None;
        }
        let code = match event.kind {
            MouseEventKind::ScrollUp => KeyCode::Up,
            MouseEventKind::ScrollDown => KeyCode::Down,
            _ => return None,
        };
        Some(KeyEvent::new(code, KeyModifiers::NONE))
    }

    pub(super) fn mouse(&mut self, event: MouseEvent) {
        if !self.ui.mouse || !event.modifiers.is_empty() {
            return;
        }
        let (x, y) = (event.column, event.row);
        if self.reader.is_some() {
            if self.pending.is_none() {
                self.reader_mouse(event);
            }
            return;
        }
        if self.overlay_active()
            || self.storage_prompt.is_some()
            || self.changes.is_some()
            || self.preview.is_some()
        {
            return;
        }
        if contains(self.hits.composer, x, y)
            && event.kind == MouseEventKind::Down(MouseButton::Left)
        {
            let rows = input::layout_rows(self.input.text(), self.input_width);
            let row = self.input_scroll + (y - self.hits.composer.y) as usize;
            if let Some(r) = rows.get(row) {
                let col = x.saturating_sub(self.hits.composer.x + 2) as usize;
                let mut pos = r.start;
                let mut used = 0;
                for (i, c) in self.input.text()[r.start..r.end].char_indices() {
                    used += input::char_width(c);
                    if used > col {
                        break;
                    }
                    pos = r.start + i + c.len_utf8();
                }
                self.input.set_cursor(pos);
            } else {
                self.input.move_buffer_end();
            }
            return;
        }
        if !contains(self.hits.chat, x, y) || contains(self.hits.todo, x, y) {
            return;
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll_up(3),
            MouseEventKind::ScrollDown => self.scroll_down(3),
            MouseEventKind::Down(button) => {
                let top = self.scroll.min(self.chat_bottom);
                if let Some(id) = self.lines.group_at(top + usize::from(y - self.hits.chat.y)) {
                    match button {
                        MouseButton::Left => {
                            let offset = self.lines.row_of(id).unwrap_or(top).saturating_sub(top);
                            self.lines.toggle(id);
                            self.jump_message = Some((id, offset));
                        }
                        MouseButton::Right => self.open_entry(id),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}
