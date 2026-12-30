use super::*;
use crate::{app::knowledge::Panel, i18n::knowledge::Word::*};
use baiji_app::knowledge::{Action, Report};

fn details(p: &Panel, r: &Report, lang: Lang, t: Theme, width: usize) -> Vec<Line<'static>> {
    let word = |w| lang.index_word(w);
    let accent = Style::default().fg(t.accent).bold();
    let text = Style::default().fg(t.code);
    let muted = Style::default().fg(t.system);
    let mut rows = vec![];
    let mut add = |value: &str, style| {
        rows.extend(
            wrap_by_width(&crate::markdown::sanitize(value), width.max(1))
                .into_iter()
                .map(|s| Line::styled(s, style)),
        )
    };
    if r.action == Action::Status && !r.stats.persisted {
        add(word(NotBuilt), text);
    }
    if !r.scopes.is_empty() {
        add(word(Scoped), muted);
    }
    for scope in &r.scopes {
        add(&format!("in:{}", scope.display()), accent);
    }
    if let Some(m) = &r.migration {
        add(
            &lang.migration_summary(m.status, m.old_users, m.new_users),
            accent,
        );
        if m.limited {
            add(word(Scoped), muted);
        }
        for file in &m.tests {
            add(file, text);
        }
    }
    if let Some(impact) = &r.impact {
        if impact.ambiguous {
            add(word(Ambiguous), accent);
        } else if impact.targets == 0 && impact.unmatched == 0 {
            add(word(NoChanges), text);
        } else {
            add(
                &format!(
                    "{} {} · {} {} · {} {}",
                    word(Direct),
                    impact.direct,
                    word(Indirect),
                    impact.indirect,
                    word(Tests),
                    impact.tests.len()
                ),
                accent,
            );
            if impact.unmatched > 0 {
                add(&format!("{} {}", word(Unindexed), impact.unmatched), muted);
            }
            for path in &impact.tests {
                add(path, text);
            }
            if impact.review_groups.len() > 1 {
                add(
                    &format!("{}  {}", word(Groups), impact.review_groups.len()),
                    accent,
                );
                for group in &impact.review_groups {
                    add(
                        &format!(
                            "{} · {} · {}",
                            group.depth,
                            group.module,
                            group.focus.join(", ")
                        ),
                        text,
                    );
                }
            }
        }
    }
    if let Some(item) = p.current() {
        add(&item.label(), accent);
        add(
            &format!(
                "[{}]  {}/{}   ★ {}",
                r.hits[p.selected].reason,
                p.selected + 1,
                r.hits.len(),
                p.marked.len()
            ),
            muted,
        );
    } else if r.action.query() && r.impact.is_none() {
        add(word(Empty), text);
    }
    let mut flows = &r.flows;
    if let Some(summary) = &r.overview {
        let langs = summary
            .languages
            .iter()
            .map(|(s, n)| format!("{s} {n}"))
            .collect::<Vec<_>>();
        add(&langs.join("  ·  "), text);
        for (name, entry) in &summary.entries {
            add(&format!("{name} → {}", entry.label()), accent);
        }
        add(word(Modules), accent);
        for group in summary.modules.iter().take(80) {
            let deps = group
                .dependencies
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let line = format!(
                "{}  ({}/{})  {}",
                group.path,
                group.files,
                group.symbols,
                if deps.is_empty() {
                    String::new()
                } else {
                    format!("→ {deps}")
                }
            );
            add(&line, text);
        }
        flows = &summary.flows;
    }
    if let Some(impact) = &r.impact {
        for file in &impact.affected {
            add(&format!("{} · {}", file.depth, file.path), accent);
            for edge in &file.via {
                add(
                    &format!(
                        "{}{} {} → {}",
                        edge.from.label(),
                        if edge.line == 0 {
                            String::new()
                        } else {
                            format!(" L{}", edge.line)
                        },
                        edge.kind,
                        edge.to.label()
                    ),
                    text,
                );
            }
        }
    }
    if !r.links.is_empty() {
        add(word(Links), accent);
        for e in &r.links {
            add(
                &format!(
                    "{}  {}{} → {}",
                    e.kind,
                    e.from.label(),
                    if e.line > 0 {
                        format!(" (L{})", e.line)
                    } else {
                        String::new()
                    },
                    e.to.label()
                ),
                text,
            );
        }
    }
    if !flows.is_empty() {
        add(word(Flows), accent);
        for flow in flows {
            add(
                &flow
                    .iter()
                    .map(|a| a.label())
                    .collect::<Vec<_>>()
                    .join(" → "),
                text,
            );
        }
    }
    if r.more {
        add(word(More), muted);
    }
    rows
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |v| lang.index_word(v);
    let Some(p) = app.knowledge.as_mut() else {
        return;
    };
    let area = if frame.area().width >= 100 && frame.area().height >= 26 {
        centered_rect(frame.area(), 94, 90)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let title = format!(
        " {}  ·  {} ",
        w(Title),
        lang.index_action(p.editing.unwrap_or(p.request.action))
    );
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(title, accent));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let width = inner.width as usize;
    if p.loading() {
        frame.render_widget(Paragraph::new(w(Loading)).style(accent), inner);
        return;
    }
    let mut keys = Vec::new();
    if p.editing.is_some() {
        keys.push(w(Input).into());
    } else {
        if p.report.as_ref().is_some_and(|r| !r.hits.is_empty()) {
            keys.extend(wrap_by_width(
                &format!(
                    "{}  {}",
                    w(Mark),
                    w(if p.request.action == Action::Task {
                        Review
                    } else {
                        Insert
                    })
                ),
                width,
            ));
        }
        keys.extend(wrap_by_width(w(Keys), width));
    }
    let [stats, query, body, notice, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(keys.len().min(5) as u16),
    ])
    .areas(inner);
    let input = if p.editing.is_some() {
        preferences::editor(p.input.text(), p.input.cursor(), false, width)
    } else {
        truncate_to_width(
            &crate::markdown::sanitize(&p.request.query).replace('\n', " "),
            width,
        )
    };
    frame.render_widget(Paragraph::new(input).style(accent), query);
    let mut hint = p.notice;
    if let Some(report) = p.report.as_ref() {
        let info = lang.index_stats(&report.stats);
        frame.render_widget(
            Paragraph::new(info.join("\n")).style(Style::default().fg(t.code)),
            stats,
        );
        if report.stats.truncated {
            hint.get_or_insert(Partial);
        }
        if report.stats.flow_warnings > 0 {
            hint.get_or_insert(Unresolved);
        }
        if report.stats.recovered {
            hint.get_or_insert(Rebuilt);
        }
        let mut right = body;
        if !report.hits.is_empty() && width >= 70 {
            let [left, detail] =
                Layout::horizontal([Constraint::Percentage(49), Constraint::Percentage(51)])
                    .areas(body);
            right = detail;
            let items = report.hits.iter().enumerate().map(|(i, h)| {
                let mark = if p.marked.contains(&i) { "★" } else { " " };
                let row = format!(
                    "{mark} {}  {}:{}",
                    h.anchor.symbol, h.anchor.path, h.anchor.start
                );
                ListItem::new(truncate_to_width(
                    &crate::markdown::sanitize(&row),
                    left.width.saturating_sub(3) as usize,
                ))
            });
            let mut state = ListState::default().with_selected(Some(p.selected));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("› ")
                    .highlight_style(accent.bg(t.highlight)),
                left,
                &mut state,
            );
        }
        let rows = details(p, report, lang, t, right.width as usize);
        p.max = rows.len().saturating_sub(right.height as usize);
        p.scroll = p.scroll.min(p.max);
        p.page = (right.height as usize).saturating_sub(1).max(1);
        frame.render_widget(
            Paragraph::new(rows).scroll((p.scroll.min(u16::MAX as usize) as u16, 0)),
            right,
        );
    }
    frame.render_widget(
        Paragraph::new(w(hint.unwrap_or(Static))).style(Style::default().fg(if hint.is_some() {
            t.tool
        } else {
            t.system
        })),
        notice,
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
}
