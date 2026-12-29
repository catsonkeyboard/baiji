use super::*;
use crate::{
    app::projects::{Input, Kind, Review as Action},
    i18n::projects::Word::*,
};
use baiji_app::projects::{Edit, Start};
use std::path::Path;

fn path(p: &Path) -> String {
    crate::markdown::sanitize(&p.to_string_lossy())
}

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme();
    let lang = app.strings().lang;
    let w = |key| lang.projects(key);
    let Some(p) = app.projects.as_mut() else {
        return;
    };
    let area = if frame.area().width >= 92 && frame.area().height >= 24 {
        centered_rect(frame.area(), 92, 84)
    } else {
        frame.area()
    };
    let accent = Style::default().fg(t.accent).bold();
    let plain = Style::default().fg(t.code);
    let muted = Style::default().fg(t.system);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(format!(" {} · F8 ", w(Title)), accent));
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
    let keys = w(if p.review.is_some() {
        Confirm
    } else if p.editing.is_some() {
        EditKeys
    } else {
        Keys
    });
    let keys = wrap_by_width(keys, width);
    let [body, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(keys.len().min(4) as u16),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), footer);
    if let Some(review) = &p.review {
        let mut lines = Vec::new();
        let mut add = |s: &str, style: Style| {
            for line in wrap_by_width(s, width) {
                lines.push(Line::styled(line, style))
            }
        };
        match review {
            Action::List(action, entry) => {
                let title = match action {
                    Edit::Pin(true) => Pin,
                    Edit::Pin(false) => Unpin,
                    _ => Forget,
                };
                add(w(title), accent);
                add(&path(entry), plain);
            }
            Action::Switch(target) => {
                let title = match target.start {
                    Start::New => New,
                    Start::Latest => Open,
                    Start::Resume(_) => Review,
                };
                add(w(title), accent);
                add(&format!("{}  {}", w(Current), path(&p.root)), muted);
                add(&format!("→ {}", path(&target.root)), accent);
                for old in &p.extra {
                    if !target.extra.contains(old) {
                        add(&format!("− {}  {}", w(Detach), path(old)), plain);
                    }
                }
                for dir in &target.extra {
                    add(
                        &format!(
                            "{} {}  {}",
                            if p.extra.contains(dir) { "·" } else { "+" },
                            w(Extra),
                            path(dir)
                        ),
                        plain,
                    );
                }
                if target.plan {
                    add(w(Plan), accent)
                }
                if !target.extra.is_empty() {
                    add(w(Grant), Style::default().fg(t.tool))
                }
                add(w(Reset), muted);
            }
        }
        p.max = lines.len().saturating_sub(body.height as usize);
        frame.render_widget(
            Paragraph::new(lines).scroll((p.scroll.min(p.max) as u16, 0)),
            body,
        );
        return;
    }
    let [root, query, list, details, notice] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(2),
        Constraint::Length(3),
        Constraint::Length(2),
    ])
    .areas(body);
    frame.render_widget(
        Paragraph::new(format!("{}  {}", w(Current), path(&p.root))).style(muted),
        root,
    );
    let label = match p.editing {
        Some(Input::Open) => w(Editing),
        Some(Input::Attach) => w(Attach),
        _ => w(Filter),
    };
    let filter = if p.editing.is_some() {
        preferences::editor(
            p.input.text(),
            p.input.cursor(),
            false,
            width.saturating_sub(2).max(1),
        )
    } else {
        p.input.text().to_owned()
    };
    frame.render_widget(
        Paragraph::new(format!("{label}\n› {filter}")).style(accent),
        query,
    );
    let rows = p.visible();
    if rows.is_empty() {
        frame.render_widget(Paragraph::new(w(Empty)).style(muted), list);
    } else {
        let items = rows.iter().map(|row| {
            let kind = if !row.available {
                Missing
            } else {
                match row.kind {
                    Kind::Current => Current,
                    Kind::Recent if row.pinned => Pinned,
                    Kind::Recent => Recent,
                    Kind::Extra => Extra,
                    Kind::Global => Global,
                }
            };
            let name = row.path.file_name().and_then(|s| s.to_str()).unwrap_or("/");
            let label = format!(
                "{} {:<16}  {}  ·  {}",
                if row.pinned { "★" } else { " " },
                w(kind),
                crate::markdown::sanitize(name),
                path(&row.path)
            );
            ListItem::new(truncate_to_width(
                &label,
                list.width.saturating_sub(3) as usize,
            ))
            .style(if row.available { plain } else { muted })
        });
        let mut state = ListState::default().with_selected(Some(p.selected));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("› ")
                .highlight_style(accent.bg(t.highlight)),
            list,
            &mut state,
        );
        if let Some(row) = rows.get(p.selected) {
            frame.render_widget(
                Paragraph::new(wrap_by_width(&path(&row.path), width).join("\n")).style(plain),
                details,
            );
        }
    }
    if let Some(word) = p.notice {
        frame.render_widget(
            Paragraph::new(wrap_by_width(w(word), width).join("\n"))
                .style(Style::default().fg(t.tool)),
            notice,
        );
    }
}
