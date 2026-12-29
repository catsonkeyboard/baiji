use super::*;
use crate::i18n::lsp::Word::*;
use baiji_app::lsp::Action;

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |v| lang.lsp_word(v);
    let Some(p) = app.lsp.as_mut() else { return };
    let area = if frame.area().width >= 100 && frame.area().height >= 26 {
        centered_rect(frame.area(), 92, 86)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let title = p
        .report
        .as_ref()
        .map_or(w(Title), |r| lang.lsp_action(r.action));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(format!(" LSP · {title} "), accent));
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
    if let Some(l) = p.confirm {
        let server = &p.statuses[p.selected].server;
        let text = format!("{} · {}\n\n{}", l.name(), server, w(Confirm));
        frame.render_widget(
            Paragraph::new(text)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .style(accent),
            inner,
        );
        return;
    }
    let keys = w(if p.source.is_some() {
        SourceKeys
    } else if p.report.is_some() {
        ReportKeys
    } else {
        Keys
    });
    let footer = wrap_by_width(keys, width);
    let [body, notice, hint] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(footer.len().min(3) as u16),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(footer.join("\n")).style(accent), hint);
    if let Some(e) = p.error {
        frame.render_widget(
            Paragraph::new(lang.lsp_error(e)).style(Style::default().fg(t.tool)),
            notice,
        );
    }
    let mut rows = Vec::new();
    let mut add = |s: &str, style: Style| {
        for line in s.lines() {
            for text in wrap_by_width(line, width) {
                rows.push(Line::styled(text, style));
            }
        }
    };
    let normal = Style::default().fg(t.code);
    if let (Some(source), Some(loc)) = (&p.source, p.location()) {
        add(&format!("{}:{}:{}", loc.path, loc.line, loc.column), accent);
        for (n, text) in source {
            let at = *n == loc.line;
            add(
                &format!("{} {n:>5}  {text}", if at { "›" } else { " " }),
                if at { accent.bg(t.highlight) } else { normal },
            );
        }
    } else if let Some(r) = &p.report {
        add(&r.path, accent);
        if r.pending {
            add(w(Pending), normal);
        } else if r.action == Action::Diagnostics {
            let (errors, warnings) = r.counts();
            add(
                &format!(
                    "{errors} {} · {warnings} {}",
                    w(ErrorCount),
                    w(WarningCount)
                ),
                normal,
            );
            if !r.pulled && !r.versioned {
                add(w(Unversioned), normal);
            }
        } else if !r.text.is_empty() {
            add(&r.text, normal);
        } else if r.locations.is_empty() {
            add(w(Empty), normal);
        }
        if r.omitted > 0 {
            add(&format!("{} {}", r.omitted, w(Omitted)), normal);
        }
        let count = r.locations.len() + r.diagnostics.len();
        if count > 0 {
            let n = (body.height as usize / 2).clamp(1, 10);
            let start = (p.selected + 1).saturating_sub(n);
            for i in start..(start + n).min(count) {
                let label = if let Some(d) = r.diagnostics.get(i) {
                    format!(
                        "{}:{}  {}  {}  {}",
                        d.location.line,
                        d.location.column,
                        d.severity,
                        d.source.as_deref().unwrap_or_default(),
                        d.code.as_deref().unwrap_or_default()
                    )
                } else {
                    let loc = &r.locations[i];
                    format!("{}:{}:{}", loc.path, loc.line, loc.column)
                };
                let selected = p.selected == i;
                let line = format!(
                    "{} {}/{}  {label}",
                    if selected { "›" } else { " " },
                    i + 1,
                    count
                );
                add(
                    &truncate_to_width(&line, width),
                    if selected {
                        accent.bg(t.highlight)
                    } else {
                        normal
                    },
                );
            }
            if let Some(d) = r.diagnostics.get(p.selected) {
                add(&d.message, normal);
            }
        }
    } else {
        for (i, s) in p.statuses.iter().enumerate() {
            let state = w(if !s.enabled {
                Disabled
            } else if s.busy {
                Loading
            } else if s.running {
                Running
            } else if !s.installed {
                Missing
            } else {
                Ready
            });
            let mode = w(if s.automatic { Automatic } else { Manual });
            let selected = i == p.selected;
            add(
                &format!(
                    "{} {:<11} {:<28}  {state} · {mode} · {} {}",
                    if selected { "›" } else { " " },
                    s.language.name(),
                    s.server,
                    s.documents,
                    w(Documents)
                ),
                if selected {
                    accent.bg(t.highlight)
                } else {
                    normal
                },
            );
        }
        add(w(Usage), normal);
    }
    p.max = rows.len().saturating_sub(body.height as usize);
    p.scroll = p.scroll.min(p.max);
    frame.render_widget(
        Paragraph::new(rows).scroll((p.scroll.min(u16::MAX as usize) as u16, 0)),
        body,
    );
}
