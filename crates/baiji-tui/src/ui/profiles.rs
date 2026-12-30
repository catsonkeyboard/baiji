use super::*;
use crate::app::profiles::{Mode, Panel};
use crate::i18n::profiles::Word::*;
use baiji_app::profiles::{Card, Change, Check, FIELDS, Field};

fn details(p: &Panel, lang: Lang, t: Theme, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let accent = Style::default().fg(t.accent).bold();
    let muted = Style::default().fg(t.system);
    let warn = Style::default().fg(t.tool);
    let normal = Style::default().fg(t.code);
    let w = |label| lang.profile(label);
    let mut add = |text: &str, style| {
        rows.extend(
            wrap_by_width(text, width.max(1))
                .into_iter()
                .map(|s| Line::styled(s, style)),
        );
    };
    if let Mode::Form(i) = p.mode {
        let f = FIELDS[i];
        add(
            &format!(
                "{}  ·  {}/{}  {}",
                w(if p.draft.editing() { Edit } else { Create }),
                i + 1,
                FIELDS.len(),
                lang.profile_field(f)
            ),
            accent,
        );
        let choices = p.draft.choices(f);
        if !choices.is_empty() {
            add(&choices.join("  ·  "), normal);
        }
        if f == Field::Key
            && let Some(v) = baiji_ai::find_vendor(p.draft.value(Field::Vendor))
        {
            if v.subscription() {
                add(lang.subscription_hint(), accent);
            } else {
                add(&format!("{}   ${}", v.display_name, v.api_key_env), accent);
            }
        }
        let hint = match f {
            Field::Name => NameHint,
            Field::Gateway => UrlHint,
            Field::Key => KeyHint,
            Field::Model => ModelHint,
            Field::Vendor => Vendor,
            _ => Optional,
        };
        if f != Field::Key
            || !baiji_ai::find_vendor(p.draft.value(Field::Vendor))
                .is_some_and(|v| v.subscription())
        {
            add(
                w(hint),
                if matches!(f, Field::Gateway | Field::Key) {
                    warn
                } else {
                    normal
                },
            );
        }
        if p.draft.editing() {
            add(w(ClearStars), muted);
        }
        return rows;
    }
    let card = p.library.card(&p.name);
    let selected: &Card = match &p.mode {
        Mode::Review(v) => {
            add(lang.profile_change(v.change), accent);
            &v.card
        }
        Mode::Consent(r) => {
            add(w(if r.check == Check::List { List } else { Test }), accent);
            &r.card
        }
        _ => match &card {
            Ok(c) => c,
            Err(e) => {
                add(lang.profile_error(*e), warn);
                return rows;
            }
        },
    };
    add(
        &format!(
            "{}  ·  {}  ·  {}",
            selected.name, selected.vendor, selected.protocol
        ),
        accent,
    );
    add(
        &format!(
            "{}  {}",
            w(if selected.custom { Custom } else { Preset }),
            selected.origin
        ),
        normal,
    );
    add(
        &format!(
            "{}  {}",
            w(Key),
            w(if selected.ready { Ready } else { Missing })
        ),
        if selected.ready { muted } else { warn },
    );
    add(
        &format!(
            "{}  {}",
            w(Default),
            selected.model.as_deref().unwrap_or(w(Auto))
        ),
        normal,
    );
    if let Some(vision) = &selected.vision {
        add(&format!("{}  {vision}", w(Image)), normal);
    }
    match &p.mode {
        Mode::Review(v) => {
            if v.applies {
                add(w(History), warn);
                if p.library.project_override {
                    add(w(Project), warn);
                }
            } else if matches!(v.change, Change::Edit | Change::Create) {
                add(w(Parked), normal);
            }
            if v.change == Change::Edit {
                add(w(ClearStars), warn);
            }
        }
        Mode::Consent(r) => add(
            w(if r.check == Check::List {
                FetchInfo
            } else {
                TestInfo
            }),
            warn,
        ),
        _ => {
            let Some(m) = p.results.get(p.selected) else {
                add(w(NoModel), warn);
                return rows;
            };
            let limits = baiji_ai::model_limits(&m.id, Some(m));
            add(&format!("› {}", m.id), accent);
            if let Some(title) = m.display_name.as_deref().filter(|s| *s != m.id) {
                add(title, normal);
            }
            if let Some(owner) = &m.owned_by {
                add(&format!("{}  {owner}", w(Owner)), muted);
            }
            add(
                &format!(
                    "{}  {}  ·  {}",
                    w(Context),
                    limits.context_length,
                    w(if limits.discovered {
                        Reported
                    } else {
                        Estimated
                    })
                ),
                normal,
            );
            add(
                &format!(
                    "{}  {}",
                    w(Output),
                    limits
                        .max_output_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| w(Unknown).into())
                ),
                normal,
            );
            for (label, state) in [
                (Vision, m.capabilities.vision),
                (Tools, m.capabilities.tools),
                (Reasoning, m.capabilities.reasoning),
            ] {
                add(
                    &format!(
                        "{}  {}",
                        w(label),
                        w(match state {
                            Some(true) => Yes,
                            Some(false) => No,
                            None => Unknown,
                        })
                    ),
                    if state == Some(true) {
                        Style::default().fg(t.diff_add)
                    } else {
                        normal
                    },
                );
            }
            if p.library.project_override {
                add(w(Project), warn);
            }
        }
    }
    rows
}

pub(super) fn draw(frame: &mut Frame, app: &App) {
    let Some(p) = &app.profiles else { return };
    let lang = app.strings().lang;
    let t = app.theme();
    let w = |label| lang.profile(label);
    let accent = Style::default().fg(t.accent).bold();
    let area = if frame.area().width >= 108 && frame.area().height >= 30 {
        centered_rect(frame.area(), 94, 90)
    } else {
        frame.area()
    };
    let title = format!(
        " {}  ·  {}  {} / {} ",
        w(Title),
        w(Live),
        p.library.active(),
        p.running.as_deref().unwrap_or(w(Auto))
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
    let guide = w(match p.mode {
        Mode::Form(_) => Wizard,
        Mode::Review(_) | Mode::Consent(_) => Confirm,
        Mode::Search | Mode::Manual => Input,
        Mode::Waiting => Wait,
        Mode::Browse => Browse,
    });
    let keys = wrap_by_width(guide, width);
    let layout = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(keys.len().min(3) as u16),
    ])
    .split(inner);
    let names = p.library.names();
    let index = names.iter().position(|s| *s == p.name).unwrap_or_default();
    let heading = format!(
        " {} {}/{}  ‹ {} ›   ·   {}  {}/{}  {}",
        w(Profile),
        index + 1,
        names.len(),
        p.name,
        lang.profile_filter(p.filter),
        usize::from(!p.results.is_empty()) + p.selected,
        p.results.len(),
        p.query
    );
    frame.render_widget(Paragraph::new(heading).style(accent), layout[0]);
    let mut right = layout[1];
    if width >= 76 && matches!(p.mode, Mode::Browse | Mode::Search | Mode::Waiting) {
        let split = Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(right);
        right = split[1];
        let favorites = p.library.favorites(&p.name);
        let items = p.results.iter().map(|m| {
            let star = if favorites.contains(&m.id) {
                "★"
            } else {
                " "
            };
            let marker = if p.name == p.library.active() && Some(&m.id) == p.running.as_ref() {
                "●"
            } else {
                " "
            };
            ListItem::new(truncate_to_width(
                &format!("{star}{marker} {}", m.id),
                split[0].width.saturating_sub(3) as usize,
            ))
        });
        let list = ratatui::widgets::List::new(items)
            .highlight_symbol("› ")
            .highlight_style(accent.bg(t.highlight));
        let mut state =
            ListState::default().with_selected((!p.results.is_empty()).then_some(p.selected));
        frame.render_stateful_widget(list, split[0], &mut state);
    }
    frame.render_widget(
        Paragraph::new(details(p, lang, t, right.width as usize)),
        right,
    );
    let field = match p.mode {
        Mode::Form(i) => Some((
            lang.profile_field(FIELDS[i]),
            matches!(FIELDS[i], Field::Key | Field::Gateway),
        )),
        Mode::Manual => Some((w(Manual), false)),
        Mode::Search => Some((w(Search), false)),
        _ => None,
    };
    if let Some((label, secret)) = field {
        let value = preferences::editor(
            p.input.text(),
            p.input.cursor(),
            secret,
            width.saturating_sub(crate::app::input_display_width(label) + 3),
        );
        frame.render_widget(
            Paragraph::new(format!("{label}  {value}")).style(accent),
            layout[2],
        );
    }
    let (message, color) = if let Some(e) = p.error {
        (lang.profile_error(e).to_owned(), t.error)
    } else if let Some(word) = p.notice {
        (w(word).to_owned(), t.diff_add)
    } else if matches!(p.mode, Mode::Browse)
        && let Some(result) = &p.measured
    {
        let label = if result.check == Check::List {
            format!("{} · {}", w(List), result.count)
        } else {
            format!("{} · {}", w(Test), result.model.as_deref().unwrap_or(""))
        };
        let state = if let Some(error) = result.error {
            error.as_str()
        } else if result.check == Check::List && result.count == 0 {
            w(Empty)
        } else {
            w(Success)
        };
        (
            format!("{label}  ·  {state}  ·  {} ms", result.ms),
            if result.error.is_some() {
                t.error
            } else {
                t.diff_add
            },
        )
    } else {
        (String::new(), t.system)
    };
    frame.render_widget(
        Paragraph::new(message).style(Style::default().fg(color)),
        layout[3],
    );
    frame.render_widget(Paragraph::new(keys.join("\n")).style(accent), layout[4]);
}
