//! Local context inspection and reference review. No disk or model access here.
use super::*;
use crate::app::references::Panel;

pub(super) fn draw(frame: &mut Frame, app: &mut App, chat: Rect) {
    let theme = app.theme();
    let strings = *app.strings();
    let pending = app.pending_confirm().is_some();
    let Some(panel) = app.reference_panel.as_mut() else {
        return;
    };
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent));
    let popup = centered_rect(frame.area(), 94, 86);
    let width = usize::from(popup.width.saturating_sub(2).max(1));
    let mut body = Vec::new();
    let mut title = strings.lang.context_title().to_owned();
    let mut keys = strings.lang.context_close(false);
    let mut active = None;
    let (scroll, page, max) = match panel {
        Panel::Loading(_) => {
            let status = Rect {
                y: chat.bottom().saturating_sub(1),
                height: chat.height.min(1),
                ..chat
            };
            frame.render_widget(Clear, status);
            frame.render_widget(Paragraph::new(strings.refs_loading).style(accent), status);
            return;
        }
        Panel::Paths {
            matches,
            selected,
            marked,
        } => {
            let height = (matches.choices.len().min(7) as u16 + 2).min(chat.height);
            let popup = Rect {
                y: chat.bottom().saturating_sub(height),
                height,
                ..chat
            };
            let mut list = ListState::default().with_selected(Some(*selected));
            let rows = matches.choices.iter().enumerate().map(|(i, path)| {
                let mark = if marked.contains(&i) { "[x]" } else { "[ ]" };
                let recent = if i < matches.recent { "↺ " } else { "" };
                ListItem::new(format!("{mark} {recent}{path}{}", matches.suffix))
            });
            let widget = List::new(rows)
                .block(block.title(format!(
                    " {}/{} · {} ",
                    marked.len(),
                    baiji_app::references::MAX_ITEMS,
                    strings.refs_paths
                )))
                .highlight_style(accent.bg(theme.highlight))
                .highlight_symbol("▸ ");
            frame.render_widget(Clear, popup);
            frame.render_stateful_widget(widget, popup, &mut list);
            return;
        }
        Panel::Context {
            body: text,
            scroll,
            page,
            max,
        } => {
            body.extend(wrap_by_width(text, width).into_iter().map(Line::from));
            (scroll, page, max)
        }
        Panel::Review {
            refs,
            focus,
            jump,
            scroll,
            page,
            max,
            details,
            ..
        } => {
            if let Some(text) = details {
                body.extend(wrap_by_width(text, width).into_iter().map(Line::from));
                keys = strings.lang.context_close(true);
            } else {
                keys = strings.refs_keys;
                title =
                    crate::i18n::fill(strings.refs_title, &[&refs.items().len(), &refs.tokens()]);
                if refs.items().iter().any(|item| item.truncated) {
                    title.push_str(&format!(" · {}", strings.refs_truncated));
                }
                if refs.items().is_empty() {
                    body.extend(
                        wrap_by_width(strings.lang.refs_removed(), width)
                            .into_iter()
                            .map(Line::from),
                    );
                }
                for (idx, item) in refs.items().iter().enumerate() {
                    if idx > 0 {
                        body.push(Line::default());
                    }
                    let marker = if app.selection.pinned(item) {
                        "★ "
                    } else {
                        ""
                    };
                    let warning = if item.truncated {
                        format!(" · {}", strings.refs_truncated)
                    } else {
                        String::new()
                    };
                    let warning = if item.omitted > 0 {
                        format!(
                            "{warning} · {} {}",
                            strings.lang.git().omitted,
                            item.omitted
                        )
                    } else {
                        warning
                    };
                    let name = format!(
                        "{}  {marker}{} · {} B{warning}",
                        idx + 1,
                        item.mention(),
                        item.content.len()
                    );
                    let style = if *focus == idx {
                        if *jump {
                            *scroll = body.len();
                            *jump = false;
                        }
                        active = Some(format!("▸ {name}"));
                        accent.bg(theme.highlight)
                    } else {
                        accent
                    };
                    body.extend(
                        wrap_by_width(&name, width)
                            .into_iter()
                            .map(|line| Line::styled(line, style)),
                    );
                    body.extend(
                        wrap_by_width(&item.content, width)
                            .into_iter()
                            .map(Line::from),
                    );
                }
            }
            (scroll, page, max)
        }
    };
    if pending {
        keys = strings.lang.commands().approval;
    }
    let footer = wrap_by_width(keys, width);
    let inner = block.inner(popup);
    let [selected, view, actions] = Layout::vertical([
        Constraint::Length(u16::from(active.is_some())),
        Constraint::Min(1),
        Constraint::Length(footer.len().min(3) as u16),
    ])
    .areas(inner);
    *page = usize::from(view.height.max(1));
    *max = body.len().saturating_sub(*page);
    *scroll = (*scroll).min(*max);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        block
            .title(format!(" {title} "))
            .title_bottom(format!(" {}/{} ", *scroll + 1, *max + 1)),
        popup,
    );
    if let Some(name) = active {
        frame.render_widget(Paragraph::new(name).style(accent), selected);
    }
    let visible = body
        .into_iter()
        .skip(*scroll)
        .take(*page)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible), view);
    frame.render_widget(Paragraph::new(footer.join("\n")).style(accent), actions);
}
