//! Session-local, user-initiated review. No slash command writes immediately.
use super::{App, ChatLine};
use crate::diff::DiffView;
use crate::i18n::fill;
use baiji_app::changes::{ChangeSet, Selection};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub(super) fn is_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "changes" | "diff" | "undo" | "redo" | "checkpoint" | "restore"
    )
}

pub(crate) struct Panel {
    pub set: ChangeSet,
    pub reverse: bool,
    pub title: String,
    pub selected: usize,
    pub view: DiffView,
    pub rendered: Option<(usize, Vec<ratatui::text::Line<'static>>)>,
    pub scroll: usize,
    pub max: usize,
    pub page: usize,
}

impl Panel {
    fn select(&mut self, index: usize) {
        if index != self.selected && index < self.set.files().len() {
            self.rendered = None;
            self.selected = index;
            self.view = DiffView::from_history(
                &self.set.files()[index],
                self.reverse && !self.set.is_redo(),
            );
            self.scroll = 0;
        }
    }
}

pub(crate) struct StoragePrompt {
    pub text: String,
    action: String,
}

impl App {
    pub(super) fn load_checkpoints(&mut self) {
        let Some(history) = self.session.change_history() else {
            return;
        };
        let Some(home) = self.config_path.parent() else {
            return;
        };
        let Some(info) = self.session.info() else {
            return;
        };
        if let Err(err) = history.load_storage(home, &info.meta.id) {
            self.change_message(fill(self.strings.lang.histories().failed, &[&err]));
        }
    }

    pub(super) fn storage_warning(&mut self) {
        if let Some(err) = self
            .session
            .change_history()
            .and_then(|h| h.storage_stats().error)
        {
            self.change_message(fill(self.strings.lang.histories().failed, &[&err]));
        }
    }

    fn storage_status(&mut self) {
        let Some(history) = self.session.change_history() else {
            return;
        };
        let st = history.storage_stats();
        let flag = if st.active { "on" } else { "off" };
        self.change_message(fill(
            self.strings.lang.histories().storage,
            &[
                &flag,
                &format!("{:.3}", st.bytes as f64 / 1048576.),
                &(st.limit / 1048576),
                &st.marks,
                &st.operations,
                &st.redo,
            ],
        ));
        self.storage_warning();
    }

    pub(super) fn storage_key(&mut self, key: KeyEvent) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
            self.storage_prompt = None;
            return;
        }
        if key.code != KeyCode::Char('y') || key.modifiers != KeyModifiers::NONE {
            return;
        }
        let Some(prompt) = self.storage_prompt.take() else {
            return;
        };
        if self.agent_running || self.plan_mode {
            return;
        }
        let Some(history) = self.session.change_history() else {
            return;
        };
        let result = match prompt.action.as_str() {
            "persist on" => self
                .config_path
                .parent()
                .filter(|p| p.is_absolute())
                .ok_or_else(|| anyhow::anyhow!("invalid storage directory"))
                .and_then(|home| history.enable_storage(home, &self.session_id)),
            "persist off" => history.disable_storage(),
            other => {
                history.drop_checkpoint(other.strip_prefix("drop ").unwrap_or_default().trim())
            }
        };
        match result {
            Ok(()) => self.storage_status(),
            Err(err) => self.change_message(fill(self.strings.lang.changes().error, &[&err])),
        }
    }

    fn change_message(&mut self, text: impl Into<String>) {
        self.lines.push(ChatLine::System(text.into()));
        self.jump_to_bottom();
    }

    pub(super) fn review_changes(&mut self, cmd: &str, args: &str) {
        let s = self.strings.lang.changes();
        if self.agent_running {
            self.change_message(self.strings.cmd_blocked_running);
            return;
        }
        let Some(history) = self.session.change_history() else {
            self.change_message(s.unavailable);
            return;
        };
        let args = args.trim();
        let reverse = matches!(cmd, "undo" | "restore" | "redo");
        let hist = self.strings.lang.histories();
        if cmd == "changes" && args == "history" {
            let ops = history.operations();
            if ops.is_empty() {
                self.change_message(s.empty);
                return;
            }
            let mut rows = vec![hist.operations.to_owned()];
            for op in ops {
                let tool = if op.edit { "edit" } else { "write" };
                rows.push(format!(
                    "#{}  #{}  {}  {}{}",
                    op.task,
                    op.id,
                    tool,
                    if op.created { "+ " } else { "" },
                    crate::markdown::sanitize(&op.path)
                ));
            }
            self.change_message(rows.join("\n"));
            return;
        }
        if cmd == "changes"
            && let Some(id) = args.strip_prefix("op ").and_then(|v| v.parse().ok())
        {
            match history.hunks(id) {
                Ok(hunks) => {
                    let mut rows = vec![fill(hist.hunks, &[&id, &id])];
                    for h in hunks {
                        rows.push(format!(
                            "#{}   -{},{}   +{},{}",
                            h.number, h.old_line, h.removed, h.new_line, h.added
                        ));
                    }
                    self.change_message(rows.join("\n"));
                }
                Err(err) => self.change_message(fill(s.error, &[&err])),
            }
            return;
        }
        if cmd == "checkpoint" {
            if args == "storage" {
                self.storage_status();
                return;
            }
            if self.plan_mode && args != "list" {
                self.change_message(s.plan);
                return;
            }
            let prompt = match args {
                "persist on" => Some(hist.enable.to_owned()),
                "persist off" => Some(hist.disable.to_owned()),
                value if value.starts_with("drop ") => Some(fill(
                    hist.drop_mark,
                    &[&crate::markdown::sanitize(&value[5..])],
                )),
                value if value.starts_with("limit ") => {
                    match value[6..]
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=64).contains(n))
                    {
                        Some(n) => match history.set_storage_limit(n) {
                            Ok(()) => self.storage_status(),
                            Err(e) => self.change_message(fill(s.error, &[&e])),
                        },
                        None => self.change_message(s.usage),
                    }
                    return;
                }
                "persist" | "drop" | "limit" => {
                    self.change_message(s.usage);
                    return;
                }
                value if value.starts_with("persist ") => {
                    self.change_message(s.usage);
                    return;
                }
                _ => None,
            };
            if let Some(text) = prompt {
                self.storage_prompt = Some(StoragePrompt {
                    text,
                    action: args.into(),
                });
                return;
            }
        }
        let selection = match (cmd, args) {
            ("checkpoint", "list") | ("restore", "") => {
                let names = history.checkpoints();
                self.change_message(if names.is_empty() {
                    s.no_marks.into()
                } else {
                    fill(s.marks, &[&names.join(" · ")])
                });
                return;
            }
            ("checkpoint", name) => {
                let result = history.checkpoint(name);
                self.change_message(match result {
                    Ok(name) => fill(s.saved, &[&name, &name]),
                    Err(e) => fill(s.error, &[&e]),
                });
                self.storage_warning();
                return;
            }
            ("redo", "") => Selection::Redo,
            ("changes", id) if !id.is_empty() => match id.parse() {
                Ok(n) => Selection::TaskId(n),
                Err(_) => {
                    self.change_message(s.usage);
                    return;
                }
            },
            ("undo" | "diff", arg) if arg.starts_with("op ") => match arg[3..].trim().parse() {
                Ok(id) => Selection::Operation(id),
                Err(_) => {
                    self.change_message(s.usage);
                    return;
                }
            },
            ("undo", arg) if arg.starts_with("task ") => match arg[5..].trim().parse() {
                Ok(id) => Selection::TaskId(id),
                Err(_) => {
                    self.change_message(s.usage);
                    return;
                }
            },
            ("undo", arg) if arg.starts_with("hunk ") => {
                let mut parts = arg[5..].split_whitespace();
                let (Some(id), Some(n), None) = (
                    parts.next().and_then(|v| v.parse().ok()),
                    parts.next().and_then(|v| v.parse().ok()),
                    parts.next(),
                ) else {
                    self.change_message(s.usage);
                    return;
                };
                Selection::Hunk(id, n)
            }
            ("changes" | "diff", "") | ("undo", "all") => Selection::Task,
            ("undo", "") => Selection::Latest,
            ("undo" | "diff", path) => Selection::File(path),
            ("restore", name) => Selection::Since(name),
            _ => {
                self.change_message(s.usage);
                return;
            }
        };
        if reverse && self.plan_mode {
            self.change_message(s.plan);
            return;
        }
        let set = match history.review(selection) {
            Ok(set) => set,
            Err(e) => {
                self.change_message(fill(s.error, &[&e]));
                return;
            }
        };
        self.open_changes(set, cmd, args);
    }

    fn open_changes(&mut self, set: ChangeSet, cmd: &str, args: &str) {
        let s = self.strings.lang.changes();
        let reverse = matches!(cmd, "restore" | "undo" | "redo");
        let count = set.files().len();
        if count == 0 {
            self.change_message(if set.incomplete() { s.expired } else { s.empty });
            return;
        }
        let removals = set.files().iter().filter(|f| f.created()).count();
        let title = match cmd {
            "redo" => fill(self.strings.lang.histories().redo, &[&count, &removals]),
            "restore" => fill(s.restore, &[&args, &count, &removals]),
            "undo" => fill(s.undo, &[&count, &removals]),
            _ => fill(s.title, &[&count]),
        };
        let view = DiffView::from_history(&set.files()[0], reverse && !set.is_redo());
        self.changes = Some(Panel {
            set,
            reverse,
            title,
            selected: 0,
            view,
            rendered: None,
            scroll: 0,
            page: 1,
            max: 0,
        });
    }

    pub(super) async fn handle_changes_key(&mut self, key: KeyEvent) {
        let Some(panel) = &mut self.changes else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'q') => self.changes = None,
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k') => {
                panel.select(panel.selected.saturating_sub(1))
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j') => panel.select(panel.selected + 1),
            KeyCode::PageDown => panel.scroll = (panel.scroll + panel.page).min(panel.max),
            KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(panel.page),
            KeyCode::Home => panel.scroll = 0,
            KeyCode::End => panel.scroll = panel.max,
            KeyCode::Char('u') if !panel.reverse && key.modifiers == KeyModifiers::NONE => {
                let panel = self.changes.take().unwrap();
                if self.plan_mode {
                    self.change_message(self.strings.lang.changes().plan);
                } else if let Some(file) = panel.set.single(panel.selected) {
                    self.open_changes(file, "undo", "");
                }
            }
            KeyCode::Char('y')
                if key.modifiers == KeyModifiers::NONE
                    && panel.reverse
                    && panel.set.can_restore()
                    && !self.agent_running
                    && !self.plan_mode =>
            {
                let set = self.changes.take().unwrap().set;
                let s = self.strings.lang.changes();
                match set.restore().await {
                    Ok(n) => {
                        self.workspace_changed();
                        self.change_message(fill(s.done, &[&n]));
                    }
                    Err(error) => self.change_message(fill(s.error, &[&format!("{error:#}")])),
                }
                self.storage_warning();
                self.spawn_dirty_refresh();
            }
            _ => {}
        }
    }
}
