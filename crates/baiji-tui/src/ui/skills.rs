use super::*;
use crate::{app::skills::VIEWS, i18n::skills::Word::*};

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |key| lang.skill(key);
    let title = w(Title);
    let Some(p) = app.skills.as_mut() else { return };
    let area = if frame.area().width >= 92 && frame.area().height >= 24 {
        centered_rect(frame.area(), 91, 86)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let plain = Style::default().fg(t.code);
    let muted = Style::default().fg(t.system);
    let (active, total, calls) = p.counts();
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(
            format!(
                " {title}  ·  {} {active}/{total}  ·  {} {calls} ",
                w(Active),
                w(History)
            ),
            accent,
        ));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    if p.loading() {
        frame.render_widget(Paragraph::new(w(Reloading)).style(accent), inner);
        return;
    }
    let width = inner.width as usize;
    let keys = if p.editing {
        w(FilterKeys).into()
    } else if p.detail {
        w(DetailKeys).into()
    } else if p.view == 0 {
        format!("{} · {}", w(Toggle), w(Keys))
    } else {
        w(Keys).to_owned()
    };
    let keys = wrap_by_width(&keys, width);
    let hint = wrap_by_width(w(p.hint()), width);
    let [tabs, query, body, notice, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(hint.len().min(3) as u16),
        Constraint::Length(keys.len().min(3) as u16),
    ])
    .areas(inner);
    let views: Vec<_> = VIEWS
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Span::styled(
                format!(" {} {} ", i + 1, w(*v)),
                if p.view == i {
                    accent.bg(t.highlight)
                } else {
                    muted
                },
            )
        })
        .collect();
    let heading = if width >= 66 {
        Line::from(views)
    } else {
        Line::styled(format!("{}/5  {}", p.view + 1, w(VIEWS[p.view])), accent)
    };
    frame.render_widget(Paragraph::new(heading), tabs);
    let filter = if p.editing {
        preferences::editor(
            p.search.text(),
            p.search.cursor(),
            false,
            width.saturating_sub(10).max(1),
        )
    } else {
        p.search.text().to_owned()
    };
    let count = if p.rows.is_empty() { 0 } else { p.selected + 1 };
    frame.render_widget(
        Paragraph::new(format!(
            "{count}/{}   {}  {filter}",
            p.rows.len(),
            w(Search)
        ))
        .style(if p.editing { accent } else { muted }),
        query,
    );
    frame.render_widget(
        Paragraph::new(hint.join("\n")).style(if p.notice.is_some() {
            Style::default().fg(t.tool)
        } else {
            muted
        }),
        notice,
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
    let Some(row) = p.rows.get(p.selected) else {
        frame.render_widget(
            Paragraph::new(w(if p.hint() == Ready { Ready } else { Empty })).style(plain),
            body,
        );
        return;
    };
    let (list, detail) = if p.detail {
        (None, body)
    } else if width >= 76 {
        let [a, b] = Layout::horizontal([Constraint::Percentage(47), Constraint::Percentage(53)])
            .areas(body);
        (Some(a), b)
    } else {
        let [a, b] =
            Layout::vertical([Constraint::Percentage(58), Constraint::Percentage(42)]).areas(body);
        (Some(a), b)
    };
    if let Some(area) = list {
        let items = p.rows.iter().map(|row| {
            ListItem::new(truncate_to_width(
                &row.label,
                area.width.saturating_sub(3) as usize,
            ))
        });
        let mut state = ListState::default().with_selected(Some(p.selected));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("› ")
                .highlight_style(accent.bg(t.highlight)),
            area,
            &mut state,
        );
    }
    if detail.is_empty() {
        return;
    }
    let mut lines: Vec<_> = wrap_by_width(&row.label, detail.width as usize)
        .into_iter()
        .map(|s| Line::styled(s, accent))
        .collect();
    for line in row.detail.lines() {
        lines.extend(
            wrap_by_width(line, detail.width as usize)
                .into_iter()
                .map(|s| Line::styled(s, plain)),
        );
    }
    p.max = lines.len().saturating_sub(detail.height as usize);
    frame.render_widget(
        Paragraph::new(lines).scroll((p.scroll.min(p.max) as u16, 0)),
        detail,
    );
}
