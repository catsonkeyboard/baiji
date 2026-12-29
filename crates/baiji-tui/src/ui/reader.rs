use super::*;
use crate::{app::reader::TABS, i18n::reader::Word::*};
use ratatui::layout::Constraint::*;

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |v| lang.reader(v);
    let pending = app.pending_confirm().is_some();
    let terminal_clipboard = app.ui.clipboard == "terminal";
    let Some((p, history)) = app.reader_view() else {
        return;
    };
    let folded = |id| history.folded(id);
    let area = if frame.area().width >= 100 && frame.area().height >= 26 && !p.full {
        centered_rect(frame.area(), 94, 90)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let text = Style::default().fg(t.assistant);
    let dim = Style::default().fg(t.system);
    let active = accent.bg(t.highlight);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.accent))
        .title(Span::styled(
            format!(" {} · {} ", w(Title), w(p.tab)),
            accent,
        ));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    p.tabs.clear();
    p.list = Rect::default();
    p.detail = Rect::default();
    if inner.is_empty() {
        return;
    }
    let width = inner.width as usize;
    let action = if pending {
        Approval
    } else if p.confirm {
        if terminal_clipboard {
            TerminalConfirm
        } else {
            CopyConfirm
        }
    } else if p.loading() {
        Copying
    } else if p.editing {
        Editing
    } else if p.full {
        Reading
    } else {
        match p.tab {
            Code => CodeKeys,
            Prompts => PromptKeys,
            Keys => Shortcuts,
            _ => Browse,
        }
    };
    let keys = wrap_by_width(w(action), width);
    let [tabs, query, body, status, footer] = Layout::vertical([
        Length(1),
        Length(1),
        Min(1),
        Length(1),
        Length(keys.len().min(4) as u16),
    ])
    .areas(inner);
    let mut x = tabs.x;
    for (i, tab) in TABS.into_iter().enumerate() {
        let label = if width >= 58 {
            format!(" {} {} ", i + 1, w(tab))
        } else {
            format!(" {} ", i + 1)
        };
        let n = (display_width(&label) as u16).min(tabs.right().saturating_sub(x));
        let area = Rect {
            x,
            width: n,
            ..tabs
        };
        frame.render_widget(
            Paragraph::new(label).style(if p.tab == tab { active } else { dim }),
            area,
        );
        p.tabs.push((area, tab));
        x += n;
    }
    let count = if p.matches.is_empty() {
        0
    } else {
        p.selected + 1
    };
    let lead = format!("{count}/{}  {}  ", p.matches.len(), w(Filter));
    let value = if p.editing {
        preferences::editor(
            p.query.text(),
            p.query.cursor(),
            false,
            width.saturating_sub(display_width(&lead)).max(1),
        )
    } else {
        p.query.text().to_owned()
    };
    frame.render_widget(
        Paragraph::new(format!("{lead}{value}")).style(if p.editing { accent } else { dim }),
        query,
    );
    frame.render_widget(
        Paragraph::new(keys.join("\n")).style(if p.confirm || pending {
            Style::default().fg(t.tool).bold()
        } else {
            accent
        }),
        footer,
    );
    if p.matches.is_empty() {
        frame.render_widget(Paragraph::new(w(Empty)).style(dim), body);
        return;
    }
    let right = if p.full {
        body
    } else {
        let [list, detail] = if width >= 78 {
            Layout::horizontal([Percentage(36), Percentage(64)]).areas(body)
        } else {
            Layout::vertical([Percentage(34), Percentage(66)]).areas(body)
        };
        p.list = list;
        let height = list.height as usize;
        p.offset = (p.selected + 1)
            .saturating_sub(height)
            .min(p.matches.len().saturating_sub(height));
        let rows = p
            .matches
            .iter()
            .enumerate()
            .skip(p.offset)
            .take(height)
            .map(|(pos, &i)| {
                let item = &p.items[i];
                let summary = item
                    .text
                    .lines()
                    .find(|s| !s.trim().is_empty())
                    .unwrap_or_default();
                let snippet: String = summary.chars().take(list.width as usize).collect();
                let mark = if item.id.is_some_and(folded) {
                    "▸"
                } else if p.selected == pos {
                    "›"
                } else {
                    " "
                };
                let label = format!(
                    "{mark} {}  {}",
                    item.title,
                    crate::markdown::sanitize(&snippet)
                );
                Line::styled(
                    truncate_to_width(&label, list.width.saturating_sub(1) as usize),
                    if p.selected == pos { active } else { text },
                )
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(rows), list);
        detail
    };
    let [heading, detail] = Layout::vertical([Length(1), Min(1)]).areas(right);
    p.detail = detail;
    let gutter = if detail.width >= 20 { 7 } else { 0 };
    p.layout(
        (detail.width as usize).saturating_sub(gutter),
        detail.height as usize,
    );
    let item = p.current().unwrap();
    let prefix = if item.id.is_some_and(folded) {
        format!("{} · ", w(Folded))
    } else {
        String::new()
    };
    frame.render_widget(
        Paragraph::new(format!("{prefix}{}", item.title)).style(accent),
        heading,
    );
    let lines = p
        .rows
        .iter()
        .skip(p.scroll)
        .take(detail.height as usize)
        .map(|r| {
            let number = if gutter == 0 {
                String::new()
            } else if r.number == 0 {
                "       ".into()
            } else {
                format!("{:>6} ", r.number)
            };
            let style = if r.matched {
                active
            } else if matches!(item.kind, Code | Tool) {
                Style::default().fg(t.code)
            } else {
                text
            };
            Line::from(vec![
                Span::styled(number, dim),
                Span::styled(r.text.clone(), style),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), detail);
    let info = p.notice.or_else(|| {
        if item.cut {
            Some(Trimmed)
        } else if p.limited {
            Some(Limited)
        } else if item.kind == Tool {
            Some(ToolNote)
        } else {
            None
        }
    });
    let trailing = info.map(w).unwrap_or_default();
    let pos = (p.scroll + 1).min(p.rows.len());
    let hits = p
        .match_position()
        .map(|(n, total)| format!("n/N {n}/{total}  ·  "))
        .unwrap_or_default();
    let tag = format!(
        "{hits}{pos}/{}  ·  {}  {trailing}",
        p.rows.len(),
        crate::app::format_bytes(item.text.len() as u64)
    );
    frame.render_widget(
        Paragraph::new(tag).style(if p.notice.is_some() || item.cut {
            Style::default().fg(t.tool)
        } else {
            dim
        }),
        status,
    );
}
