//! Ratatui 渲染：聊天区（无框）/ 圆角输入框（顶边框挂 ctx 占用与预算、框内底部
//! footer 行挂 模型·目录·分支）/ 状态栏，聊天区右上角悬浮 todo 面板；
//! 会话选择器 / 配置向导 / 确认弹窗为 overlay。
//!
//! 视觉语言对齐 Claude Code / OpenCode / Codex CLI：
//! - 无顶栏、无边框聊天区，消息靠前缀符号区分（`> ` 用户、`●` 工具、`⎿` 结果、暗色系统行）
//! - 元信息退到边缘：上下文占用在输入框顶边框（左 百分比 / 右 预算），
//!   模型·目录·分支在输入框 footer 行，运行台账在状态栏半行
//! - todo 清单悬浮在聊天区右上角（标题 + 完成计数），有任务时才出现

mod advice;
mod commands;
mod git;
mod history;
mod images;
mod knowledge;
mod lsp;
mod memory;
mod preferences;
mod profiles;
mod projects;
mod reader;
mod references;
mod skills;
mod subagents;
mod usage;
use crate::app::{App, ChatLine, ConfirmBody};
use crate::i18n::{Lang, Strings};
use crate::theme::Theme;
use baiji_harness::TodoStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState,
};

/// 运行中旋转指示器的帧序列
const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// 欢迎屏 logo（ANSI Shadow 风格块字 "baiji"，28 列宽）
const LOGO: &[&str] = &[
    "██████╗  █████╗ ██╗     ██╗██╗",
    "██╔══██╗██╔══██╗██║     ██║██║",
    "██████╔╝███████║██║     ██║██║",
    "██╔══██╗██╔══██║██║     ██║██║",
    "██████╔╝██╔══██║██║██   ██║██║",
    "╚═════╝ ╚═╝  ╚═╝╚═╝╚█████╔╝╚═╝",
];

/// 渲染一帧。消耗 &mut App：滚动哨兵值在每帧渲染后钳制，帧计数驱动指示器动画。
pub fn draw(frame: &mut Frame, app: &mut App) {
    app.bump_frame();
    app.hits = Default::default();
    let mut canvas = frame.area();
    if app.ui.layout == "focus" && canvas.width > 100 {
        canvas.x += (canvas.width - 100) / 2;
        canvas.width = 100;
    }
    // [聊天区, 输入框, 状态栏]；无顶栏（Codex 风格：品牌/目录/分支并入输入框 footer 行），
    // 斜杠补全在输入框内以灰色 ghost 呈现。输入框随内容增高（1..=8 行可见 + footer + 边框）
    let input_height = if app.preview_project().is_some() {
        4
    } else {
        input_box_height(app.input(), canvas.width, app.ui.input_rows as usize)
    };
    let chunks = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .split(canvas);

    let chat = chunks[0];
    app.set_chat_viewport(chat.height); // PageUp/PageDown 翻页步长
    if app.is_fresh() {
        draw_welcome(frame, app, chat);
    } else {
        draw_chat(frame, app, chat);
    }
    if let Some(project) = app.preview_project() {
        let banner = Paragraph::new(app.strings().preview_hint)
            .block(Block::bordered().title(project))
            .style(Style::default().fg(app.theme().accent))
            .wrap(ratatui::widgets::Wrap { trim: true });
        frame.render_widget(banner, chunks[1]);
        return;
    }
    if app.ui.show_todos && app.ui.layout != "focus" {
        draw_todo_panel(frame, app, chat);
    }
    draw_input(frame, app, chunks[1]);
    draw_status(frame, app, chunks[2]);
    references::draw(frame, app, chat);
    draw_changes(frame, app);
    if let Some(prompt) = &app.storage_prompt {
        let area = centered_rect(frame.area(), 86, 54);
        let text = wrap_by_width(
            &prompt.text,
            usize::from(area.width.saturating_sub(2).max(1)),
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" /checkpoint ")
            .title_bottom(app.strings().lang.histories().confirm);
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(text.join("\n"))
                .block(block)
                .style(Style::default().fg(app.theme().error)),
            area,
        );
    }

    if let Some(rows) = app.picker_rows() {
        draw_picker(frame, app, rows);
    }
    if app.subagents_panel.is_some() {
        subagents::draw(frame, app);
        return;
    }
    if app.wizard_title().is_some() {
        draw_wizard(frame, app);
    }
    // Keep keyboard focus in a live search or side panel. Announce a pending
    // approval there so typed search text cannot accidentally grant it.
    if app.reader.is_some() {
        reader::draw(frame, app);
        return;
    }
    if app.usage.is_some() {
        usage::draw(frame, app);
        return;
    }
    if app.projects.is_some() {
        projects::draw(frame, app);
        return;
    }
    if app.skills.is_some() {
        skills::draw(frame, app);
        return;
    }
    if app.lsp.is_some() {
        lsp::draw(frame, app);
        return;
    }
    if app.knowledge.is_some() {
        knowledge::draw(frame, app);
        return;
    }
    if app.memory_panel.is_some() {
        memory::draw(frame, app);
        return;
    }
    if app.images.panel.is_some() {
        images::draw(frame, app);
        return;
    }
    if app.profiles.is_some() {
        profiles::draw(frame, app);
        return;
    }
    if app.preferences.is_some() {
        preferences::draw(frame, app);
        return;
    }
    if app.advice.is_some() {
        advice::draw(frame, app);
    } else if app.git.panel.is_some() {
        git::draw(frame, app);
    } else if app.permissions_panel.is_some() {
        draw_permissions(frame, app);
    } else if app.menu.is_some() || app.btw.is_some() {
        commands::draw(frame, app);
    } else if app.reference_panel.is_none() && app.pending_confirm().is_some() {
        draw_confirm(frame, app, frame.area());
    }
}

fn spinner(frame: u64) -> char {
    SPINNER[(frame % SPINNER.len() as u64) as usize]
}

/// 聊天区逻辑行的分组键：同类连续行（如一串工具活动）聚成一块，块间空行
fn kind_of(line: &ChatLine) -> u8 {
    match line {
        ChatLine::User(_) => 0,
        ChatLine::Assistant(_) => 1,
        ChatLine::Tool(_) | ChatLine::ToolCall { .. } | ChatLine::Diff(_) => 2,
        ChatLine::System(_) => 3,
    }
}

/// 历史与行索引一起切换。只暴露不可变切片，所有写入都由这里维护缓存失效边界。
#[derive(Default)]
pub(crate) struct ChatHistory {
    items: Vec<ChatLine>,
    state: history::State,
    key: Option<(usize, Theme, Lang)>,
    entries: Vec<CachedEntry>,
    // (entry index, estimated heap bytes) in insertion order. Always keep
    // row counts, even when the styled spans are no longer resident.
    cached: std::collections::VecDeque<(usize, usize)>,
    cached_bytes: usize,
    tail: LiveRows,
}

struct CachedEntry {
    kind: u8,
    /// 累计行号（不含自身末尾），包含不同消息组之间的空行。
    end: usize,
    height: usize,
    offset: usize,
    rows: Vec<Line<'static>>,
}

#[derive(Default)]
struct LiveRows {
    has_history: bool,
    thinking: String,
    streaming: String,
    rows: Vec<Line<'static>>,
}

impl std::ops::Deref for ChatHistory {
    type Target = [ChatLine];
    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

impl ChatHistory {
    pub(crate) fn push(&mut self, line: ChatLine) {
        self.state.insert(self.items.len(), &line);
        self.items.push(line);
    }

    pub(crate) fn insert(&mut self, at: usize, line: ChatLine) {
        self.invalidate_from(at);
        self.state.insert(at, &line);
        self.items.insert(at, line);
    }

    pub(crate) fn get_mut(&mut self, at: usize) -> Option<&mut ChatLine> {
        self.invalidate_from(at);
        self.items.get_mut(at)
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn sync(
        &mut self,
        width: usize,
        theme: &Theme,
        strings: &Strings,
        thinking: &str,
        streaming: &str,
    ) {
        let key = (width, *theme, strings.lang);
        if self.key != Some(key) {
            self.invalidate_from(0);
            self.tail = LiveRows::default();
            self.key = Some(key);
        }
        for index in self.entries.len()..self.items.len() {
            let line = &self.items[index];
            let kind = kind_of(line);
            let rows = self
                .folded_rows(index, width, theme)
                .unwrap_or_else(|| entry_rows(line, width, theme, strings));
            let start = self.entries.last().map_or(0, |prev| {
                prev.end + usize::from(!self.state.compact && prev.kind != kind)
            });
            let height = rows.len();
            self.entries.push(CachedEntry {
                kind,
                end: start + height,
                height,
                offset: 0,
                rows: Vec::new(),
            });
            self.cache_rows(index, rows, height.saturating_sub(1));
        }
        self.tail
            .sync(!self.items.is_empty(), thinking, streaming, width, theme);
    }

    pub(crate) fn total_rows(&self) -> usize {
        self.entries.last().map_or(0, |entry| entry.end) + self.tail.rows.len()
    }

    fn invalidate_from(&mut self, at: usize) {
        if at >= self.entries.len() {
            return;
        }
        self.entries.truncate(at);
        self.cached.retain(|&(i, bytes)| {
            if i < at {
                return true;
            }
            self.cached_bytes -= bytes;
            false
        });
    }

    fn format_again(&self, index: usize) -> Vec<Line<'static>> {
        let (width, theme, lang) = self.key.expect("an indexed entry has a layout");
        self.folded_rows(index, width, &theme).unwrap_or_else(|| {
            entry_rows(&self.items[index], width, &theme, &Strings::for_lang(lang))
        })
    }

    // Cache only the working set. A single very long message keeps a
    // neighborhood of the viewport, not its entire formatted transcript.
    const CACHE_BYTES: usize = 8 * 1024 * 1024;
    fn cache_rows(&mut self, index: usize, mut rows: Vec<Line<'static>>, focus: usize) {
        fn cost(rows: &Vec<Line<'static>>) -> usize {
            rows.capacity() * size_of::<Line>()
                + rows
                    .iter()
                    .map(|row| {
                        row.spans.capacity() * size_of::<Span>()
                            + row
                                .spans
                                .iter()
                                .map(|s| match &s.content {
                                    std::borrow::Cow::Owned(text) => text.capacity(),
                                    _ => 0,
                                })
                                .sum::<usize>()
                    })
                    .sum::<usize>()
        }
        let entry = &mut self.entries[index];
        if !entry.rows.is_empty() {
            self.cached.retain(|&(i, bytes)| {
                if i != index {
                    return true;
                }
                self.cached_bytes -= bytes;
                false
            });
            entry.rows = Vec::new();
        }
        if rows.is_empty() {
            return;
        }
        let mut offset = 0;
        let mut bytes = cost(&rows);
        if bytes > Self::CACHE_BYTES {
            offset = focus.saturating_sub(256);
            rows = rows.into_iter().skip(offset).take(512).collect();
            rows.shrink_to_fit();
            bytes = cost(&rows);
            if bytes > Self::CACHE_BYTES {
                return;
            }
        }
        while self.cached_bytes + bytes > Self::CACHE_BYTES {
            let Some((old, weight)) = self.cached.pop_front() else {
                break;
            };
            self.entries[old].rows = Vec::new();
            self.cached_bytes -= weight;
        }
        self.entries[index].rows = rows;
        self.entries[index].offset = offset;
        self.cached.push_back((index, bytes));
        self.cached_bytes += bytes;
    }

    /// Row offsets do not depend on cache residency. Rebuild only an
    /// evicted entry intersecting the requested viewport.
    pub(crate) fn window(&mut self, top: usize, height: usize) -> Vec<Line<'static>> {
        let mut window = Vec::with_capacity(height);
        let first = self.entries.partition_point(|entry| entry.end <= top);
        for index in first..self.entries.len() {
            if window.len() == height {
                break;
            }
            let entry = &self.entries[index];
            let start = entry.end - entry.height;
            if top + window.len() < start {
                window.push(Line::default());
            }
            let offset = top.saturating_sub(start);
            let count = (height - window.len()).min(entry.height - offset);
            if count == 0 {
                continue;
            }
            if offset >= entry.offset && offset + count <= entry.offset + entry.rows.len() {
                let begin = offset - entry.offset;
                window.extend_from_slice(&entry.rows[begin..begin + count]);
            } else {
                let rows = self.format_again(index);
                window.extend_from_slice(&rows[offset..offset + count]);
                self.cache_rows(index, rows, offset);
            }
        }
        if window.len() < height {
            let history = self.entries.last().map_or(0, |entry| entry.end);
            let offset = top.saturating_sub(history).min(self.tail.rows.len());
            window.extend(
                self.tail.rows[offset..]
                    .iter()
                    .take(height - window.len())
                    .cloned(),
            );
        }
        window
    }
}

impl LiveRows {
    fn sync(
        &mut self,
        has_history: bool,
        thinking: &str,
        streaming: &str,
        width: usize,
        theme: &Theme,
    ) {
        if self.has_history == has_history
            && self.thinking == thinking
            && self.streaming == streaming
        {
            return;
        }
        if thinking.is_empty() && streaming.is_empty() {
            *self = Self {
                has_history,
                ..Self::default()
            };
            return;
        }
        self.has_history = has_history;
        thinking.clone_into(&mut self.thinking);
        streaming.clone_into(&mut self.streaming);
        self.rows.clear();
        if !thinking.trim().is_empty() {
            if has_history {
                self.rows.push(Line::default());
            }
            let style = Style::default()
                .fg(theme.system)
                .add_modifier(Modifier::ITALIC);
            self.rows.extend(
                wrap_by_width(&format!("✻ {thinking}"), width)
                    .into_iter()
                    .map(|row| Line::styled(row, style)),
            );
        }
        if !streaming.is_empty() {
            if has_history || !self.rows.is_empty() {
                self.rows.push(Line::default());
            }
            self.rows
                .extend(crate::markdown::render(streaming, width, theme));
        }
    }
}

/// 单个聊天行的可视行（至少一行，保证分组空行计数稳定）
fn entry_rows(
    line: &ChatLine,
    width: usize,
    theme: &Theme,
    strings: &Strings,
) -> Vec<Line<'static>> {
    let dim = Style::default().fg(theme.system);
    let mut rows = match line {
        ChatLine::User(s) => user_rows(s, width, theme),
        ChatLine::Assistant(s) => crate::markdown::render(s, width, theme),
        ChatLine::Tool(s) | ChatLine::ToolCall { text: s, .. } => tool_rows(s, width, theme),
        // diff 块与 ⎿ 结果行同样缩进 2 列，挂在 ● 行之下
        ChatLine::Diff(view) => crate::diff::render(
            view,
            width.saturating_sub(2),
            theme,
            strings,
            crate::diff::DiffStyle { wrap: false },
        )
        .into_iter()
        .map(|row| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(row.spans);
            Line::from(spans)
        })
        .collect(),
        ChatLine::System(s) => wrap_by_width(s, width)
            .into_iter()
            .map(|row| Line::styled(row, dim.add_modifier(Modifier::ITALIC)))
            .collect(),
    };
    if rows.is_empty() {
        rows.push(Line::default());
    }
    rows
}

/// 用户消息：`❯ ` 加粗前缀 + 整行底色条（首行文本区宽 = width-2，续行悬挂缩进对齐）
fn user_rows(content: &str, width: usize, theme: &crate::theme::Theme) -> Vec<Line<'static>> {
    let bar = Style::default().fg(theme.user).bg(theme.highlight);
    let prompt = bar.add_modifier(Modifier::BOLD);
    let text_width = width.saturating_sub(2);
    let wrapped = wrap_by_width_indented(content, text_width, "  ");
    let mut out = Vec::new();
    for (i, row) in wrapped.into_iter().enumerate() {
        let mut spans = Vec::new();
        if i == 0 {
            spans.push(Span::styled("❯ ", prompt));
            spans.push(Span::styled(pad_to_width(&row, text_width), bar));
        } else {
            // 续行已带 2 列悬挂缩进，整行补齐到全宽形成完整色条
            spans.push(Span::styled(pad_to_width(&row, width), bar));
        }
        out.push(Line::from(spans));
    }
    out
}

/// 工具活动行：
/// - `● Name(摘要)`：点亮色圆点 + 加粗名字 + 默认色摘要，单行；
///   摘要超宽时按显示宽度中间省略（长命令/路径保留头尾）
/// - `⎿ …`：结果行缩进 2 列暗色单行；`⎿ ✗` 失败为错误色，折行至多 3 行（错误值得看全）
fn tool_rows(content: &str, width: usize, theme: &crate::theme::Theme) -> Vec<Line<'static>> {
    use crate::tool_display::{truncate_end_display, truncate_middle_display};
    let dim = Style::default().fg(theme.system);
    let content = crate::markdown::sanitize(content);
    if let Some(rest) = content.strip_prefix("● ") {
        let (name, args) = match rest.split_once('(') {
            Some((n, t)) => (n, Some(t.strip_suffix(')').unwrap_or(t))),
            None => (rest, None),
        };
        let mut spans = vec![
            Span::styled("● ", Style::default().fg(theme.tool)),
            Span::styled(
                name.to_string(),
                Style::default().fg(theme.user).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(args) = args {
            let budget = width.saturating_sub(display_width(name) + 4);
            spans.push(Span::styled(
                format!("({})", truncate_middle_display(args, budget)),
                Style::default(),
            ));
        }
        return vec![Line::from(spans)];
    }
    if let Some(message) = content.strip_prefix("⎿ ✗") {
        const MAX_ERROR_ROWS: usize = 3;
        // `  ⎿ ✗ ` 占 6 列：按词折行，续行悬挂对齐到消息正文
        const LEAD: &str = "  ⎿ ✗ ";
        let indent = " ".repeat(display_width(LEAD));
        let style = Style::default().fg(theme.error);
        let wrapped = crate::markdown::wrap_spans(
            &[Span::raw(message.trim_start().to_string())],
            width.saturating_sub(indent.len()),
        );
        let mut rows: Vec<String> = wrapped
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let text: String = row.iter().map(|s| s.content.as_ref()).collect();
                format!("{}{text}", if i == 0 { LEAD } else { indent.as_str() })
            })
            .collect();
        if rows.len() > MAX_ERROR_ROWS {
            rows.truncate(MAX_ERROR_ROWS);
            let last = format!("{}…", rows[MAX_ERROR_ROWS - 1]);
            rows[MAX_ERROR_ROWS - 1] = truncate_end_display(&last, width);
        }
        return rows
            .into_iter()
            .map(|row| Line::styled(row, style))
            .collect();
    }
    vec![Line::styled(
        truncate_end_display(&format!("  {content}"), width),
        dim,
    )]
}

/// 用空格补齐到目标显示宽度（已超出则原样返回）
fn pad_to_width(s: &str, target: usize) -> String {
    let current = display_width(s);
    if current >= target {
        return s.to_string();
    }
    format!("{s}{}", " ".repeat(target - current))
}

/// 聊天区：无边框、水平留白 2 列。消息样式 —
/// 用户 `❯ ` 加粗 + 整行底色条 / 助手正文 Markdown（基色灰）/ 工具 `● Name(摘要)`
/// 点亮名粗、edit/write 内联 diff、`⎿` 结果缩进暗色 / 系统行暗斜体
fn draw_chat(frame: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::new().padding(Padding::horizontal(if app.ui.layout == "compact" {
        1
    } else {
        2
    }));
    let inner = block.inner(area);
    app.hits.chat = inner;
    let width = inner.width.max(1) as usize;
    let visible = inner.height as usize;
    let max_scroll = app.sync_chat(width).saturating_sub(visible);
    let scroll = app.clamp_chat_scroll(max_scroll);
    let window = app.chat_window(scroll, visible);
    frame.render_widget(Paragraph::new(Text::from(window)).block(block), area);

    if max_scroll > 0 {
        // 比例 thumb（viewport_content_length）：滚动进度可见——固定 1 格 thumb 看不出在滚
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            area,
            &mut ScrollbarState::new(max_scroll + 1)
                .position(scroll)
                .viewport_content_length(visible.min(u16::MAX as usize)),
        );
    }
}

/// 空会话欢迎屏：logo + 提示键位（替代旧的首行系统提示）
fn draw_welcome(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let dim = Style::default().fg(theme.system);
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);

    let mut lines: Vec<Line> = LOGO.iter().map(|row| Line::styled(*row, accent)).collect();
    lines.push(Line::from(""));
    let strings = app.strings();
    lines.push(Line::styled(strings.welcome_tagline, dim));
    lines.push(Line::from(""));
    lines.push(Line::styled(strings.welcome_hint1, dim));
    let hint = strings
        .welcome_hint2
        .replace("Ctrl+O", &app.ui.binding("sessions").to_uppercase())
        .replace(
            "F1 ",
            &format!("{} ", app.ui.binding("help").to_uppercase()),
        );
    lines.push(Line::styled(hint, dim));
    if area.height >= 14 {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            format!(
                "{} /chat  ·  {} /prompts  ·  {} /ui  ·  /keys",
                app.ui.binding("chat").to_uppercase(),
                app.ui.binding("prompts").to_uppercase(),
                app.ui.binding("settings").to_uppercase()
            ),
            accent,
        ));
    }

    let block = Block::new().padding(Padding::horizontal(2));
    let inner = block.inner(area);
    if (lines.len() as u16) > inner.height {
        return; // 窗口太矮：不硬塞
    }
    let y = inner.y + (inner.height - lines.len() as u16) / 2;
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(block)
            .alignment(ratatui::layout::Alignment::Center),
        Rect {
            y,
            height: inner.height.saturating_sub(y - inner.y),
            ..area
        },
    );
}

/// 聊天区右上角悬浮 todo 面板：会话有任务清单时才出现（j-ui 风格：标题 +
/// 右侧 完成数/总数 计数；条目 radio 标记、长条目折行悬挂缩进）。
/// 只覆盖聊天区的旧行（跟随底部时是历史内容），不遮挡输入与状态栏；
/// 窄终端（<50 列）不悬浮，避免大面积遮挡正文
fn draw_todo_panel(frame: &mut Frame, app: &mut App, chat: Rect) {
    let items = app.todo_items();
    if items.is_empty() || chat.width < 50 || chat.height < 8 {
        return;
    }
    let theme = app.theme();
    let dim = Style::default().fg(theme.system);

    let width = ((chat.width as u32 * 45 / 100).clamp(30, 44)) as u16;
    // 至多占聊天区高度一半，且 3..=10 行（按可视行计：长条目折行消耗多行）
    let max_rows = ((chat.height / 2).saturating_sub(2) as usize).clamp(3, 10);
    let lines = todo_panel_lines(
        &theme,
        &items,
        width.saturating_sub(2).max(1) as usize,
        max_rows,
        app.strings(),
    );
    let height = (lines.len() + 2) as u16; // +2 行边框
    let area = Rect {
        x: chat.right().saturating_sub(width + 1),
        y: chat.y + 1,
        width: width.min(chat.width),
        height: height.min(chat.height),
    };

    app.hits.todo = area;
    let done = items
        .iter()
        .filter(|i| matches!(i.status, TodoStatus::Done))
        .count();
    let title = Style::default().fg(theme.user).add_modifier(Modifier::BOLD);
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(Line::styled(
                    format!(" {} ", app.strings().todo_title),
                    title,
                ))
                .title(Line::styled(format!(" {}/{} ", done, items.len()), dim).right_aligned())
                .border_style(dim),
        ),
        area,
    );
}

/// 输入框文本区宽度：终端宽 − 左右边框 2 − 提示符 2
fn input_text_width(total_width: u16) -> usize {
    total_width.saturating_sub(4).max(1) as usize
}

/// 输入框总高度：可视行数 + footer 行 + 上下边框
fn input_box_height(input: &str, total_width: u16, limit: usize) -> u16 {
    let rows = crate::app::input_layout(input, input_text_width(total_width)).len();
    rows.clamp(1, limit.clamp(1, 16)) as u16 + 3
}

/// 输入框顶边框右侧的上下文预算标签（`✦ 48K`）；0 = 未知 → 不显示
pub(crate) fn budget_label(budget: u64) -> Option<String> {
    (budget > 0).then(|| format!("✦ {}K", (budget / 1000).max(1)))
}

/// 顶边框左侧的上下文占用百分比（无 usage 数据 → 不显示）
fn percent_label(percent: Option<u16>) -> Option<String> {
    percent.map(|p| format!("{p}%"))
}

struct Footer<'a> {
    hint: &'a str,
    spinner: Option<char>,
    workdir: &'a str,
    branch: Option<&'a str>,
    dirty: Option<usize>,
    send_hint: &'a str,
}

/// 输入框内底部 footer 行（Codex 风格）：
/// `● 模型  ~/目录  ⎇ 分支 *N` + 右对齐的发送提示。
/// 空闲圆点 / 运行中旋转指示器；超宽时依次丢目录 → 分支 → 截断模型文本
fn footer_line(theme: &Theme, footer: Footer<'_>, width: usize) -> Line<'static> {
    let Footer {
        hint,
        spinner,
        workdir,
        branch,
        dirty,
        send_hint,
    } = footer;
    let dim = Style::default().fg(theme.system);
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let branch_style = Style::default().fg(theme.tool);

    let send = format!(" {send_hint}");
    let send_w = display_width(&send);
    let dot = spinner.unwrap_or('●');
    let model = format!("{dot} {hint}");
    let model_w = display_width(&model);
    let wd_seg = (!workdir.is_empty()).then(|| format!("  {workdir}"));
    let br_seg = branch.map(|b| {
        let tail = dirty.map(|n| format!(" *{n}")).unwrap_or_default();
        format!("  ⎇ {b}{tail}")
    });
    let seg_w = |seg: &Option<String>| seg.as_deref().map(display_width).unwrap_or(0);

    // 逐级降级：全量 → 去目录 → 去分支 → 截断模型
    let full = model_w + send_w + seg_w(&wd_seg) + seg_w(&br_seg);
    let no_wd = model_w + send_w + seg_w(&br_seg);
    let (keep_wd, keep_br, mut used) = if full <= width {
        (true, true, full)
    } else if no_wd <= width {
        (false, true, no_wd)
    } else {
        (false, false, model_w + send_w)
    };

    let mut model = model;
    if used > width {
        // 发送提示占位后放不下：模型文本截断（… 结尾）
        let budget = width.saturating_sub(send_w);
        if budget > 1 {
            model = format!("{}…", truncate_to_width(&model, budget - 1));
            used = display_width(&model) + send_w;
        } else {
            // 连发送提示都放不下：只画截断后的模型
            return Line::from(vec![Span::styled(truncate_to_width(&model, width), accent)]);
        }
    }

    let mut spans = vec![Span::styled(model, accent)];
    if keep_wd && let Some(segment) = wd_seg {
        spans.push(Span::styled(segment, dim));
    }
    if keep_br && let Some(segment) = br_seg {
        spans.push(Span::styled(segment, branch_style));
    }
    // 右对齐发送提示：中间补空格
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    spans.push(Span::styled(send, dim));
    Line::from(spans)
}

/// todo 面板内容行：条目带 ◉/○/✓ 标记，长条目折行并 2 列悬挂缩进；
/// 超出 max_rows 预算时放不下的条目截断为首行 + …，溢出行给出剩余计数
fn todo_panel_lines(
    theme: &Theme,
    items: &[baiji_harness::TodoItem],
    inner_width: usize,
    max_rows: usize,
    strings: &Strings,
) -> Vec<Line<'static>> {
    let dim = Style::default().fg(theme.system);
    // 文本预算：标记 2 列 + 边距
    let text_budget = inner_width.saturating_sub(4).max(1);
    let mut lines: Vec<Line> = Vec::new();
    let mut rows_used = 0usize;
    let mut shown = 0usize;
    for (i, item) in items.iter().enumerate() {
        let (mark, style, content_style) = match item.status {
            TodoStatus::Pending => ("○", dim, Style::default().fg(theme.assistant)),
            TodoStatus::InProgress => (
                "◉",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
                Style::default().fg(theme.user),
            ),
            TodoStatus::Done => ("✓", dim, dim.add_modifier(Modifier::CROSSED_OUT)),
        };
        let child = item.parent_id.map(|p| format!("↳ #{p} {}", item.content));
        let wrapped =
            wrap_by_width_indented(child.as_deref().unwrap_or(&item.content), text_budget, "  ");
        let need = wrapped.len();
        // 后面还有条目时预留 1 行给溢出提示
        let reserve = usize::from(i + 1 < items.len());
        if rows_used + need + reserve > max_rows {
            // 放不下整条：恰剩 1 行余地时截断为首行 + …
            if rows_used + 1 + reserve <= max_rows && need > 0 {
                let first = format!(
                    "{}…",
                    truncate_to_width(&wrapped[0], text_budget.saturating_sub(1))
                );
                lines.push(Line::from(vec![
                    Span::styled(format!("{mark} "), style),
                    Span::styled(first, content_style),
                ]));
                rows_used += 1;
            }
            break;
        }
        for (r, row) in wrapped.into_iter().enumerate() {
            if r == 0 {
                lines.push(Line::from(vec![
                    Span::styled(format!("{mark} "), style),
                    Span::styled(row, content_style),
                ]));
            } else {
                // 续行已带 2 列悬挂缩进，无标记样式
                lines.push(Line::from(Span::raw(row)));
            }
        }
        rows_used += need;
        shown += 1;
    }
    if shown < items.len() && rows_used < max_rows {
        lines.push(Line::styled(
            crate::i18n::fill(strings.todo_overflow_tpl, &[&(items.len() - shown)]),
            dim,
        ));
    }
    lines
}

/// 输入框：圆角边框 + `> ` 提示符（续行 2 列缩进对齐）。
/// 顶边框左侧挂 ctx 占用百分比（运行/计划通知跟在其后），右侧挂上下文预算；
/// 框内底部 footer 行挂 模型·目录·分支（Codex 风格）。
/// 多行内容按显示宽度折行，超过 8 行时滚动并保持光标可见；真实终端光标落在编辑位置。
/// 单行 `/` 命令输入态在文本后以灰色 ghost 展示首个匹配命令的余下部分（Tab 接受）；
/// ≥5 行粘贴的占位符高亮显示；运行中边框转强调色
fn draw_input(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme();
    let dim = Style::default().fg(theme.system);
    let accent = Style::default().fg(theme.accent);
    let running = app.agent_running();

    let mut block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(if running { accent } else { dim });
    // 顶边框：左 ctx 百分比 + 运行/计划通知，右上下文预算
    if let Some(pct) = percent_label(app.context_percent()) {
        block = block.title_top(Line::styled(format!(" {pct} "), dim));
    }
    if running {
        block = block.title_top(Line::styled(app.strings().input_running_title, accent));
    } else if app.plan_mode() {
        // 计划模式静态指示：非运行态才与百分比共存（运行态已有 steering 提示）
        let tip = if app.awaiting_plan() {
            app.strings().input_plan_await_title
        } else {
            app.strings().input_plan_title
        };
        block = block.title_top(Line::styled(tip, accent));
    }
    if let Some(budget) = budget_label(app.context_budget()) {
        block = block.title_top(Line::styled(format!(" {budget} "), dim).right_aligned());
    }
    let inner = block.inner(area);
    let width = input_text_width(area.width);
    // 最后一行留给 footer（模型·目录·分支）
    let visible = (inner.height as usize).saturating_sub(1).max(1);

    let prompt_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let text = app.input().to_string();
    let rows = crate::app::input_layout(&text, width);
    let (cursor_row, cursor_col) =
        crate::app::input_cursor(&text, &rows, app.input_buffer().cursor());

    // 视口：光标越出时最小幅度滚动（保持稳定，不随每次移动跳动）
    let mut top = app.input_scroll().min(rows.len().saturating_sub(visible));
    if cursor_row < top {
        top = cursor_row;
    } else if cursor_row >= top + visible {
        top = cursor_row + 1 - visible;
    }
    app.set_input_view(top, width);
    app.hits.composer = Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    };

    let placeholders = app.input_buffer().placeholder_ranges();
    let token_style = Style::default().fg(theme.tool).add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line> = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(top).take(visible) {
        let mut spans = vec![if i == 0 {
            Span::styled("> ", prompt_style)
        } else {
            Span::raw("  ")
        }];
        if text.is_empty() {
            spans.push(Span::styled(app.strings().input_placeholder, dim));
        }
        // 行内按占位符区间切段：占位符高亮，其余原样
        let mut pos = row.start;
        for &(start, end) in &placeholders {
            if end <= pos || start >= row.end {
                continue;
            }
            let (s, e) = (start.max(pos), end.min(row.end));
            if s > pos {
                spans.push(Span::raw(text[pos..s].to_string()));
            }
            spans.push(Span::styled(text[s..e].to_string(), token_style));
            pos = e;
        }
        if pos < row.end {
            spans.push(Span::raw(text[pos..row.end].to_string()));
        }
        // 单行命令输入态：ghost 紧跟已输入文本（颜色边界即补全起点）
        if i + 1 == rows.len() && rows.len() == 1 {
            let used = crate::app::input_display_width(&text);
            if let Some(ghost) = input_ghost(app, &text, width.saturating_sub(used + 1)) {
                spans.push(Span::styled(ghost, dim));
            }
        }
        lines.push(Line::from(spans));
    }
    // 框内底部 footer 行：模型（运行中圆点变旋转指示器）· 目录 · 分支 + 发送提示
    lines.push(footer_line(
        &theme,
        Footer {
            hint: &app.hint(),
            spinner: running.then(|| spinner(app.frame())),
            workdir: &app.workdir_display(),
            branch: app.git_branch(),
            dirty: app.git_dirty(),
            send_hint: app.strings().input_send_hint,
        },
        inner.width.max(1) as usize,
    ));
    frame.render_widget(Paragraph::new(lines).block(block), area);

    // 覆盖层打开时光标交给覆盖层（不显示 = ratatui 隐藏光标）
    if !app.overlay_active() && inner.width > 0 && inner.height > 0 {
        let x = inner.x + (2 + cursor_col).min(inner.width.saturating_sub(1) as usize) as u16;
        let y = inner.y + (cursor_row - top).min(visible - 1) as u16;
        frame.set_cursor_position(ratatui::layout::Position::new(x, y));
    }
}

/// 输入框灰色补全文本：
/// - 裸 `/`：全部命令清单（静态 + 外部 agent），宽度内尽量多列、超限 …
/// - `/前缀`：首个匹配命令的余下部分（紧跟已输入文本，无分隔）
fn input_ghost(app: &App, input: &str, budget: usize) -> Option<String> {
    if !input.starts_with('/') {
        return None;
    }
    if input == "/" {
        let names = app.command_names();
        if names.is_empty() || budget < 8 {
            return None;
        }
        let mut line = String::new();
        let mut used = 0usize;
        for name in names {
            let extra = if line.is_empty() {
                name.len()
            } else {
                name.len() + 1
            };
            if used + extra > budget.saturating_sub(1) {
                line.push_str(" …");
                break;
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&name);
            used += extra;
        }
        return (!line.is_empty()).then_some(line);
    }
    ghost_remainder(app, input)
}

/// ghost 补全的可见部分：完整 "/name " 去掉已输入前缀（大小写不敏感比较，
/// 命令名是 ASCII，按字节切片安全）
fn ghost_remainder(app: &App, typed: &str) -> Option<String> {
    let (name, _) = app.slash_ghost()?;
    let full = format!("/{name} ");
    full.get(..typed.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(typed))
        .map(|_| full[typed.len()..].to_string())
}

/// 本地变更审查与反向操作确认，按当前文件和终端宽度复用折行结果。
fn draw_changes(frame: &mut Frame, app: &mut App) {
    let theme = app.theme();
    let strings = *app.strings();
    let Some(panel) = app.changes.as_mut() else {
        return;
    };
    let s = strings.lang.changes();
    let files = panel.set.files();
    let popup = centered_rect(frame.area(), 94, 88);
    let blocked = !panel.set.can_restore();
    let warn = Style::default()
        .fg(theme.error)
        .add_modifier(Modifier::BOLD);
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let border = if blocked || panel.reverse {
        warn
    } else {
        accent
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(format!(" {} ", crate::markdown::sanitize(&panel.title)))
        .border_style(border);
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    let width = inner.width.max(1) as usize;
    let keys = if panel.reverse && blocked {
        s.blocked_keys
    } else if panel.reverse {
        s.confirm_keys
    } else {
        s.review_keys
    };
    let keys = wrap_by_width(keys, width);
    let message = if panel.set.incomplete() {
        s.expired
    } else if blocked {
        s.conflict
    } else {
        ""
    };
    let notices = if message.is_empty() {
        Vec::new()
    } else {
        wrap_by_width(message, width)
    };
    let [paths, details, warning, footer] = Layout::vertical([
        Constraint::Length((files.len() as u16).min(6).min((inner.height / 3).max(1))),
        Constraint::Min(1),
        Constraint::Length(notices.len() as u16),
        Constraint::Length(keys.len() as u16),
    ])
    .areas(inner);
    let items = files.iter().enumerate().map(|(i, file)| {
        let (action, style) = if file.created() && panel.reverse && !panel.set.is_redo() {
            (s.remove, warn)
        } else if file.created() {
            (s.created, Style::default().fg(theme.diff_add))
        } else {
            (s.edited, Style::default().fg(theme.code))
        };
        let status = if file.conflict() { "! " } else { "" };
        ListItem::new(Line::from(vec![
            Span::styled(
                format!("{status}{}  {action}  ", i + 1),
                if file.conflict() { warn } else { style },
            ),
            Span::raw(crate::markdown::sanitize(file.path())),
        ]))
    });
    let list = List::new(items).highlight_symbol("▸ ").highlight_style(
        Style::default()
            .bg(theme.highlight)
            .add_modifier(Modifier::BOLD),
    );
    let mut state = ListState::default().with_selected(Some(panel.selected));
    frame.render_stateful_widget(list, paths, &mut state);
    if panel.rendered.as_ref().is_some_and(|(w, _)| *w != width) {
        panel.rendered = None;
    }
    let (_, rows) = panel.rendered.get_or_insert_with(|| {
        (
            width,
            crate::diff::render(
                &panel.view,
                width,
                &theme,
                &strings,
                crate::diff::DiffStyle { wrap: true },
            ),
        )
    });
    panel.page = usize::from(details.height.max(1));
    panel.max = rows.len().saturating_sub(panel.page);
    panel.scroll = panel.scroll.min(panel.max);
    let visible = rows[panel.scroll..(panel.scroll + panel.page).min(rows.len())].to_vec();
    frame.render_widget(Paragraph::new(visible), details);
    frame.render_widget(Paragraph::new(notices.join("\n")).style(warn), warning);
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
}

/// 命令输入态时右侧临时换成 ghost 命令的用法说明
fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme();
    let dim = Style::default().fg(theme.system);
    let active = Style::default().fg(theme.accent);
    let (left, style) = if app.agent_running() {
        (
            format!("{} {}", spinner(app.frame()), app.status_left()),
            active,
        )
    } else if !app.images.batch.is_empty() {
        (
            format!(
                "{}  ·  F4",
                app.strings()
                    .lang
                    .image_count(app.images.batch.items().len())
            ),
            active,
        )
    } else {
        (app.strings().status_ready.to_string(), dim)
    };
    let right = match app.slash_ghost() {
        Some((_, usage)) => usage.to_string(),
        None => app.argument_hint().unwrap_or_else(|| app.status_right()),
    };
    // Keep the activity legible first. Give unused cells to session details
    // and hints instead of losing half a narrow terminal to the ready label.
    let width = usize::from(area.width);
    let used = display_width(&left).min(width);
    let available = width.saturating_sub(used + 2);
    let left = crate::tool_display::truncate_end_display(&left, used);
    let right = crate::tool_display::truncate_middle_display(&right, available);
    let gap = width.saturating_sub(display_width(&left) + display_width(&right));
    let line = Line::from(vec![
        Span::styled(left, style),
        Span::raw(" ".repeat(gap)),
        Span::styled(right, dim),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_permissions(frame: &mut Frame, app: &mut App) {
    let theme = app.theme();
    let pending = app.pending_confirm().is_some();
    let words = app.strings().lang.commands();
    let Some(panel) = &mut app.permissions_panel else {
        return;
    };
    let area = centered_rect(frame.area(), 92, 82);
    let accent = Style::default()
        .fg(if panel.confirming() {
            theme.error
        } else {
            theme.accent
        })
        .add_modifier(Modifier::BOLD);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(accent)
        .title(format!(" {} ", panel.title));
    let inner = block.inner(area);
    let width = usize::from(inner.width.max(1));
    let body = wrap_by_width(&panel.body, width);
    let help = if pending && !panel.from_approval {
        words.approval
    } else {
        panel.keys
    };
    let keys = wrap_by_width(help, width);
    let [view, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(keys.len().min(3) as u16),
    ])
    .areas(inner);
    panel.height = usize::from(view.height.max(1));
    panel.max = body.len().saturating_sub(panel.height);
    panel.scroll = panel.scroll.min(panel.max);
    let visible = body[panel.scroll..(panel.scroll + panel.height).min(body.len())].join("\n");
    frame.render_widget(Clear, area);
    frame.render_widget(
        block.title_bottom(format!(" {}/{} ", panel.scroll + 1, panel.max + 1)),
        area,
    );
    frame.render_widget(Paragraph::new(visible), view);
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
}

/// HITL 确认对话框：居中弹窗，完整展示待执行内容（按显示宽度折行）——
/// bash 命令原文（保留换行）/ edit·write 的完整 diff（不截断）/ 其它工具 pretty JSON。
/// 放不下时明确标出被隐藏的行数——用户不会在不知情的情况下批准看不到的内容。
fn draw_confirm(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme();
    let strings = *app.strings();
    let control = app.approval_command();
    let confirm_keys = if app.pending_confirm().is_some_and(|p| p.reason.is_some()) {
        strings
            .lang
            .permission(crate::i18n::permissions::Word::OnlyOnce)
    } else if app.verifying() {
        strings.lang.verification().approve
    } else {
        strings.confirm_keys
    };
    let Some(pending) = app.pending_confirm_mut() else {
        return;
    };
    let popup = centered_rect(area, 90, 70);
    let inner_width = popup.width.saturating_sub(2).max(1) as usize;
    let warn = Style::default()
        .fg(theme.error)
        .add_modifier(Modifier::BOLD);

    // 正文上方的标题与附注行（每条一行）；新增附注（如升级确认的原因）在此 push 即可，
    // 正文高度自动让出
    let mut lines = vec![Line::styled(
        crate::i18n::fill(strings.confirm_warn_tpl, &[&pending.tool_name]),
        warn,
    )];
    if let Some((index, total)) = pending.edit_group {
        lines.push(Line::styled(
            strings.lang.edit_group(index, total),
            Style::default().fg(theme.accent),
        ));
    }
    if pending.background {
        lines.push(Line::styled(
            format!("↳ {}", strings.confirm_bg_note),
            Style::default().fg(theme.accent),
        ));
    }
    // 升级原因（不可逆命令）：逐行折行展示，`a` 在这里只算本次允许
    if let Some(reason) = &pending.reason {
        lines.push(Line::styled(strings.confirm_reason_title.to_string(), warn));
        for line in reason.lines().filter(|l| !l.trim().is_empty()) {
            for row in wrap_by_width(&format!("  {line}"), inner_width) {
                lines.push(Line::styled(row, Style::default().fg(theme.error)));
            }
        }
    }

    // 折行可能较贵，只在宽度改变时重新生成正文。每帧只复制可见部分。
    if pending
        .rendered
        .as_ref()
        .is_none_or(|(width, _)| *width != inner_width)
    {
        let body: Vec<Line<'static>> = match &pending.body {
            ConfirmBody::Text(text) => wrap_by_width(text, inner_width)
                .into_iter()
                .map(Line::raw)
                .collect(),
            ConfirmBody::Diff(view) => crate::diff::render(
                view,
                inner_width,
                &theme,
                &strings,
                crate::diff::DiffStyle { wrap: true },
            ),
        };
        pending.rendered = Some((inner_width, body));
    }
    let (_, body) = pending.rendered.as_ref().unwrap();
    // 边框 2 行 + 标题/附注行 + 操作提示行
    let body_height = (popup.height as usize).saturating_sub(2 + lines.len() + 1);
    let total = body.len();
    let page = if total > body_height {
        body_height.saturating_sub(1)
    } else {
        body_height
    };
    pending.page = page.max(1);
    pending.max_scroll = total.saturating_sub(pending.page);
    pending.scroll = pending.scroll.min(pending.max_scroll);
    let end = (pending.scroll + page).min(total);
    lines.extend_from_slice(&body[pending.scroll..end]);
    if total > body_height {
        lines.push(Line::styled(
            crate::i18n::fill(
                strings.confirm_hidden_tpl,
                &[&(pending.scroll + 1), &end, &total],
            ),
            warn,
        ));
    }
    let scopes = strings
        .lang
        .permission(crate::i18n::permissions::Word::ScopeKeys);
    let keys = control.unwrap_or_else(|| format!("{confirm_keys} · {scopes} · /pause /stop"));
    lines.push(Line::styled(crate::markdown::sanitize(&keys), warn));

    let widget = Paragraph::new(lines).block(
        Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(strings.confirm_title)
            .border_style(Style::default().fg(theme.error)),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(widget, popup);
}

/// 按终端显示宽度硬折行（CJK 占 2 列；制表符按 4 列；控制字符显示为 `?`，
/// 防止转义序列篡改弹窗内容）。续行无缩进
fn wrap_by_width(text: &str, width: usize) -> Vec<String> {
    wrap_by_width_indented(text, width, "")
}

/// 同 [`wrap_by_width`]，但续行带固定缩进（工具 `⎿` 结果行的悬挂缩进）
fn wrap_by_width_indented(text: &str, width: usize, cont: &str) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let cont_width: usize = cont.chars().map(|c| c.width().unwrap_or(0)).sum();
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut line = String::new();
        let mut used = 0;
        for c in raw.chars() {
            let (c, w) = match c {
                '\t' => (' ', 4),
                c if c.is_control() => ('?', 1),
                c => (c, c.width().unwrap_or(0)),
            };
            if used + w > width && !line.is_empty() {
                out.push(std::mem::take(&mut line));
                line.push_str(cont);
                used = cont_width;
            }
            if c == ' ' && w == 4 {
                line.push_str("    ");
            } else {
                line.push(c);
            }
            used += w;
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// 字符串的终端显示宽度（CJK 计 2 列）
fn display_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    s.width()
}

/// 按显示宽度截断（超预算时以 … 结尾，保证结果宽度 ≤ budget）
fn truncate_to_width(s: &str, budget: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if budget == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget.saturating_sub(1) {
            return format!("{out}…");
        }
        out.push(c);
        used += w;
    }
    out
}

/// 会话选择器：居中 overlay
fn draw_picker(frame: &mut Frame, app: &App, rows: Vec<String>) {
    let theme = app.theme();
    let Some(picker) = app.picker() else { return };
    let strings = app.strings();
    let area = centered_rect(frame.area(), 92, 80);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(crate::markdown::sanitize(&picker.title(strings)))
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(area);
    let footer = crate::markdown::sanitize(&picker.footer(strings));
    let width = usize::from(inner.width.max(1));
    let help = wrap_by_width(&footer, width);
    let details = if picker.note.is_empty() {
        vec![]
    } else {
        picker
            .note
            .lines()
            .flat_map(|line| wrap_by_width(&crate::markdown::sanitize(line), width))
            .collect()
    };
    let [list_area, notes, keys] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(details.len().min(7) as u16),
        Constraint::Length(help.len().min(4) as u16),
    ])
    .areas(inner);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(help.join("\n")).style(Style::default().fg(theme.system)),
        keys,
    );
    frame.render_widget(
        Paragraph::new(details.join("\n")).style(Style::default().fg(theme.accent)),
        notes,
    );
    if rows.is_empty() {
        frame.render_widget(Paragraph::new(strings.picker_empty), list_area);
        return;
    }

    let items: Vec<ListItem> = rows
        .into_iter()
        .map(|row| ListItem::new(Line::from(row)))
        .collect();
    let list = List::new(items).highlight_style(
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );

    let mut state = ListState::default();
    state.select(Some(picker.selected));
    frame.render_stateful_widget(list, list_area, &mut state);
}

/// 配置向导 overlay：列表步骤居中列表，输入步骤居中对话框
fn draw_wizard(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let Some(title) = app.wizard_title() else {
        return;
    };

    match app.wizard_rows() {
        Some(rows) => {
            let area = centered_rect(frame.area(), 75, 65);
            let items: Vec<ListItem> = rows
                .iter()
                .map(|row| ListItem::new(Line::from(row.as_str())))
                .collect();
            let list = List::new(items)
                .block(
                    Block::new()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .title(format!(" {title} "))
                        .border_style(Style::default().fg(theme.accent)),
                )
                .highlight_style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                );
            frame.render_widget(Clear, area);
            let mut state = ListState::default();
            state.select(Some(app.wizard_selected()));
            frame.render_stateful_widget(list, area, &mut state);
        }
        None => {
            // 输入步骤：对话框 + 提示
            let area = centered_rect(frame.area(), 70, 18);
            let Some(prompt) = app.wizard_input_prompt() else {
                return;
            };
            let Some(line) = app.wizard_input_line(area.width.saturating_sub(2) as usize) else {
                return;
            };
            let paragraph = Paragraph::new(vec![
                Line::styled(prompt.clone(), Style::default().fg(theme.tool)),
                Line::from(line),
            ])
            .block(
                Block::new()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title(format!(" {title} "))
                    .border_style(Style::default().fg(theme.accent)),
            );
            frame.render_widget(Clear, area);
            frame.render_widget(paragraph, area);
        }
    }
}

/// 居中矩形（百分比宽高）
fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let popup = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);

    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(popup[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wrap_by_width_keeps_everything() {
        // 长命令不丢内容：折行后拼回等于原文
        let command = format!("echo start && {} && rm -rf ./important", "x".repeat(300));
        let wrapped = wrap_by_width(&command, 40);
        assert!(wrapped.len() > 1);
        assert_eq!(wrapped.concat(), command);

        // CJK 按 2 列计宽
        assert_eq!(wrap_by_width("你好世界", 4), vec!["你好", "世界"]);
        // 空行保留（代码块里的空行不能丢）
        assert_eq!(wrap_by_width("a\n\nb", 80), vec!["a", "", "b"]);
        // 多行命令保留换行；控制字符被中和
        assert_eq!(wrap_by_width("a\nb\u{1b}[2J", 80), vec!["a", "b?[2J"]);
    }

    #[test]
    fn test_wrap_indented_continuation() {
        // 首行无缩进，续行带 2 列悬挂缩进
        let wrapped = wrap_by_width_indented("⎿ abcdefghijklmn", 10, "  ");
        assert_eq!(wrapped[0], "⎿ abcdefgh");
        assert_eq!(wrapped[1], "  ijklmn");
    }

    #[test]
    fn test_truncate_to_width() {
        assert_eq!(truncate_to_width("hello", 10), "hello");
        assert_eq!(truncate_to_width("hello", 4), "hel…");
        // CJK 按显示宽度计
        assert_eq!(truncate_to_width("你好世界", 5), "你好…");
        assert_eq!(truncate_to_width("anything", 0), "");
    }

    #[test]
    fn test_display_width_cjk() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("你好"), 4);
    }

    #[test]
    fn test_chat_cache_reuse_and_invalidation() {
        let dark = Theme::dark();
        let strings = Strings::en();
        let mut cache = ChatHistory::default();
        cache.push(ChatLine::user("hi"));
        cache.push(ChatLine::assistant("**a** b"));
        cache.sync(40, &dark, &strings, "", "");
        // 用户行 + 组间空行 + 助手行
        assert_eq!(cache.total_rows(), 3);
        let rendered = cache.entries[1].rows.as_ptr();

        // 追加条目：已有条目不重渲染（同一份缓存行）
        cache.push(ChatLine::Tool("● read(a.rs)".into()));
        cache.push(ChatLine::Tool("⎿ 10 lines".into()));
        cache.sync(40, &dark, &strings, "", "");
        assert_eq!(cache.entries[1].rows.as_ptr(), rendered);
        // 同组（工具）之间不插空行
        assert_eq!(cache.total_rows(), 6);
        assert_eq!(cache.window(0, 100).len(), cache.total_rows());

        // 原地修改：只有该条重渲染
        *cache.get_mut(2).unwrap() = ChatLine::Tool("● read(b.rs)".into());
        cache.sync(40, &dark, &strings, "", "");
        assert_eq!(cache.entries[1].rows.as_ptr(), rendered);
        let text: String = cache.entries[2].rows[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(text.contains("b.rs"));

        // 换肤：整体失效，样式跟随新主题
        let light = Theme::light();
        cache.sync(40, &light, &strings, "", "");
        assert_eq!(cache.entries[1].rows[0].spans[0].style.fg, Some(light.user));

        // 缩窄：重新折行
        cache.push(ChatLine::assistant("one two three four five six"));
        cache.sync(40, &light, &strings, "", "");
        assert_eq!(cache.entries[4].rows.len(), 1);
        cache.sync(10, &light, &strings, "", "");
        assert!(cache.entries[4].rows.len() > 1);

        // 清空后重建（会话切换）：条目截断
        cache.clear();
        cache.push(ChatLine::user("hi"));
        cache.sync(10, &light, &strings, "", "");
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.total_rows(), 1);
    }

    #[test]
    fn indexed_windows_match_slices_after_insert_resize_and_stream_reset() {
        let mut history = ChatHistory::default();
        history.push(ChatLine::user("first"));
        history.push(ChatLine::assistant(
            "first **paragraph**\n\n- bullet one\n- bullet two",
        ));
        history.push(ChatLine::Tool("● read(a.rs)".into()));
        history.push(ChatLine::System("done".into()));
        let theme = Theme::dark();
        let strings = Strings::en();
        for (width, stream) in [
            (42, ""),
            (42, "stream\n\n- partial"),
            (16, ""),
            (16, "replacement"),
        ] {
            history.sync(width, &theme, &strings, "", stream);
            let mut expected = Vec::new();
            let mut previous = None;
            for item in history.iter() {
                if previous.is_some_and(|p| p != kind_of(item)) {
                    expected.push(Line::default());
                }
                expected.extend(entry_rows(item, width, &theme, &strings));
                previous = Some(kind_of(item));
            }
            if !stream.is_empty() {
                expected.push(Line::default());
                expected.extend(crate::markdown::render(stream, width, &theme));
            }
            assert_eq!(history.total_rows(), expected.len());
            for top in 0..=expected.len() {
                for height in [0, 1, 2, 6, 40] {
                    assert_eq!(
                        history.window(top, height),
                        &expected[top..(top + height).min(expected.len())]
                    );
                }
            }
            if width == 42 && stream.is_empty() {
                history.insert(3, ChatLine::Tool("⎿ ok".into()));
            }
        }
    }

    #[test]
    fn evicted_history_keeps_all_positions_and_repaints_after_changes() {
        let mut history = ChatHistory::default();
        let theme = Theme::dark();
        let strings = Strings::en();
        let block = "row abcdefghijklmnopqrstuvwxyz\n".repeat(300);
        for i in 0..300 {
            history.push(ChatLine::System(format!("item-{i}\n{block}end-{i}")));
        }
        history.sync(50, &theme, &strings, "", "");
        assert!(history.entries[0].rows.is_empty());
        let last_id = history.group(299);
        let last = history.row_of(last_id).unwrap();
        for _ in 0..2 {
            assert_eq!(history.window(0, 1)[0].to_string(), "item-0");
            assert_eq!(history.window(last, 1)[0].to_string(), "item-299");
            assert_eq!(history.group_at(last), Some(last_id));
            assert!(history.cached_bytes <= ChatHistory::CACHE_BYTES);
        }
        history.insert(1, ChatLine::System("inserted".into()));
        history.sync(50, &theme, &strings, "", "");
        assert_eq!(history.row_of(last_id), Some(last + 1));
        assert_eq!(history.window(last + 1, 1)[0].to_string(), "item-299");
        assert_eq!(
            history.cached_bytes,
            history.cached.iter().map(|(_, n)| n).sum::<usize>()
        );
        history.toggle(history.group(0));
        history.sync(50, &theme, &strings, "", "");
        assert_eq!(history.window(1, 1)[0].to_string(), "inserted");
        history.clear();
        assert!(history.cached.is_empty() && history.cached_bytes == 0);
    }

    #[test]
    fn history_window_uses_full_width_offsets_beyond_u16() {
        let mut history = ChatHistory::default();
        history.push(ChatLine::System(format!("{}last", "x\n".repeat(65_540))));
        history.sync(30, &Theme::dark(), &Strings::en(), "", "");
        assert_eq!(history.total_rows(), 65541);
        assert_eq!(history.window(65540, 3)[0].to_string(), "last");
        assert!(history.cached_bytes <= ChatHistory::CACHE_BYTES);
        assert_eq!(history.window(0, 1)[0].to_string(), "x");
        assert_eq!(history.window(65540, 3)[0].to_string(), "last");
        assert_eq!(history.cached.len(), 1);
    }

    #[test]
    fn test_tool_rows_truncate_and_errors() {
        let theme = Theme::dark();
        let text = |lines: &[Line]| -> Vec<String> {
            lines
                .iter()
                .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                .collect()
        };
        // ● 行单行、中间省略，宽度不超
        let rows = tool_rows(&format!("● bash($ {}tail)", "a".repeat(100)), 30, &theme);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].width() <= 30);
        let row = &text(&rows)[0];
        assert!(
            row.starts_with("● bash($ a") && row.ends_with("tail)"),
            "{row}"
        );
        // 成功结果单行截断；失败结果折行至多 3 行
        let rows = tool_rows(&format!("⎿ {}", "b".repeat(100)), 30, &theme);
        assert_eq!(rows.len(), 1);
        assert!(text(&rows)[0].ends_with('…'));
        let rows = tool_rows(&format!("⎿ ✗ {}", "c".repeat(200)), 30, &theme);
        assert_eq!(rows.len(), 3);
        assert!(text(&rows)[2].ends_with('…'));
        assert_eq!(rows[0].style.fg, Some(theme.error));
        // 名字之外无括号：不画参数
        assert_eq!(text(&tool_rows("● now", 30, &theme)), vec!["● now"]);
    }

    #[test]
    fn test_pad_to_width() {
        assert_eq!(pad_to_width("ab", 5), "ab   ");
        // CJK 按显示宽度补
        assert_eq!(pad_to_width("你好", 6), "你好  ");
        assert_eq!(pad_to_width("abcdef", 3), "abcdef");
    }

    #[test]
    fn test_context_border_labels() {
        // 预算未知不显示；K 按千截断
        assert_eq!(budget_label(0), None);
        assert_eq!(budget_label(48_000).as_deref(), Some("✦ 48K"));
        assert_eq!(budget_label(16_384).as_deref(), Some("✦ 16K"));
        // 百分比：无数据不显示
        assert_eq!(percent_label(None), None);
        assert_eq!(percent_label(Some(2)).as_deref(), Some("2%"));
        assert_eq!(percent_label(Some(100)).as_deref(), Some("100%"));
    }

    #[test]
    fn review_footer_outside_git_without_a_directory_label() {
        let line = footer_line(
            &Theme::dark(),
            Footer {
                hint: "model",
                spinner: None,
                workdir: "",
                branch: None,
                dirty: None,
                send_hint: "send",
            },
            80,
        );
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.starts_with("● model"));
        assert!(text.ends_with("send"));
        assert!(!text.contains('⎇'));
    }

    #[test]
    fn test_footer_line_content_and_degradation() {
        let text_of =
            |line: &Line| -> String { line.spans.iter().map(|s| s.content.as_ref()).collect() };
        // 宽度足够：模型 + 目录 + 分支(含脏计数) + 右对齐发送提示
        let line = footer_line(
            &Theme::dark(),
            Footer {
                hint: "GLM · glm-4.7",
                spinner: None,
                workdir: "~/Code/proj",
                branch: Some("main"),
                dirty: Some(1),
                send_hint: "⏎ send",
            },
            80,
        );
        let text = text_of(&line);
        assert!(text.starts_with("● "), "空闲态圆点开头: {text}");
        assert!(text.contains("GLM · glm-4.7"));
        assert!(text.contains("~/Code/proj"));
        assert!(text.contains("⎇ main *1"));
        assert!(text.ends_with("⏎ send"), "发送提示右端对齐: {text}");
        assert!(display_width(&text) <= 80);
        // 运行中：圆点换旋转指示器
        let running = footer_line(
            &Theme::dark(),
            Footer {
                hint: "GLM · glm-4.7",
                spinner: Some('⠹'),
                workdir: "~/Code/proj",
                branch: Some("main"),
                dirty: None,
                send_hint: "⏎ send",
            },
            80,
        );
        assert!(running.spans[0].content.starts_with('⠹'));
        assert!(!text_of(&running).contains(" *"), "无脏计数时不显示 *N");
        // 窄终端先丢目录，模型/分支/发送提示保留
        let narrow = footer_line(
            &Theme::dark(),
            Footer {
                hint: "GLM · glm-4.7",
                spinner: None,
                workdir: "~/very/long/workdir/path",
                branch: Some("main"),
                dirty: Some(3),
                send_hint: "⏎ send",
            },
            40,
        );
        let text = text_of(&narrow);
        assert!(!text.contains("workdir"), "窄终端丢弃目录: {text}");
        assert!(text.contains("⎇ main *3"));
        assert!(text.ends_with("⏎ send"));
        assert!(display_width(&text) <= 40);
        // 极窄：只剩模型（截断）+ 发送提示，仍不超宽
        let tiny = footer_line(
            &Theme::dark(),
            Footer {
                hint: "GLM · glm-4.7",
                spinner: None,
                workdir: "~/x",
                branch: Some("main"),
                dirty: None,
                send_hint: "⏎ send",
            },
            16,
        );
        let text = text_of(&tiny);
        assert!(text.contains("GLM"), "模型始终保留: {text}");
        assert!(display_width(&text) <= 16);
    }

    #[test]
    fn test_input_box_height_includes_footer() {
        // 1 文本行 + 1 footer 行 + 2 边框
        let limit = baiji_app::config::UiConfig::default().input_rows;
        assert_eq!(input_box_height("", 80, limit as usize), 4);
        // 多行输入封顶：MAX_INPUT_ROWS + footer + 边框
        let long = "x\n".repeat(20);
        assert_eq!(
            input_box_height(long.trim_end(), 80, limit as usize),
            limit + 3
        );
    }

    #[test]
    fn test_todo_panel_lines_wrap_and_budget() {
        let strings = Strings::en();
        let item = |content: &str, status: TodoStatus| baiji_harness::TodoItem {
            parent_id: None,
            id: 0,
            content: content.to_string(),
            status,
            note: None,
        };
        // 折行 + 悬挂缩进：续行 2 列对齐文本列
        let items = vec![item(
            "Task 1: a very long todo line that must wrap here",
            TodoStatus::InProgress,
        )];
        let lines = todo_panel_lines(&Theme::dark(), &items, 30, 10, &strings);
        assert_eq!(lines.len(), 2, "长条目折成两行");
        assert_eq!(lines[0].spans[0].content, "◉ ", "进行中条目用实心 radio");
        assert!(
            lines[1].spans[0].content.starts_with("  "),
            "续行悬挂缩进: {:?}",
            lines[1].spans[0].content
        );
        assert_eq!(lines[1].spans[0].style.fg, None, "续行不带标记样式");
        // 预算：放不下的条目截断成首行…；溢出行给出剩余计数
        let items = vec![
            item("first", TodoStatus::Done),
            item("second", TodoStatus::Pending),
            item("third", TodoStatus::Pending),
        ];
        let lines = todo_panel_lines(&Theme::dark(), &items, 30, 2, &strings);
        let text_of = |l: &Line| -> String { l.spans.iter().map(|s| s.content.as_ref()).collect() };
        assert!(text_of(&lines[0]).contains("first"));
        assert!(text_of(&lines[0]).contains("✓"), "完成条目打勾");
        assert!(
            text_of(lines.iter().last().unwrap()).contains("+2"),
            "溢出行计数剩余条目: {:?}",
            text_of(lines.iter().last().unwrap())
        );
        assert!(lines.len() <= 2);
    }
}
