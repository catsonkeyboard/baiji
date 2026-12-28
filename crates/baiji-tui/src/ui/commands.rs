//! Command lookup and side answers are transient, never part of ChatHistory.
use super::*;
use crate::markdown::sanitize;
use baiji_app::side_question::Finish;

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let strings = *app.strings();
    let words = strings.lang.commands();
    let theme = app.theme();
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(theme.system);
    let pending = app.pending_confirm().is_some();
    if let Some(menu) = &mut app.menu {
        let help = menu.is_help();
        let area = centered_rect(frame.area(), 94, if help { 86 } else { 65 });
        let title = if help {
            crate::i18n::fill(strings.cmd_help_tpl, &[&words.groups[menu.category]])
        } else {
            words.arguments.to_owned()
        };
        let count = menu.matches().len();
        let position = if count == 0 { 0 } else { menu.selected + 1 };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(format!(" {title} · {position}/{count} "))
            .border_style(accent);
        let inner = block.inner(area);
        let width = usize::from(inner.width.max(1));
        let navigation = if pending {
            words.approval
        } else if help {
            words.navigation
        } else {
            words.arg_keys
        };
        let keys = wrap_by_width(navigation, width);
        let detail = menu
            .current()
            .map(|e| {
                let mut lines = wrap_by_width(&e.description, width);
                if !e.parameters.is_empty() {
                    lines.extend(wrap_by_width(&e.parameters, width));
                }
                lines
            })
            .unwrap_or_default();
        let extra = if help && inner.height >= 18 {
            wrap_by_width(strings.cmd_help_keys, width)
        } else {
            vec![]
        };
        let [search, list, description, shortcuts, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length((detail.len().min(4) as u16).min(inner.height / 4)),
            Constraint::Length(extra.len().min(4) as u16),
            Constraint::Length(keys.len().min(3) as u16),
        ])
        .areas(inner);
        menu.page = list.height.max(1) as usize;
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let (start, end) = menu.query.text().split_at(menu.query.cursor());
        let query = sanitize(&format!("{}  {start}▏{end}", words.search));
        frame.render_widget(Paragraph::new(query).style(accent), search);
        if count == 0 {
            frame.render_widget(Paragraph::new(words.empty).style(muted), list);
        } else {
            let col = if help { 15 } else { 22 }.min((width / 2).max(1));
            let rows = menu.matches().map(|entry| {
                let name =
                    crate::tool_display::truncate_middle_display(&sanitize(&entry.value), col);
                let pad = " ".repeat(col.saturating_sub(display_width(&name)) + 1);
                ListItem::new(Line::from(vec![
                    Span::styled(name, Style::default().fg(theme.user)),
                    Span::raw(pad),
                    Span::raw(sanitize(&entry.description)),
                ]))
            });
            let widget = List::new(rows)
                .highlight_style(accent.bg(theme.highlight))
                .highlight_symbol("▸ ");
            let mut state = ListState::default().with_selected(Some(menu.selected));
            frame.render_stateful_widget(widget, list, &mut state);
        }
        frame.render_widget(
            Paragraph::new(detail.join("\n")).style(Style::default().fg(theme.code)),
            description,
        );
        frame.render_widget(Paragraph::new(extra.join("\n")).style(muted), shortcuts);
        frame.render_widget(
            Paragraph::new(keys.join("\n")).style(if pending {
                Style::default().fg(theme.error)
            } else {
                accent
            }),
            footer,
        );
    }
    if let Some(panel) = &mut app.btw {
        let area = centered_rect(frame.area(), 90, 80);
        let title = crate::i18n::fill(words.btw_title, &[&panel.context_count]);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(format!(" {title} "))
            .border_style(accent);
        let inner = block.inner(area);
        let width = usize::from(inner.width.max(1));
        let caption = if pending {
            words.approval
        } else if panel.finish.is_none() {
            words.btw_loading
        } else {
            words.btw_close
        };
        let keys = wrap_by_width(caption, width);
        let [content, footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(keys.len().min(3) as u16),
        ])
        .areas(inner);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let mut body = wrap_by_width(&format!("› {}", panel.question), width)
            .into_iter()
            .map(|s| Line::styled(s, accent))
            .collect::<Vec<_>>();
        body.push(Line::default());
        body.extend(crate::markdown::render(&panel.answer, width, &theme));
        let notice = match panel.finish {
            Some(Finish::Failed) => Some(words.failed),
            Some(Finish::Timeout) => Some(words.timeout),
            Some(Finish::Truncated) => Some(words.truncated),
            _ => None,
        };
        if let Some(note) = notice {
            body.extend(
                wrap_by_width(note, width)
                    .into_iter()
                    .map(|s| Line::styled(s, Style::default().fg(theme.error))),
            );
        }
        panel.page = usize::from(content.height.max(1));
        panel.max = body.len().saturating_sub(panel.page);
        panel.offset = panel.offset.min(panel.max);
        let lines = body
            .into_iter()
            .skip(panel.offset)
            .take(panel.page)
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), content);
        frame.render_widget(
            Paragraph::new(keys.join("\n")).style(if pending {
                Style::default().fg(theme.error)
            } else {
                accent
            }),
            footer,
        );
    }
}
