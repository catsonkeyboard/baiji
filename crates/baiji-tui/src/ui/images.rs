use super::*;
use crate::i18n::images::Word::*;
use baiji_app::vision::Snapshot;
use ratatui::style::Color;

fn thumbnail(frame: &mut Frame, area: Rect, image: &Snapshot) {
    if area.is_empty() {
        return;
    }
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let scale = (area.width as f64 / w as f64).min(area.height as f64 * 2.0 / h as f64);
    let cols = ((w as f64 * scale).round() as u16).clamp(1, area.width);
    let rows = ((h as f64 * scale / 2.0).round() as u16).clamp(1, area.height);
    let color = |x: u16, y: u32| {
        let [r, g, b] = image.rgb(
            u32::from(x) * w / u32::from(cols),
            y * h / (2 * u32::from(rows)),
        );
        Color::Rgb(r, g, b)
    };
    let buf = frame.buffer_mut();
    for row in 0..rows {
        for col in 0..cols {
            let x = area.x + (area.width - cols) / 2 + col;
            let y = area.y + (area.height - rows) / 2 + row;
            let top = u32::from(row) * 2;
            buf[(x, y)]
                .set_char('▀')
                .set_fg(color(col, top))
                .set_bg(color(col, top + 1));
        }
    }
}

pub(super) fn draw(frame: &mut Frame, app: &App) {
    let Some(panel) = app.images.panel.as_ref() else {
        return;
    };
    let t = app.theme();
    let lang = app.strings().lang;
    let word = |w| lang.image(w);
    let accent = Style::default().fg(t.accent).bold();
    let batch = &app.images.batch;
    let area = if frame.area().width >= 90 && frame.area().height >= 24 {
        centered_rect(frame.area(), 90, 90)
    } else {
        frame.area()
    };
    let title = format!(
        " {}  ·  {}  ·  {} ",
        word(if panel.prompt().is_some() {
            Review
        } else {
            Title
        }),
        lang.image_count(batch.items().len()),
        crate::app::format_bytes(batch.bytes())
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
    let Some(image) = batch.items().get(panel.selected).filter(|_| !panel.busy) else {
        let hint = if panel.busy {
            word(Loading).to_owned()
        } else {
            format!("{}\n{}", word(Empty), word(Ready))
        };
        frame.render_widget(
            Paragraph::new(wrap_by_width(&hint, width).join("\n")),
            inner,
        );
        return;
    };
    let info = &image.info;
    let file = format!(
        "{}/{}  {}  ·  {}×{}  ·  {}  ·  {}",
        panel.selected + 1,
        batch.items().len(),
        info.name,
        info.width,
        info.height,
        info.mime_type,
        crate::app::format_bytes(info.bytes)
    );
    let mut footer = Vec::new();
    if let Some(input) = &panel.editing {
        footer.push(Line::styled(word(Edit), accent));
        footer.push(Line::from(preferences::editor(
            input.text(),
            input.cursor(),
            false,
            width,
        )));
    } else {
        footer.push(Line::styled(
            format!(
                "{}  {} / {}",
                word(Model),
                app.image_vendor(),
                app.image_model().as_deref().unwrap_or(word(Missing))
            ),
            accent,
        ));
        if let Some(prompt) = panel.prompt() {
            let summary = format!(
                "{}  {}  ·  {}",
                word(Refs),
                panel.refs(),
                prompt.replace('\n', " ")
            );
            footer.push(Line::from(truncate_to_width(&summary, width)));
        }
        footer.extend(
            wrap_by_width(word(Metadata), width)
                .into_iter()
                .map(|s| Line::styled(s, Style::default().fg(t.tool))),
        );
        footer.push(Line::from(word(Keys)));
        footer.push(Line::styled(
            word(if panel.prompt().is_some() {
                Send
            } else {
                Ready
            }),
            accent,
        ));
    }
    if let Some(error) = panel.error {
        footer.push(Line::styled(
            lang.image_error(error),
            Style::default().fg(t.error),
        ));
    }
    let [head, body, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(footer.len() as u16),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(truncate_to_width(&file, width)).style(Style::default().fg(t.code)),
        head,
    );
    thumbnail(frame, body, image);
    frame.render_widget(Paragraph::new(footer), bottom);
}
