use super::*;
use crate::{
    app::subagents::{Action, View},
    i18n::subagents::Word::*,
};
use baiji_app::subagent_runs::{Job, State, Summary as Totals};
use std::collections::BTreeMap;

fn label(j: &Job, lang: Lang) -> String {
    format!(
        "#{}  {}  ·  {}  ·  {:.1}s",
        j.id,
        j.role.as_deref().unwrap_or(lang.child(Default)),
        lang.child_state(j.state),
        j.elapsed.as_secs_f32()
    )
}
fn details(j: &Job, lang: Lang) -> String {
    let w = |key| lang.child(key);
    let mut rows = vec![label(j, lang), j.title.clone()];
    if !j.focus.is_empty() {
        rows.push(format!("{}  {}", w(Focus), j.focus.join(", ")));
    }
    if let Some(previous) = j.retry_of {
        rows.push(format!("{} #{}", w(RetryOf), previous));
    }
    rows.push(format!(
        "{} #{}  ·  {} / {}",
        w(Batch),
        j.batch,
        j.vendor.as_deref().unwrap_or("—"),
        j.model.as_deref().unwrap_or("—")
    ));
    rows.push(format!(
        "{} {}/{}  ·  {} {}  {}",
        w(Turn),
        j.turn,
        j.max_turns,
        w(Tools),
        j.tools,
        j.current_tool.as_deref().unwrap_or("")
    ));
    rows.push(format!(
        "{} {}{}/{}  ·  {} {}",
        w(Tokens),
        if j.usage.estimated { "≈" } else { "" },
        j.usage.input_tokens,
        j.usage.output_tokens,
        w(RetryCount),
        j.retries
    ));
    rows.push(format!(
        "{} {:.1}s  ·  {} {:.1}s",
        w(Elapsed),
        j.elapsed.as_secs_f32(),
        w(Waiting),
        j.queued.as_secs_f32()
    ));
    if let Some(reason) = j.failure {
        rows.push(format!("{}  {reason}", w(Failure)));
    }
    if j.truncated {
        rows.push(w(Truncated).into());
    }
    rows.push(String::new());
    rows.push(if j.output.is_empty() {
        w(NoOutput).into()
    } else {
        j.output.clone()
    });
    rows.join("\n")
}
fn results(jobs: &[Job], lang: Lang, totals: &Totals) -> String {
    let mut batches = BTreeMap::new();
    for j in jobs {
        batches
            .entry(j.batch)
            .or_insert_with(BTreeMap::new)
            .insert(j.original, j);
    }
    let mut lines = vec![lang.child(Local).to_owned()];
    for (batch, latest) in batches.into_iter().rev() {
        lines.push(format!("\n{} #{batch}", lang.child(Batch)));
        for ((_, id), votes) in totals.reviews.iter().filter(|((b, _), _)| *b == batch) {
            use baiji_app::subagent_runs::Decision;
            let word = match votes.decision() {
                Decision::Confirmed => Confirmed,
                Decision::Rejected => Rejected,
                Decision::Disputed => Disputed,
                Decision::Inconclusive => Inconclusive,
            };
            lines.push(format!(
                "{id} · {} · {} {}/{}/{}",
                lang.child(word),
                lang.child(Votes),
                votes.pass,
                votes.fail,
                votes.missing
            ));
        }
        for ((_, path), ids) in totals.overlaps.iter().filter(|((b, _), _)| *b == batch) {
            lines.push(format!(
                "{}  {}  #{}",
                lang.child(Shared),
                path,
                ids.iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(", #")
            ));
        }
        for j in latest.values() {
            lines.push(label(j, lang));
            if j.state == State::Completed {
                lines.push(j.output.chars().take(1200).collect());
                if j.truncated || j.output.chars().count() > 1200 {
                    lines.push(lang.child(Truncated).into());
                }
            } else if let Some(f) = j.failure {
                lines.push(format!("{}  {f}", lang.child(Failure)));
            }
        }
    }
    lines.join("\n")
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |v| lang.child(v);
    let Some(p) = app.subagents_panel.as_ref() else {
        return;
    };
    let area = if frame.area().width >= 90 && frame.area().height >= 24 {
        centered_rect(frame.area(), 93, 87)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let body_style = Style::default().fg(t.code);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.accent))
        .title(Span::styled(
            format!(" {} ", app.strings().subagents_title),
            accent,
        ));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let width = inner.width as usize;
    let jobs = app.child_jobs();
    let totals = Totals::of(&jobs);
    let current = p.current(&jobs);
    let hint = if app.pending_confirm().is_some() {
        w(Approval).to_owned()
    } else if let Some(action) = p.confirm {
        format!(
            "#{}  {}  {}",
            action.id(),
            w(match action {
                Action::Cancel(_) => Cancel,
                Action::Retry(_) => Retry,
            }),
            w(Confirm)
        )
    } else if let Some(msg) = p.notice {
        w(msg).into()
    } else if p.view == View::Roles {
        app.child_text(&app.subagents_dirs_hint().unwrap_or_default())
    } else if app.child_discarded() > 0 {
        format!("{}  {}", w(Discarded), app.child_discarded())
    } else {
        String::new()
    };
    let keys = w(if p.detail {
        DetailKeys
    } else {
        match p.view {
            View::Jobs => JobsKeys,
            View::Roles => RoleKeys,
            View::Summary => SummaryKeys,
        }
    });
    let keys = wrap_by_width(keys, width);
    let hint = wrap_by_width(&hint, width);
    let [tabs, stats, body, notice, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(hint.len().min(3) as u16),
        Constraint::Length(keys.len().min(3) as u16),
    ])
    .areas(inner);
    let views: Vec<_> = [
        (View::Jobs, Jobs),
        (View::Roles, Roles),
        (View::Summary, Summary),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (v, key))| {
        Span::styled(
            format!(" {} {} ", i + 1, w(key)),
            if p.view == v {
                accent.bg(t.highlight)
            } else {
                body_style
            },
        )
    })
    .collect();
    frame.render_widget(Paragraph::new(Line::from(views)), tabs);
    frame.render_widget(
        Paragraph::new(hint.join("\n")).style(Style::default().fg(t.tool)),
        notice,
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
    if p.view == View::Roles {
        let info = if app.child_route_fixed() {
            w(Fixed).to_owned()
        } else {
            format!(
                "{} · {}  {}\n/subagents model <role|default> <model|inherit>",
                w(Default),
                w(Requested),
                app.child_model(None)
                    .as_deref()
                    .unwrap_or(app.strings().subagents_inherit)
            )
        };
        frame.render_widget(Paragraph::new(info).style(body_style), stats);
        let items = app
            .subagents_rows()
            .unwrap_or_default()
            .iter()
            .map(|s| ListItem::new(app.child_text(s)))
            .collect::<Vec<_>>();
        let mut state = ListState::default().with_selected(app.subagents_selected());
        frame.render_stateful_widget(
            List::new(items).highlight_style(accent.bg(t.highlight)),
            body,
            &mut state,
        );
        return;
    }
    let mut counts = format!(
        "{} {}   {} {}   {} {}   {} {}   {} {}   {} {}\n{}  {}{} / {}",
        w(Attempt),
        totals.attempts,
        w(Active),
        totals.active,
        lang.child_state(State::Completed),
        totals.completed,
        lang.child_state(State::Failed),
        totals.failed,
        lang.child_state(State::Cancelled),
        totals.cancelled,
        lang.child_state(State::Skipped),
        totals.skipped,
        w(Tokens),
        if totals.estimated { "≈" } else { "" },
        totals.input,
        totals.output
    );
    if let Some((cap, used, held)) = app.child_budget() {
        counts.push_str(&format!("  ·  {} {used}+{held}/{cap}", w(Budget)));
    }
    if let Some(limit) = app.child_limit() {
        counts.push_str(&format!("  ·  {} {limit}", w(Limit)));
    }
    frame.render_widget(Paragraph::new(counts).style(body_style), stats);
    let Some(job) = jobs.get(current) else {
        frame.render_widget(Paragraph::new(w(Empty)).style(body_style), body);
        return;
    };
    let (content, detail) = if p.view == View::Summary {
        (results(&jobs, lang, &totals), body)
    } else {
        let detail = if p.detail {
            body
        } else {
            let [list, detail] = if width >= 78 {
                Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
                    .areas(body)
            } else {
                Layout::vertical([Constraint::Percentage(36), Constraint::Percentage(64)])
                    .areas(body)
            };
            let rows = jobs.iter().map(|j| {
                ListItem::new(truncate_to_width(
                    &app.child_text(&label(j, lang)),
                    list.width.saturating_sub(3) as usize,
                ))
            });
            let mut state = ListState::default().with_selected(Some(current));
            frame.render_stateful_widget(
                List::new(rows)
                    .highlight_symbol("› ")
                    .highlight_style(accent.bg(t.highlight)),
                list,
                &mut state,
            );
            detail
        };
        (details(job, lang), detail)
    };
    if detail.is_empty() {
        return;
    }
    let mut lines = Vec::new();
    for line in content.lines() {
        let text = app.child_text(line);
        lines.extend(wrap_by_width(&text, detail.width as usize));
        if lines.len() >= u16::MAX as usize {
            break;
        }
    }
    let max = lines
        .len()
        .saturating_sub(detail.height as usize)
        .min(u16::MAX as usize);
    let offset = p.scroll.min(max);
    frame.render_widget(
        Paragraph::new(lines.join("\n"))
            .style(body_style)
            .scroll((offset as u16, 0)),
        detail,
    );
    if let Some(panel) = &mut app.subagents_panel {
        panel.max = max;
    }
}
