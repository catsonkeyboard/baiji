//! 会话选择器与子代理面板、待裁决确认。

use super::{App, InputBuffer};
use crate::confirm::ConfirmDialog;
use crate::i18n::{Strings, fill};
use baiji_agent::ConfirmationDecision;
use baiji_app::{SessionCatalog, SessionEdit, SessionLabels, SessionLibrary};
use baiji_harness::SessionMeta;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub(crate) enum PickerField {
    Search,
    Rename,
    Export,
}

struct Search {
    query: String,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<SessionCatalog>>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub struct SessionPicker {
    catalog: SessionCatalog,
    project: Option<String>,
    all_projects: bool,
    archived: bool,
    favorites: bool,
    query: String,
    search: Option<Search>,
    editor: Option<(PickerField, InputBuffer)>,
    pub(crate) note: String,
    pub items: Vec<SessionMeta>,
    pub depths: Vec<usize>,
    pub selected: usize,
    current_id: String,
}

impl SessionPicker {
    #[cfg(test)]
    pub fn from_metas(metas: Vec<SessionMeta>, current_id: &str) -> Self {
        Self::new(
            SessionCatalog {
                sessions: metas,
                ..Default::default()
            },
            current_id,
        )
    }

    pub(super) fn open(lib: SessionLibrary, current_id: &str, tagged: bool, query: &str) -> Self {
        let mut picker = Self::new(SessionCatalog::default(), current_id);
        picker.project = lib.project().map(str::to_owned);
        picker.all_projects = !tagged || picker.project.is_none();
        picker.start_search(lib, query.to_owned());
        picker
    }

    fn new(catalog: SessionCatalog, current_id: &str) -> Self {
        let project = catalog
            .sessions
            .iter()
            .find(|m| m.id == current_id)
            .and_then(|m| m.project.clone());
        let mut picker = Self {
            all_projects: project.is_none(),
            project,
            catalog,
            current_id: current_id.to_owned(),
            archived: false,
            favorites: false,
            query: String::new(),
            search: None,
            editor: None,
            note: String::new(),
            items: Vec::new(),
            depths: Vec::new(),
            selected: 0,
        };
        picker.rebuild();
        picker
    }

    fn rebuild(&mut self) {
        let selected = self
            .selected_meta()
            .map(|m| m.id.clone())
            .unwrap_or_else(|| self.current_id.clone());
        let labels = &self.catalog.labels;
        let visible = self
            .catalog
            .sessions
            .iter()
            .filter(|m| {
                let flags = labels.get(&m.id);
                (self.all_projects || m.project == self.project)
                    && flags.is_some_and(|f| f.archived) == self.archived
                    && (!self.favorites || flags.is_some_and(|f| f.favorite))
            })
            .cloned()
            .collect();
        let tree = baiji_harness::SessionTree::with_pins(visible, |id| {
            labels.get(id).is_some_and(|f| f.pinned)
        });
        (self.depths, self.items) = tree.into_flattened().into_iter().unzip();
        self.selected = self
            .items
            .iter()
            .position(|m| m.id == selected)
            .unwrap_or_else(|| self.selected.min(self.items.len().saturating_sub(1)));
    }

    pub fn toggle_project_filter(&mut self) {
        if self.project.is_none() {
            self.project = self.catalog.sessions.iter().find_map(|m| m.project.clone());
        }
        self.all_projects = self.project.is_none() || !self.all_projects;
        self.rebuild();
    }

    pub fn filtering_by_project(&self) -> bool {
        !self.all_projects
    }

    pub fn selected_meta(&self) -> Option<&SessionMeta> {
        self.items.get(self.selected)
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.items.len() {
            self.selected += 1;
        }
    }

    pub fn display_rows(&self, current_id: &str, no_title: &str) -> Vec<String> {
        self.items
            .iter()
            .zip(&self.depths)
            .map(|(meta, depth)| {
                let mark = if meta.id == current_id { "▸ " } else { "  " };
                let title = meta.title.as_deref().unwrap_or(no_title);
                let branch = if *depth > 16 {
                    format!("…{depth} └ ")
                } else if *depth > 0 {
                    format!("{}└ ", "  ".repeat(depth - 1))
                } else {
                    String::new()
                };
                let project = if self.all_projects {
                    format!(" · ⌂{}", meta.project.as_deref().unwrap_or("?"))
                } else {
                    String::new()
                };
                let flags = self.catalog.labels.get(&meta.id);
                let pin = if flags.is_some_and(|f| f.pinned) {
                    "↑ "
                } else {
                    ""
                };
                let star = if flags.is_some_and(|f| f.favorite) {
                    "★ "
                } else {
                    ""
                };
                crate::markdown::sanitize(&format!(
                    "{mark}{pin}{star}{branch}{} · {}{project}",
                    meta.id, title
                ))
            })
            .collect()
    }

    pub(crate) fn title(&self, s: &Strings) -> String {
        let view = if self.archived {
            s.picker_archived
        } else {
            s.picker_title
        };
        let scope = if self.filtering_by_project() {
            s.picker_project
        } else {
            s.picker_all
        };
        let favorite = if self.favorites { " ★" } else { "" };
        let query = if self.query.is_empty() {
            String::new()
        } else {
            format!(" · /{}", self.query)
        };
        format!(" {view} · {scope}{favorite} · {}{query} ", self.items.len())
    }

    pub(crate) fn footer(&self, s: &Strings) -> String {
        if self.search.is_some() {
            return s.picker_searching.into();
        }
        if let Some((field, editor)) = &self.editor {
            let prompt = match field {
                PickerField::Search => s.picker_search,
                PickerField::Rename => s.picker_rename,
                PickerField::Export => s.picker_export,
            };
            let (a, b) = editor.text().split_at(editor.cursor());
            return format!("{prompt}  {a}▏{b}");
        }
        s.picker_keys.into()
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some((_, input)) = &mut self.editor {
            input.insert_str(&super::sanitize_paste(text));
        }
    }

    fn start_search(&mut self, library: SessionLibrary, query: String) {
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let term = query.clone();
        let task = tokio::task::spawn_blocking(move || library.catalog(&term, &token));
        self.search = Some(Search {
            query,
            cancel,
            task,
        });
    }

    pub(super) async fn receive_search(active: &mut Option<Self>) {
        let Some(picker) = active else {
            return std::future::pending().await;
        };
        let Some(search) = &mut picker.search else {
            return std::future::pending().await;
        };
        let result = (&mut search.task).await;
        let query = std::mem::take(&mut search.query);
        picker.search = None;
        match result {
            Ok(Ok(catalog)) => {
                picker.query = query;
                picker.catalog = catalog;
                picker.rebuild();
            }
            Ok(Err(error)) => picker.note = error.to_string(),
            Err(error) => picker.note = error.to_string(),
        }
    }

    fn apply(&mut self, id: &str, labels: SessionLabels) {
        if let Some(meta) = self.catalog.sessions.iter_mut().find(|m| m.id == id)
            && let Some(title) = &labels.title
        {
            meta.title = Some(title.clone());
        }
        self.catalog.labels.insert(id.into(), labels);
        self.rebuild();
    }
}

impl App {
    pub(super) async fn handle_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(picker) = self.picker.as_mut() else {
            return false;
        };
        picker.note.clear();
        if picker.search.is_some() {
            if key.code == KeyCode::Esc {
                picker.search = None;
            }
            return false;
        }
        let mut field_value = None;
        if let Some((field, input)) = &mut picker.editor {
            match key.code {
                KeyCode::Esc => picker.editor = None,
                KeyCode::Enter => {
                    field_value = Some((*field, input.text().trim().to_owned()));
                    picker.editor = None;
                }
                _ => {
                    Self::edit_key(input, key);
                }
            }
            if field_value.is_none() {
                return false;
            }
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        match key.code {
            KeyCode::Esc => {
                self.picker = None;
                return false;
            }
            KeyCode::Char('/') => {
                let mut input = InputBuffer::new();
                input.set(&picker.query);
                picker.editor = Some((PickerField::Search, input));
                return false;
            }
            KeyCode::Char('a') => picker.toggle_project_filter(),
            KeyCode::Char('v') => {
                picker.archived = !picker.archived;
                picker.rebuild();
            }
            KeyCode::Char('F') => {
                picker.favorites = !picker.favorites;
                picker.rebuild();
            }
            KeyCode::Up | KeyCode::Char('k') => picker.move_up(),
            KeyCode::Down | KeyCode::Char('j') => picker.move_down(),
            KeyCode::Char('b') => {
                self.picker = None;
                self.branch_session().await;
                return false;
            }
            _ => {}
        }
        let lib = match self.session.session_library() {
            Ok(lib) => lib,
            Err(error) => {
                picker.note = error.to_string();
                return false;
            }
        };
        if let Some((PickerField::Search, query)) = field_value {
            picker.start_search(lib, query);
            return false;
        }
        let Some(meta) = picker.selected_meta() else {
            return false;
        };
        let id = meta.id.clone();
        let flags = picker.catalog.labels.get(&id).cloned().unwrap_or_default();
        let edit = match (key.code, field_value) {
            (KeyCode::Enter, Some((PickerField::Rename, text))) => SessionEdit::Rename(text),
            (KeyCode::Enter, Some((PickerField::Export, path))) => {
                let dest = self.workdir.join(path);
                let result = tokio::task::spawn_blocking(move || lib.export(&id, &dest)).await;
                picker.note = match result {
                    Ok(Ok(count)) => fill(self.strings.picker_exported, &[&count]),
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                };
                return false;
            }
            (KeyCode::Enter, None) => {
                self.picker = None;
                self.switch_session(&id).await;
                return false;
            }
            (KeyCode::Char('r'), _) => {
                let mut input = InputBuffer::new();
                input.set(meta.title.as_deref().unwrap_or_default());
                picker.editor = Some((PickerField::Rename, input));
                return false;
            }
            (KeyCode::Char('e'), _) => {
                picker.editor = Some((PickerField::Export, InputBuffer::new()));
                return false;
            }
            (KeyCode::Char('s'), _) => {
                picker.note = match tokio::task::spawn_blocking(move || lib.summary(&id)).await {
                    Ok(Ok(s)) => fill(
                        self.strings.picker_summary,
                        &[
                            &s.turns,
                            &s.tool_calls,
                            &(s.total_todos - s.open_todos),
                            &s.total_todos,
                            &s.first_question,
                            &s.last_answer,
                        ],
                    ),
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                };
                return false;
            }
            (KeyCode::Char('f'), _) => SessionEdit::Favorite(!flags.favorite),
            (KeyCode::Char('p'), _) => SessionEdit::Pin(!flags.pinned),
            (KeyCode::Char('x'), _) => SessionEdit::Archive(!flags.archived),
            _ => return false,
        };
        let recheck = matches!(edit, SessionEdit::Rename(_)) && !picker.query.is_empty();
        match self.session.edit_session(&id, edit) {
            Ok(labels) => {
                picker.apply(&id, labels);
                if recheck {
                    picker.start_search(lib, picker.query.clone());
                }
            }
            Err(error) => picker.note = error.to_string(),
        }
        false
    }
}

/// 子代理角色面板状态（数据每帧从 harness 快照，热重载后即时刷新）
pub struct SubagentsPanel {
    pub selected: usize,
}

impl SubagentsPanel {
    pub(crate) fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn move_down(&mut self, len: usize) {
        if self.selected + 1 < len {
            self.selected += 1;
        }
    }
}

/// 确认弹窗正文
#[derive(Debug)]
pub enum ConfirmBody {
    /// 原文：bash 命令（保留换行）/ 其它工具的 pretty JSON
    Text(String),
    /// edit / write：完整 diff（不截断，弹窗内折行）——不再让用户批准转义后的 `\n` 字符串
    Diff(crate::diff::DiffView),
}

/// 待用户裁决的确认
pub struct PendingConfirm {
    pub scroll: usize,
    pub page: usize,
    pub max_scroll: usize,
    pub rendered: Option<(usize, Vec<ratatui::text::Line<'static>>)>,
    pub tool_name: String,
    pub body: ConfirmBody,
    pub edit_group: Option<(usize, usize)>,
    /// bash 后台运行（无超时）：弹窗多一行附注
    pub background: bool,
    /// 升级确认的原因（不可逆命令：无视 AllowAll 必弹）；None = 普通确认
    pub reason: Option<String>,
    pub task_scope: bool,
    pub directory: Option<std::path::PathBuf>,
    pub command_class: Option<&'static str>,
    pub reply: oneshot::Sender<ConfirmationDecision>,
}

impl PendingConfirm {
    pub(crate) fn from_dialog(dialog: ConfirmDialog) -> Self {
        let request = dialog.request;
        let args = &request.args;
        let is_bash = request.tool_name == "bash";
        let background =
            is_bash && args.get("run_in_background").and_then(|v| v.as_bool()) == Some(true);
        // 完整展示：用户必须能看到自己批准的全部内容（UI 负责折行与溢出提示）
        let body = if let Some(change) = &request.file_change {
            ConfirmBody::Diff(crate::diff::DiffView::from_change(
                request.call_id.as_deref().unwrap_or_default(),
                change,
                args,
            ))
        } else {
            match args.get("command").and_then(|c| c.as_str()) {
                // bash：直接展示命令原文（保留换行）
                Some(command) if is_bash => ConfirmBody::Text(command.to_string()),
                _ => match crate::diff::DiffView::from_tool("", &request.tool_name, args, None) {
                    Some(view) => ConfirmBody::Diff(view),
                    None => ConfirmBody::Text(
                        serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string()),
                    ),
                },
            }
        };
        Self {
            scroll: 0,
            page: 1,
            max_scroll: 0,
            rendered: None,
            tool_name: request.tool_name,
            edit_group: request.edit_group,
            body,
            background,
            task_scope: request.task_scope,
            directory: request.directory,
            command_class: request.command_class,
            reason: request.reason,
            reply: dialog.reply,
        }
    }
}
