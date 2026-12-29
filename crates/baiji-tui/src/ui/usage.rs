use super::*;
use crate::{app::usage::GROUPS, i18n::usage::Word::*};
use baiji_app::usage::{Group, Scope, Totals};

fn details(lang: Lang, t: &Totals, currency: &str) -> Vec<String> {
    let w = |v| lang.usage_word(v);
    vec![
        format!("{}  {}", w(Expense), t.cost_text(currency)),
        format!("{}  {}", w(Unpriced), t.unpriced_requests),
        format!(
            "{}  {}   ·   {}  {}",
            w(Requests),
            t.requests,
            w(Estimated),
            t.estimated_requests
        ),
        format!(
            "{}  {}   ·   {}  {}",
            w(Input),
            t.input_tokens,
            w(Output),
            t.output_tokens
        ),
        format!(
            "{}  {}   ·   {}  {}",
            w(Read),
            t.cache_read_tokens,
            w(Write),
            t.cache_write_tokens
        ),
        format!(
            "{}  {}   ·   {}  {}",
            w(Tools),
            t.tool_calls,
            w(Failed),
            t.failed_tools
        ),
        format!(
            "{}  ≈{} tok  ·  {}",
            w(ToolSaved),
            t.tool_tokens_saved,
            crate::app::format_bytes(t.bytes_saved)
        ),
        format!("{}  ≈{} tok", w(ContextSaved), t.context_tokens_saved),
    ]
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let pending = app.pending_confirm().is_some();
    let w = |v| lang.usage_word(v);
    let Some(p) = app.usage.as_mut() else { return };
    let area = if frame.area().width >= 92 && frame.area().height >= 24 {
        centered_rect(frame.area(), 94, 87)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let plain = Style::default().fg(t.code);
    let muted = Style::default().fg(t.system);
    let warn = Style::default().fg(t.tool);
    let scope = w(if p.query.session.is_some() {
        ThisSession
    } else if p.query.all_projects {
        All
    } else {
        Current
    });
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(
            format!(
                " {}  ·  {scope}  ·  {}  ",
                w(Title),
                lang.usage_period(p.query.period)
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
        frame.render_widget(Paragraph::new(w(Loading)).style(accent), inner);
        return;
    }
    let Some(r) = &p.report else {
        frame.render_widget(Paragraph::new(w(Failure)).style(warn), inner);
        return;
    };
    let width = inner.width as usize;
    let keys = wrap_by_width(w(Keys), width);
    let [tabs, totals, body, notice, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(keys.len().min(4) as u16),
    ])
    .areas(inner);
    let idx = GROUPS.iter().position(|g| *g == p.query.group).unwrap_or(0);
    let heading = if width >= 91 {
        Line::from(
            GROUPS
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    Span::styled(
                        format!(" {} {} ", i + 1, lang.usage_group(*g)),
                        if idx == i {
                            accent.bg(t.highlight)
                        } else {
                            muted
                        },
                    )
                })
                .collect::<Vec<_>>(),
        )
    } else {
        Line::styled(
            format!("{}/8  {}", idx + 1, lang.usage_group(p.query.group)),
            accent,
        )
    };
    frame.render_widget(Paragraph::new(heading), tabs);
    frame.render_widget(
        Paragraph::new(format!(
            "\n{} tok  ·  {} {}  ·  {}  {}",
            r.totals.total_tokens,
            r.totals.requests,
            w(Requests),
            w(Expense),
            r.totals.cost_text(&r.currency)
        ))
        .style(accent),
        totals,
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
    let mut notes = Vec::new();
    if pending {
        notes.push(w(Approval).to_owned());
    }
    if !r.enabled {
        notes.push(w(Disabled).into())
    }
    if p.dropped() != 0 {
        notes.push(format!("{} {}", w(Dropped), p.dropped()))
    }
    if r.skipped != 0 {
        notes.push(format!("{} {}", w(Skipped), r.skipped))
    }
    if r.omitted != 0 {
        notes.push(format!("{} {}", w(Omitted), r.omitted))
    }
    if r.totals.unpriced_requests != 0 {
        notes.push(w(Partial).into())
    }
    let hint = if notes.is_empty() {
        w(NoHistory).to_owned()
    } else {
        notes.join(" · ")
    };
    frame.render_widget(
        Paragraph::new(wrap_by_width(&hint, width).join("\n")).style(if notes.is_empty() {
            muted
        } else {
            warn
        }),
        notice,
    );

    let mut detail = body;
    let mut lines = Vec::<(String, Style)>::new();
    if matches!(r.group, Group::Summary | Group::Budget) {
        if r.group == Group::Summary {
            lines.extend(
                details(lang, &r.totals, &r.currency)
                    .into_iter()
                    .map(|s| (s, plain)),
            );
            lines.push((w(Overview).into(), accent));
            lines.extend(
                p.snapshot
                    .lines()
                    .map(|s| (crate::markdown::sanitize(s), plain)),
            );
        }
        lines.push((
            format!(
                "{}  {}   ·   {} {}%",
                w(Scope),
                w(if r.budget_scope == Scope::All {
                    All
                } else {
                    Current
                }),
                w(Threshold),
                r.warn_percent
            ),
            accent,
        ));
        if r.budgets.is_empty() {
            lines.push((w(BudgetOff).into(), muted));
        }
        for budget in &r.budgets {
            lines.push((
                lang.budget_line(budget, &r.currency),
                if budget.notify() { warn } else { plain },
            ));
        }
    } else if let Some(selected) = r.rows.get(p.selected) {
        let [list, right] = if width >= 84 {
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body)
        } else {
            Layout::vertical([Constraint::Percentage(36), Constraint::Percentage(64)]).areas(body)
        };
        detail = right;
        let items = r.rows.iter().map(|row| {
            let count = format!("  {} tok", row.totals.total_tokens);
            let name = truncate_to_width(
                &row.key,
                (list.width as usize).saturating_sub(4 + count.len()),
            );
            ListItem::new(format!("{name}{count}"))
        });
        let mut state = ListState::default().with_selected(Some(p.selected));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("› ")
                .highlight_style(accent.bg(t.highlight)),
            list,
            &mut state,
        );
        lines.push((selected.key.clone(), accent));
        lines.extend(
            details(lang, &selected.totals, &r.currency)
                .into_iter()
                .map(|s| (s, plain)),
        );
    } else {
        lines.push((w(Empty).into(), muted));
    }
    if detail.is_empty() {
        return;
    }
    let wrapped = lines
        .into_iter()
        .flat_map(|(s, style)| {
            wrap_by_width(&s, detail.width as usize)
                .into_iter()
                .map(move |line| Line::styled(line, style))
        })
        .collect::<Vec<_>>();
    p.max = wrapped.len().saturating_sub(detail.height as usize);
    p.scroll = p.scroll.min(p.max);
    frame.render_widget(Paragraph::new(wrapped).scroll((p.scroll as u16, 0)), detail);
}
