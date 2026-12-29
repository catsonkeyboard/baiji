use super::*;
use crate::app::preferences::{Panel, Step, Word::*};
use baiji_app::preferences::{FIELDS, Field, GROUPS, Kind, Scope};
use unicode_width::UnicodeWidthChar;

pub(super) fn editor(input: &str, cursor: usize, secret: bool, width: usize) -> String {
    let (before, after) = input.split_at(cursor);
    let mut used = 0usize;
    let tail = before
        .chars()
        .rev()
        .map(|c| if secret { '•' } else { c })
        .take_while(|c| {
            used += c.width().unwrap_or_default();
            used <= width.saturating_sub(3)
        })
        .collect::<Vec<_>>();
    let visible = tail.into_iter().rev().collect::<String>();
    let right = if secret {
        "•".repeat(after.chars().count())
    } else {
        after.into()
    };
    truncate_to_width(&format!("{visible}▏{right}"), width)
}

fn hint(f: Field, lang: Lang, p: &Panel) -> String {
    if p.variable {
        return format!(
            "{}  ·  {}",
            lang.pref(Variable),
            p.center.recommended_env().unwrap_or_default()
        );
    }
    match f.kind {
        Kind::Action => lang.pref(Open).into(),
        Kind::Key => format!(
            "{}  ·  {}",
            lang.pref(KeyHint),
            p.center.recommended_env().unwrap_or_default()
        ),
        Kind::Number(min, max) => format!("{min} … {max}"),
        Kind::Choice(v) => format!("{}  ·  {}", lang.pref(Options), v.join(" / ")),
        Kind::Environment => lang.pref(EnvHint).into(),
        Kind::Route => lang.pref(Route).into(),
        Kind::Agents | Kind::Hooks => format!(
            "{}  {}",
            lang.pref(Shell),
            if f.kind == Kind::Hooks {
                r#"[{"command":"…","timeout_secs":10}]"#
            } else {
                r#"[{"name":"…","command":"… {prompt}"}]"#
            }
        ),
        Kind::List if f.group == "tools" => format!("{}  {}", lang.pref(Array), lang.pref(Policy)),
        Kind::List => lang.pref(Array).into(),
        Kind::Url => "https://…".into(),
        _ if f.group == "verify" => lang.pref(Verify).into(),
        _ => String::new(),
    }
}

fn details(p: &Panel, lang: Lang, t: Theme, width: usize) -> Vec<Line<'static>> {
    let accent = Style::default().fg(t.accent).bold();
    let warn = Style::default().fg(t.tool);
    let dim = Style::default().fg(t.system);
    let Some(&i) = p.matches.get(p.selected) else {
        return vec![Line::styled(lang.pref(NoMatch), warn)];
    };
    let f = FIELDS[i];
    let mut lines = vec![Line::styled(f.key, accent)];
    let preview = p.preview.as_ref().and_then(|v| v.as_ref().ok());
    let current = &p.rows[i];
    let row = preview.map_or(current, |v| &v.row);
    if !matches!(f.kind, Kind::Environment | Kind::Action) {
        let mut add = |label, value: String, style| {
            lines.push(Line::from(vec![
                Span::styled(format!("{}  ", lang.pref(label)), dim),
                Span::styled(
                    truncate_to_width(
                        &value,
                        width.saturating_sub(crate::app::input_display_width(lang.pref(label)) + 2),
                    ),
                    style,
                ),
            ]))
        };
        for (label, v) in [(Global, &current.global), (Project, &current.project)] {
            add(label, lang.pref_value(v), Style::default());
        }
        if let Some(v) = preview {
            let label = match (v.reset, p.scope) {
                (true, Scope::Project) => Inherit,
                (true, Scope::Global) => Reset,
                _ => New,
            };
            add(
                label,
                lang.pref_value(&v.new_value),
                Style::default().fg(t.diff_add),
            );
        }
        add(Effective, lang.pref_value(&row.effective), accent);
        add(
            Source,
            lang.pref_origin(row.origin).into(),
            Style::default(),
        );
        add(Active, lang.pref_value(&row.active), Style::default());
        if p.scope == Scope::Project && (!f.project_allowed() || p.center.project_locked()) {
            lines.push(Line::styled(
                lang.pref(if !f.project_allowed() {
                    Restricted
                } else {
                    Unsafe
                }),
                warn,
            ));
        } else if f.editable() {
            let label = if preview.is_some_and(|v| v.overridden) {
                Override
            } else if preview.map_or_else(
                || {
                    f.immediate()
                        && !(f.key == "model"
                            && row.effective == baiji_app::preferences::DisplayValue::Automatic)
                },
                |v| v.immediate,
            ) {
                Immediate
            } else {
                Restart
            };
            lines.push(Line::styled(
                lang.pref(label),
                if matches!(label, Immediate) {
                    dim
                } else {
                    warn
                },
            ));
        }
        if preview.is_none() && row.pending {
            lines.push(Line::styled(lang.pref(Pending), warn));
        }
    } else if f.kind == Kind::Environment {
        lines.push(Line::styled(
            lang.pref_value(&row.effective),
            Style::default(),
        ));
    }
    if matches!(f.key, "ui.theme" | "ui.colors") {
        let mut config = p.center.ui();
        if let baiji_app::preferences::DisplayValue::Value(candidate) = &row.effective {
            if f.key == "ui.theme" {
                config.theme = candidate.clone();
            } else if let Ok(colors) = serde_json::from_str(candidate) {
                config.colors = colors;
            }
        }
        let sample = Theme::from_config(&config);
        let colors = [
            sample.user,
            sample.assistant,
            sample.accent,
            sample.code,
            sample.tool,
            sample.system,
            sample.diff_add,
            sample.diff_del,
            sample.error,
            sample.highlight,
        ];
        let swatches: Vec<_> = colors
            .into_iter()
            .map(|c| Span::styled("██ ", Style::default().fg(c)))
            .collect();
        lines.push(Line::from(swatches));
    }
    let description = lang.pref_description(f.key);
    if !description.is_empty() {
        lines.extend(
            wrap_by_width(description, width.max(1))
                .into_iter()
                .map(Line::from),
        );
    }
    lines.extend(
        wrap_by_width(&hint(f, lang, p), width.max(1))
            .into_iter()
            .map(|s| Line::styled(s, Style::default().fg(t.code))),
    );
    lines
}

pub(super) fn draw(frame: &mut Frame, app: &App) {
    let Some(p) = app.preferences.as_ref() else {
        return;
    };
    let lang = app.strings().lang;
    let t = app.theme();
    let area = if frame.area().width >= 100 && frame.area().height >= 26 {
        centered_rect(frame.area(), 94, 90)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let group = p.current().map_or(GROUPS[p.group], |f| f.group);
    let title = format!(
        " {}  ·  {}  /  {}  {}/{} ",
        lang.pref(Title),
        lang.pref_scope(p.scope),
        lang.pref_group(group),
        usize::from(!p.matches.is_empty()) + p.selected,
        p.matches.len()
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
    let keys = lang.pref(match p.step {
        Step::Browse => BrowseKeys,
        Step::Search => FindKeys,
        Step::Edit => EditKeys,
        Step::Confirm => ConfirmKeys,
    });
    let help = wrap_by_width(keys, width);
    let layout = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(help.len().min(2) as u16),
    ])
    .split(inner);
    let path =
        crate::markdown::sanitize(&p.center.path(p.scope).display().to_string()).replace('\n', " ");
    frame.render_widget(
        Paragraph::new(truncate_to_width(&path, width)).style(Style::default().fg(t.system)),
        layout[0],
    );
    let mut right = layout[1];
    if width >= 78 {
        let columns =
            Layout::horizontal([Constraint::Length(34), Constraint::Min(1)]).split(layout[1]);
        right = columns[1];
        let items = p.matches.iter().map(|&i| {
            let f = FIELDS[i];
            let key = f.key.strip_prefix("policy.").unwrap_or(f.key);
            let marker = if p.rows[i].pending { "*" } else { " " };
            ListItem::new(format!("{marker} {key}"))
        });
        let mut state =
            ListState::default().with_selected((!p.matches.is_empty()).then_some(p.selected));
        let list = List::new(items)
            .highlight_symbol("› ")
            .highlight_style(accent.bg(t.highlight));
        frame.render_stateful_widget(list, columns[0], &mut state);
    }
    frame.render_widget(
        Paragraph::new(details(p, lang, t, right.width as usize)),
        right,
    );
    let input = match p.step {
        Step::Search => format!(
            "/ {}",
            editor(
                p.filter.text(),
                p.filter.cursor(),
                false,
                width.saturating_sub(2)
            )
        ),
        Step::Edit => {
            let secret = p
                .current()
                .is_some_and(|f| matches!(f.kind, Kind::Key | Kind::Url))
                && !p.variable;
            format!(
                "› {}",
                editor(
                    p.input.text(),
                    p.input.cursor(),
                    secret,
                    width.saturating_sub(2)
                )
            )
        }
        Step::Confirm => format!(
            "{}  ·  {}",
            lang.pref_scope(p.scope),
            p.current().map_or("", |f| f.key)
        ),
        _ if !p.filter.text().is_empty() => format!("{}  {}", lang.pref(Search), p.filter.text()),
        _ => String::new(),
    };
    frame.render_widget(Paragraph::new(input).style(accent), layout[2]);
    let (notice, color) = match &p.preview {
        Some(Err(e)) => (lang.pref_error(*e).to_owned(), t.error),
        Some(Ok(_)) => (lang.pref(Ready).to_owned(), t.diff_add),
        _ if !p.notice.is_empty() => (p.notice.into(), t.tool),
        _ if p.center.ignored > 0 => (
            format!("{}  {}", lang.pref(Warnings), p.center.ignored),
            t.tool,
        ),
        _ => (String::new(), t.system),
    };
    frame.render_widget(
        Paragraph::new(notice).style(Style::default().fg(color)),
        layout[3],
    );
    frame.render_widget(
        Paragraph::new(help.join("\n")).style(Style::default().fg(t.accent)),
        layout[4],
    );
}
