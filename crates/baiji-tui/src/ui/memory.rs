use super::*;
use crate::{
    app::memory::{Mode, Panel},
    i18n::memory::Word as W,
};
use baiji_app::memory::{Choice, Entry, MAX_PROMPT_ENTRIES, Operation};

fn safe(s: &str) -> String {
    crate::markdown::sanitize(s)
        .chars()
        .map(|c| {
            if matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                '?'
            } else {
                c
            }
        })
        .collect()
}
fn labels(lang: Lang, pinned: bool, local: bool) -> String {
    format!(
        "{}  ·  {}",
        lang.memory(if pinned { W::Pinned } else { W::Normal }),
        lang.memory(if local { W::Local } else { W::Shared })
    )
}
fn content(panel: &Panel, lang: Lang, t: Theme, width: usize) -> Vec<Line<'static>> {
    let w = |key| lang.memory(key);
    let accent = Style::default().fg(t.accent).bold();
    let warn = Style::default().fg(t.tool);
    let muted = Style::default().fg(t.system);
    let text = Style::default().fg(t.code);
    let mut lines = Vec::new();
    let mut add = |value: &str, style| {
        lines.extend(
            wrap_by_width(&safe(value), width.max(1))
                .into_iter()
                .map(|v| Line::styled(v, style)),
        )
    };
    let entry = |item: &Entry, emit: &mut dyn FnMut(&str, Style)| {
        emit(
            &format!(
                "{}  ·  #{}  ·  {}",
                lang.memory_kind(Some(item.kind)),
                item.short_id(),
                labels(lang, item.pinned, item.local_only)
            ),
            accent,
        );
        emit(&item.fact, text);
        emit(
            &format!(
                "{}  {}  ·  {}  {}",
                w(W::Source),
                item.source,
                w(W::Learned),
                item.learned_at
            ),
            muted,
        );
        if let Some(stamp) = &item.updated_at {
            emit(&format!("{}  {stamp}", w(W::Updated)), muted);
        }
        let expired = item.expired();
        emit(
            &format!(
                "{}  {}  {}",
                w(W::Expiry),
                item.valid_until.as_deref().unwrap_or(w(W::Never)),
                if expired { w(W::Expired) } else { "" }
            ),
            if expired { warn } else { muted },
        );
    };
    match panel.mode {
        Mode::Review => {
            let pending = panel.pending.as_ref().unwrap();
            let review = &pending.review;
            let op = review.operation();
            let change = &review.changes()[panel.pos];
            if let Some(file) = pending.path() {
                add(file, accent);
            }
            let hint = match op {
                Operation::Export => W::ExportHint,
                Operation::Import => W::ImportHint,
                Operation::Merge => W::MergeHint,
                Operation::Delete | Operation::Purge => W::RemoveHint,
                _ if change.after().is_some_and(|e| e.local_only) => W::PrivateHint,
                _ => W::ShareHint,
            };
            add(w(hint), warn);
            if change.choice() != Choice::Apply {
                add(lang.memory_choice(change.choice()), warn);
                if change.same_text() {
                    add(w(W::MergeHint), muted);
                }
            }
            if let Some(item) = change.before() {
                if change.after().is_some() {
                    add(w(W::Current), muted);
                }
                entry(item, &mut add);
            }
            if let Some(item) = change.after() {
                add(w(W::Proposed), Style::default().fg(t.diff_add));
                entry(item, &mut add);
                if matches!(
                    change.choice(),
                    Choice::Replace | Choice::Merge | Choice::Both
                ) && let Some(result) = change.result()
                {
                    add(w(W::Resolved), Style::default().fg(t.diff_add));
                    entry(&result, &mut add);
                }
            }
        }
        Mode::Text | Mode::Expiry => {
            let draft = panel.draft.as_ref().unwrap();
            add(
                &format!(
                    "{}  ·  {}  ·  {}",
                    lang.memory_op(if draft.id.is_some() {
                        Operation::Edit
                    } else {
                        Operation::Add
                    }),
                    lang.memory_kind(Some(draft.kind)),
                    labels(lang, draft.pinned, draft.local_only)
                ),
                accent,
            );
            add(
                w(if draft.local_only {
                    W::PrivateHint
                } else {
                    W::ShareHint
                }),
                warn,
            );
            if panel.mode == Mode::Expiry {
                add(w(W::DateHint), text);
                if let Some(id) = &draft.id
                    && let Ok(old) = panel.book.entry(id)
                {
                    add(
                        &format!(
                            "{}  {}",
                            w(W::Expiry),
                            old.valid_until.as_deref().unwrap_or(w(W::Never))
                        ),
                        muted,
                    );
                }
                add(&draft.text, text);
            } else {
                add(
                    &format!("{} / 2000", panel.input.text().chars().count()),
                    muted,
                );
                add(panel.input.text(), text);
            }
        }
        Mode::File(op) => {
            add(lang.memory_op(op), accent);
            add(w(W::FileHint), text);
            add(
                w(if op == Operation::Export {
                    W::ExportHint
                } else {
                    W::ImportHint
                }),
                warn,
            );
        }
        _ => {
            if let Some(item) = panel.current() {
                entry(item, &mut add);
                add(
                    w(if item.local_only {
                        W::PrivateHint
                    } else {
                        W::ShareHint
                    }),
                    muted,
                );
            } else {
                add(w(W::Empty), muted);
            }
        }
    }
    lines
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let lang = app.strings().lang;
    let w = |word| lang.memory(word);
    let t = app.theme();
    let Some(p) = app.memory_panel.as_mut() else {
        return;
    };
    let area = if frame.area().width >= 100 && frame.area().height >= 26 {
        centered_rect(frame.area(), 94, 90)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let count = p
        .book
        .entries()
        .iter()
        .filter(|e| !e.local_only && !e.expired())
        .count()
        .min(MAX_PROMPT_ENTRIES);
    let title = format!(
        " {}  ·  {}  ·  {} / 200  ·  {} {} ",
        w(W::Title),
        safe(p.book.project()),
        p.book.entries().len(),
        w(W::Prompt),
        count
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
    let mut keys = Vec::new();
    let banner = if let Some(pending) = p.pending.as_ref() {
        let review = &pending.review;
        let c = &review.changes()[p.pos];
        if c.choice() != Choice::Apply {
            keys.extend(wrap_by_width(
                w(if c.same_text() {
                    W::MergeKeys
                } else {
                    W::BothKeys
                }),
                width,
            ));
        }
        format!(
            "{}  {}/{}  ·  {} {}  ·  {} {}",
            lang.memory_op(review.operation()),
            p.pos + 1,
            review.changes().len(),
            w(W::Skipped),
            review.skipped(),
            w(W::Pending),
            review.pending()
        )
    } else {
        format!(
            "{}  {}  ·  {}  ·  {}/{}   {}",
            w(W::Category),
            lang.memory_kind(p.kind),
            lang.memory_filter(p.filter),
            p.selected + usize::from(!p.hits.is_empty()),
            p.hits.len(),
            safe(&p.query)
        )
    };
    keys.extend(wrap_by_width(
        w(match p.mode {
            Mode::Review => W::ReviewKeys,
            Mode::Browse => W::Keys,
            Mode::Text => W::FormKeys,
            Mode::Expiry => W::DateKeys,
            _ => W::SimpleKeys,
        }),
        width,
    ));
    let [head, body, input, notice, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(keys.len().min(4) as u16),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(truncate_to_width(&banner, width)).style(accent),
        head,
    );
    let mut right = body;
    if matches!(p.mode, Mode::Browse | Mode::Search) && width >= 78 {
        let [left, detail] =
            Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
                .areas(body);
        right = detail;
        let items = p.hits.iter().map(|&index| {
            let item = &p.book.entries()[index];
            let row = format!(
                "{}{} {}",
                if item.pinned { "★" } else { " " },
                if item.expired() {
                    "×"
                } else if item.local_only {
                    "◌"
                } else {
                    " "
                },
                safe(&item.fact)
            );
            ListItem::new(truncate_to_width(
                &row,
                left.width.saturating_sub(3) as usize,
            ))
        });
        let list = List::new(items)
            .highlight_symbol("› ")
            .highlight_style(accent.bg(t.highlight));
        let mut state =
            ListState::default().with_selected((!p.hits.is_empty()).then_some(p.selected));
        frame.render_stateful_widget(list, left, &mut state);
    }
    let rows = content(p, lang, t, right.width as usize);
    p.page = (right.height as usize).saturating_sub(1).max(1);
    p.max = rows.len().saturating_sub(right.height as usize);
    p.scroll = p.scroll.min(p.max);
    frame.render_widget(Paragraph::new(rows).scroll((p.scroll as u16, 0)), right);
    let label = match p.mode {
        Mode::Text => Some(W::Text),
        Mode::Expiry => Some(W::Expiry),
        Mode::Search => Some(W::Search),
        Mode::File(_) => Some(W::Path),
        _ => None,
    };
    if let Some(label) = label {
        let label = w(label);
        let value = preferences::editor(
            p.input.text(),
            p.input.cursor(),
            false,
            width.saturating_sub(crate::app::input_display_width(label) + 3),
        );
        frame.render_widget(
            Paragraph::new(format!("{label}  {value}")).style(accent),
            input,
        );
    } else if p.max > 0 {
        frame.render_widget(
            Paragraph::new(format!("PgUp / PgDn   {} / {}", p.scroll + 1, p.max + 1))
                .style(Style::default().fg(t.system)),
            input,
        );
    }
    let (msg, color) = if let Some(err) = p.error {
        (lang.memory_error(err), t.error)
    } else if let Some((op, n)) = p.saved {
        (
            format!("{}  ·  {}  {n}", w(W::Done), lang.memory_op(op)),
            t.diff_add,
        )
    } else if p.usage {
        (w(W::Usage).into(), t.tool)
    } else {
        (String::new(), t.system)
    };
    frame.render_widget(
        Paragraph::new(msg).style(Style::default().fg(color)),
        notice,
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
}
