//! Scrollable local Git output. Repository text is plain, terminal-safe data.
use super::*;
use crate::app::git::Panel;

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let theme = app.theme();
    let strings = *app.strings();
    let labels = strings.lang.git();
    let pending = app.pending_confirm().is_some();
    let Some(panel) = &mut app.git.panel else {
        return;
    };
    let area = centered_rect(frame.area(), 94, 86);
    frame.render_widget(Clear, area);
    let block = Block::bordered().border_type(BorderType::Rounded);
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let warn = Style::default()
        .fg(theme.error)
        .add_modifier(Modifier::BOLD);
    match panel {
        Panel::Loading { applying, .. } => {
            let message = if pending {
                strings.lang.commands().approval
            } else if *applying {
                labels.applying
            } else {
                labels.loading
            };
            frame.render_widget(
                Paragraph::new(message)
                    .style(accent)
                    .block(block.title(" Git ")),
                area,
            );
        }
        Panel::View(view) => {
            let style = if view.confirming() { warn } else { accent };
            let inner = block.inner(area);
            let width = usize::from(inner.width.max(1));
            let title = crate::markdown::sanitize(&view.title);
            let keys = if pending {
                strings.lang.commands().approval.into()
            } else if view.confirming() {
                labels.confirm.into()
            } else if view.tabs() {
                format!("{} · {}", labels.tabs, labels.navigation)
            } else {
                labels.navigation.to_owned()
            };
            let mut footer = Vec::new();
            if view.omitted > 0 {
                footer.push(Line::styled(
                    format!("{}  {}", labels.omitted, view.omitted),
                    warn,
                ));
            }
            if view.truncated {
                footer.push(Line::styled(strings.refs_truncated, warn));
            }
            footer.extend(
                wrap_by_width(&keys, width)
                    .into_iter()
                    .map(|line| Line::styled(line, style)),
            );
            let [body, keys] = Layout::vertical([
                Constraint::Min(1),
                Constraint::Length(footer.len().min(5) as u16),
            ])
            .areas(inner);
            if view.rendered.as_ref().is_none_or(|(w, _)| *w != width) {
                let mut rows = Vec::new();
                for line in view.body.lines() {
                    let color = if line.starts_with("diff --git ")
                        || line.starts_with("@@")
                        || line.starts_with("*  ")
                    {
                        accent
                    } else if line.starts_with('+') {
                        Style::default().fg(theme.diff_add)
                    } else if line.starts_with('-') {
                        Style::default().fg(theme.diff_del)
                    } else if line.starts_with("??") {
                        Style::default().fg(theme.code)
                    } else {
                        Style::default()
                    };
                    rows.extend(
                        wrap_by_width(line, width)
                            .into_iter()
                            .map(|s| Line::styled(s, color)),
                    );
                }
                view.rendered = Some((width, rows));
            }
            let (_, rows) = view.rendered.as_ref().unwrap();
            view.page = body.height.max(1) as usize;
            view.max = rows.len().saturating_sub(view.page);
            view.scroll = view.scroll.min(view.max);
            frame.render_widget(
                block
                    .border_style(style)
                    .title(format!(" {title} "))
                    .title_bottom(format!(" {}/{} ", view.scroll + 1, view.max + 1)),
                area,
            );
            frame.render_widget(
                Paragraph::new(
                    rows[view.scroll..(view.scroll + view.page).min(rows.len())].to_vec(),
                ),
                body,
            );
            frame.render_widget(Paragraph::new(footer), keys);
        }
    }
}
