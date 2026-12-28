//! Display reviewed content and validated model fields as literal text.
use super::*;
use crate::app::advice::{Panel, Step};
use baiji_app::git::advice::{Answer, Severity};

fn content(panel: &Panel, lang: Lang, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let w = lang.advice();
    let git = lang.git();
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let warn = Style::default()
        .fg(theme.error)
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(theme.system);
    let plain = Style::default();
    let mut rows = Vec::new();
    let mut add = |s: &str, style| {
        rows.extend(
            wrap_by_width(s, width)
                .into_iter()
                .map(|s| Line::styled(s, style)),
        )
    };
    if !panel.notice.is_empty() {
        add(&panel.notice, warn);
    }
    let Some(s) = &panel.snapshot else {
        add(git.loading, accent);
        return rows;
    };
    let mut show = Vec::new();
    match panel.step {
        Step::Loading | Step::Preparing => add(git.loading, accent),
        Step::Sending => add(w.sending, accent),
        Step::Publishing => add(w.committing, warn),
        Step::Failed | Step::Finished => {}
        Step::Preview => {
            add(w.prompt, warn);
            add(
                &format!(
                    "{} {}/{}  ·  {} {}  ·  {} {}",
                    w.selected,
                    panel.selected.len(),
                    s.files().len(),
                    git.untracked,
                    s.untracked(),
                    git.omitted,
                    s.omitted()
                ),
                muted,
            );
            // Keep the active item within a short, stable viewport.
            let start = panel
                .focus
                .saturating_sub(2)
                .min(s.files().len().saturating_sub(5));
            for (i, file) in s.files().iter().enumerate().skip(start).take(5) {
                let mark = if panel.selected.contains(&(i + 1)) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let cursor = if panel.focus == i { "▸" } else { " " };
                add(
                    &format!(
                        "{cursor} {mark}  #{}  {}  ·  {} B",
                        i + 1,
                        file.path(),
                        file.patch().len()
                    ),
                    if i == panel.focus {
                        accent.bg(theme.highlight)
                    } else {
                        plain
                    },
                );
            }
            show.push(panel.focus + 1);
        }
        Step::Editing => {
            let fields = panel.editor.lines();
            add(if panel.zh { "ZH" } else { "EN" }, accent);
            add(&fields[0], accent);
            add("", plain);
            add(&fields[1], plain);
        }
        Step::Results | Step::Confirm => match panel.answer.as_ref() {
            Some(Answer::Review(items)) => {
                if items.is_empty() {
                    add(w.no_findings, accent);
                }
                for (i, f) in items.iter().enumerate() {
                    let marker = if i == panel.focus { "▸" } else { " " };
                    add(
                        &format!(
                            "{marker} {}  {}  ·  {}",
                            i + 1,
                            lang.review_kind(f.severity, f.category),
                            f.title
                        ),
                        if f.severity == Severity::High {
                            warn
                        } else {
                            accent
                        },
                    );
                    let side = if f.anchor.starts_with('O') { "-" } else { "+" };
                    add(
                        &format!(
                            "  {}  {}:{}  ({side})",
                            w.location,
                            s.files()[f.file - 1].path(),
                            &f.anchor[1..]
                        ),
                        muted,
                    );
                    if i == panel.focus {
                        add(&format!("  {}  {}", w.impact, f.impact), plain);
                        add(&format!("  {}  {}", w.fix, f.fix), plain);
                        if panel.patch {
                            show.push(f.file);
                        }
                    }
                }
            }
            Some(Answer::Drafts(groups)) => {
                let group = &groups[panel.focus];
                if let Some(plan) = panel.plan.as_ref() {
                    add(w.commit_warning, warn);
                    add(
                        &format!(
                            "{}  ·  {}  ·  {}",
                            plan.branch(),
                            plan.parent().unwrap_or(git.initial),
                            plan.identity()
                        ),
                        muted,
                    );
                    add(plan.message(), accent);
                    show.extend(group.files());
                } else {
                    for (i, draft) in groups.iter().enumerate() {
                        let selected = i == panel.focus;
                        let id = if selected { "▸" } else { " " };
                        let title = draft.message(panel.zh);
                        add(
                            &format!(
                                "{id} {} {}/{}  {}",
                                w.group,
                                i + 1,
                                groups.len(),
                                title.lines().next().unwrap_or_default()
                            ),
                            if selected { accent } else { muted },
                        );
                    }
                    for zh in [panel.zh, !panel.zh] {
                        add(
                            &format!("\n{}  {}", if zh { "ZH" } else { "EN" }, group.message(zh)),
                            if zh == panel.zh { accent } else { plain },
                        );
                    }
                    if panel.patch {
                        show.extend(group.files());
                    }
                }
                add("", plain);
                for id in group.files() {
                    add(&format!("  #{id}  {}", s.files()[*id - 1].path()), muted);
                }
            }
            _ => {}
        },
    }
    for id in show {
        add("", plain);
        for line in s.files()[id - 1].patch().lines() {
            let style = if line.starts_with("@@") || line.starts_with("diff --git") {
                accent
            } else if line.starts_with('+') {
                plain.fg(theme.diff_add)
            } else if line.starts_with('-') {
                plain.fg(theme.diff_del)
            } else {
                plain
            };
            add(line, style);
        }
    }
    rows
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let theme = app.theme();
    let strings = *app.strings();
    let lang = strings.lang;
    let words = lang.advice();
    let pending = app.pending_confirm().is_some();
    let blocked = app.plan_mode() || app.agent_running();
    let Some(panel) = app.advice.as_mut() else {
        return;
    };
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let warning = Style::default()
        .fg(theme.error)
        .add_modifier(Modifier::BOLD);
    let area = centered_rect(frame.area(), 94, 88);
    frame.render_widget(Clear, area);
    let style = if panel.step == Step::Confirm {
        warning
    } else {
        accent
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(style)
        .title(format!(" {} ", panel.heading(lang)));
    let inner = block.inner(area);
    let width = usize::from(inner.width.max(1));
    let mut footer = Vec::new();
    if panel.snapshot.as_ref().is_some_and(|s| s.truncated()) {
        footer.push(Line::styled(strings.refs_truncated, warning));
    }
    let keys = if pending {
        lang.commands().approval.to_owned()
    } else {
        match panel.step {
            Step::Preview => words.preview.into(),
            Step::Editing => words.edit.into(),
            Step::Sending => words.sending.into(),
            Step::Confirm => words.approve.into(),
            Step::Preparing | Step::Loading => lang.git().loading.into(),
            Step::Publishing => words.committing.into(),
            Step::Failed => words.retry.into(),
            Step::Finished => "Esc".into(),
            Step::Results if matches!(panel.answer, Some(Answer::Drafts(_))) => {
                if !blocked && panel.can_commit() {
                    format!("{} · {}", words.prepare, words.drafts)
                } else {
                    format!("{}\n{}", words.suggestion_only, words.drafts)
                }
            }
            Step::Results => words.results.into(),
        }
    };
    footer.extend(
        wrap_by_width(&keys, width)
            .into_iter()
            .map(|line| Line::styled(line, style)),
    );
    let [body, actions] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(footer.len().min(5) as u16),
    ])
    .areas(inner);
    if panel.rendered.as_ref().is_none_or(|(w, _)| *w != width) {
        panel.rendered = Some((width, content(panel, lang, theme, width)));
    }
    let (_, rows) = panel.rendered.as_ref().unwrap();
    panel.page = usize::from(body.height.max(1));
    panel.max = rows.len().saturating_sub(panel.page);
    panel.scroll = panel.scroll.min(panel.max);
    let visible = rows[panel.scroll..(panel.scroll + panel.page).min(rows.len())].to_vec();
    frame.render_widget(
        block.title_bottom(format!(" {}/{} ", panel.scroll + 1, panel.max + 1)),
        area,
    );
    frame.render_widget(Paragraph::new(visible), body);
    frame.render_widget(Paragraph::new(footer), actions);
}
