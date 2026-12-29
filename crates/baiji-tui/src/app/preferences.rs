//! Local settings never enter the composer, prompt history or model messages.
use super::*;
use crate::i18n::Lang;
pub(crate) use crate::i18n::preferences::Word;
use baiji_app::preferences::{
    Center, Edit, Error, FIELDS, Field, GROUPS, Kind, Live, Preview, Row, Scope,
};

#[derive(PartialEq, Eq, Copy, Clone)]
pub(crate) enum Step {
    Browse,
    Search,
    Edit,
    Confirm,
}

pub(crate) struct Panel {
    pub center: Center,
    live: Live,
    pub rows: Vec<Row>,
    pub scope: Scope,
    pub group: usize,
    pub selected: usize,
    pub matches: Vec<usize>,
    pub filter: InputBuffer,
    pub step: Step,
    pub input: InputBuffer,
    pub variable: bool,
    reset: bool,
    pub preview: Option<Result<Preview, Error>>,
    pub notice: &'static str,
}

impl Panel {
    fn find(&mut self, lang: Lang) {
        let q = self.filter.text().trim().to_lowercase();
        self.matches = FIELDS
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let matched = if q.is_empty() {
                    f.group == GROUPS[self.group]
                } else {
                    f.key.to_lowercase().contains(&q)
                        || f.group.contains(&q)
                        || lang.pref_group(f.group).to_lowercase().contains(&q)
                        || lang.pref_description(f.key).to_lowercase().contains(&q)
                };
                matched.then_some(i)
            })
            .collect();
        self.selected = 0;
    }

    pub fn current(&self) -> Option<Field> {
        self.matches.get(self.selected).map(|&i| FIELDS[i])
    }

    fn browse(&mut self) {
        self.step = Step::Browse;
        self.input.clear();
        self.variable = false;
        self.reset = false;
        self.preview = None;
    }

    fn validate(&mut self, f: Field) {
        let value = self.value();
        let edit = if self.reset {
            Edit::Reset
        } else {
            Edit::Set(&value)
        };
        self.preview = Some(self.center.preview(f.key, self.scope, edit, &self.live));
    }

    fn value(&self) -> String {
        if self.variable {
            format!("${}", self.input.text().trim().trim_start_matches('$'))
        } else {
            self.input.text().to_string()
        }
    }

    pub(super) fn paste(&mut self, text: &str, lang: Lang) {
        match self.step {
            Step::Search => {
                if self.filter.text().len() + text.len() <= 120 {
                    self.filter
                        .insert_str(&sanitize_paste(text).replace('\n', " "));
                    self.find(lang);
                }
            }
            Step::Edit => {
                let Some(f) = self.current() else { return };
                if self.input.text().len() + text.len() > 32768
                    || (f.kind == Kind::Key && text.trim().chars().any(char::is_control))
                {
                    self.preview = Some(Err(Error::Invalid));
                    return;
                }
                self.input.insert_str(
                    &sanitize_paste(text.trim_end_matches(['\r', '\n'])).replace('\n', " "),
                );
                self.validate(f);
            }
            _ => {}
        }
    }

    fn begin(&mut self, f: Field, code: KeyCode) -> Result<(), Error> {
        let initial = self.center.initial(f.key, self.scope)?;
        self.reset = code == KeyCode::Char('r');
        self.variable = code == KeyCode::Char('e') || (!self.reset && f.group == "env");
        self.step = Step::Edit;
        if !self.reset {
            if f.kind == Kind::Bool {
                self.input
                    .set(if initial == "true" { "false" } else { "true" });
            } else if self.variable {
                self.input
                    .set(self.center.recommended_env().unwrap_or_default());
            } else {
                self.input.set(initial);
            }
        }
        self.validate(f);
        if f.kind == Kind::Bool || self.reset {
            if let Some(Err(e)) = self.preview {
                self.browse();
                return Err(e);
            }
            self.step = Step::Confirm;
        }
        Ok(())
    }

    fn edit_key(&mut self, key: KeyEvent, f: Field) {
        match key.code {
            KeyCode::Esc => self.browse(),
            KeyCode::Enter if matches!(self.preview, Some(Ok(_))) => self.step = Step::Confirm,
            KeyCode::Up | KeyCode::Down if let Kind::Choice(choices) = f.kind => {
                let n = choices.len();
                let i = choices
                    .iter()
                    .position(|&v| v == self.input.text())
                    .unwrap_or_default();
                self.input
                    .set(choices[(i + if key.code == KeyCode::Up { n - 1 } else { 1 }) % n]);
                self.validate(f);
            }
            _ => {
                if self.input.text().len() >= 32768
                    && matches!(key.code, KeyCode::Char(_))
                    && key.modifiers.is_empty()
                {
                    return;
                }
                if App::edit_key(&mut self.input, key) {
                    self.validate(f);
                }
            }
        }
    }
}

impl App {
    fn live_settings(&self, center: &Center) -> Live {
        center.live_ui(
            &self.session,
            &self.settings,
            self.auto,
            self.verification.automatic,
            &self.ui,
        )
    }

    pub(super) fn open_settings(&mut self, args: &str) {
        self.input.clear();
        let lang = self.strings.lang;
        if self.agent_running || self.verification.running || self.lifecycle.pending.is_some() {
            self.lines
                .push(ChatLine::System(lang.pref(Word::Busy).into()));
            return;
        }
        let mut args = args.split_whitespace().peekable();
        let scope = match args.peek() {
            Some(&"project") => {
                args.next();
                Scope::Project
            }
            Some(&"global") => {
                args.next();
                Scope::Global
            }
            _ => Scope::Global,
        };
        let target = args.next().unwrap_or("model");
        let group = GROUPS
            .iter()
            .position(|&g| g == target || FIELDS.iter().any(|f| f.group == g && f.key == target));
        let Some(group) = group.filter(|_| args.next().is_none()) else {
            self.lines
                .push(ChatLine::System(lang.pref(Word::Usage).into()));
            return;
        };
        let center = match Center::open(&self.config_path, &self.workdir) {
            Ok(c) => c,
            Err(e) => {
                self.lines.push(ChatLine::System(lang.pref_error(e).into()));
                return;
            }
        };
        let live = self.live_settings(&center);
        let mut p = Panel {
            rows: center.rows(&live),
            live,
            center,
            scope,
            group,
            selected: 0,
            matches: Vec::new(),
            filter: InputBuffer::new(),
            input: InputBuffer::new(),
            variable: false,
            reset: false,
            step: Step::Browse,
            preview: None,
            notice: "",
        };
        p.find(lang);
        p.selected = p
            .matches
            .iter()
            .position(|&i| FIELDS[i].key == target)
            .unwrap_or_default();
        self.preferences = Some(p);
    }

    fn save_setting(&mut self, p: &mut Panel, f: Field) -> Result<(), Error> {
        let Some(Ok(preview)) = &p.preview else {
            return Err(Error::Invalid);
        };
        if self.agent_running || self.verification.running || self.lifecycle.pending.is_some() {
            return Err(Error::Busy);
        }
        let value = p.value();
        let edit = if p.reset {
            Edit::Reset
        } else {
            Edit::Set(&value)
        };
        self.session
            .save_preference(&mut p.center, f.key, p.scope, edit, &mut self.settings)?;
        if preview.immediate && !preview.overridden {
            match f.key {
                key if key.starts_with("ui.") => {
                    // A hot edit must not apply other unreviewed changes from disk.
                    let saved = p.center.ui();
                    let mut ui = self.ui.clone();
                    match key {
                        "ui.theme" => ui.theme = saved.theme,
                        "ui.language" => ui.language = saved.language,
                        "ui.colors" => ui.colors = saved.colors,
                        "ui.shortcuts" => ui.shortcuts = saved.shortcuts,
                        "ui.mouse" => ui.mouse = saved.mouse,
                        "ui.clipboard" => ui.clipboard = saved.clipboard,
                        "ui.layout" => ui.layout = saved.layout,
                        "ui.input_rows" => ui.input_rows = saved.input_rows,
                        "ui.show_todos" => ui.show_todos = saved.show_todos,
                        "ui.fold_tools" => ui.fold_tools = saved.fold_tools,
                        _ => {}
                    }
                    self.apply_ui(ui);
                }
                "policy.auto_continue" => self.auto.enabled = p.center.auto().enabled,
                "policy.auto_continue_max_turns" => self.auto.max_turns = p.center.auto().max_turns,
                "policy.auto_verify" => {
                    self.verification.automatic = self.session.verification().automatic
                }
                "model" => {
                    self.status_hint = settings::status_hint(&self.settings);
                    self.context_budget = self.session.context_budget() as u64;
                    self.context_tokens = 0;
                }
                _ => {}
            }
            if let Some(summary) = self.session.startup_settings_summary(self.auto) {
                self.settings_summary = summary;
            }
        }
        p.live = self.live_settings(&p.center);
        p.rows = p.center.rows(&p.live);
        Ok(())
    }

    pub(super) fn preference_key(&mut self, key: KeyEvent, tx: &mpsc::Sender<UiEvent>) {
        let Some(mut p) = self.preferences.take() else {
            return;
        };
        let lang = self.strings.lang;
        p.notice = "";
        let current = p.current();
        match p.step {
            Step::Search => match key.code {
                KeyCode::Esc => {
                    p.filter.clear();
                    p.find(lang);
                    p.browse();
                }
                KeyCode::Enter if current.is_some() => p.browse(),
                _ => {
                    if (p.filter.text().len() < 120
                        || !matches!(key.code, KeyCode::Char(_))
                        || !key.modifiers.is_empty())
                        && Self::edit_key(&mut p.filter, key)
                    {
                        p.find(lang);
                    }
                }
            },
            Step::Edit => {
                if let Some(f) = current {
                    p.edit_key(key, f)
                }
            }
            Step::Confirm => match key.code {
                KeyCode::Char('y')
                    if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
                {
                    if let Some(f) = current {
                        p.notice = match self.save_setting(&mut p, f) {
                            Ok(()) => self.strings.lang.pref(Word::Saved),
                            Err(e) => lang.pref_error(e),
                        };
                    }
                    p.browse();
                }
                KeyCode::Esc | KeyCode::Char('n') => p.browse(),
                _ => {}
            },
            Step::Browse => match key.code {
                KeyCode::Esc if !p.filter.text().is_empty() => {
                    p.filter.clear();
                    p.find(lang);
                }
                KeyCode::Esc => return,
                KeyCode::Tab | KeyCode::BackTab => {
                    p.scope = if p.scope == Scope::Global {
                        Scope::Project
                    } else {
                        Scope::Global
                    }
                }
                KeyCode::Left | KeyCode::Right => {
                    let n = GROUPS.len();
                    p.group = (p.group + if key.code == KeyCode::Left { n - 1 } else { 1 }) % n;
                    p.filter.clear();
                    p.find(lang);
                }
                KeyCode::Home => p.selected = 0,
                KeyCode::End => p.selected = p.matches.len().saturating_sub(1),
                KeyCode::Up => p.selected = p.selected.saturating_sub(1),
                KeyCode::PageUp => p.selected = p.selected.saturating_sub(6),
                KeyCode::Down | KeyCode::PageDown => {
                    p.selected = (p.selected + if key.code == KeyCode::Down { 1 } else { 6 })
                        .min(p.matches.len().saturating_sub(1));
                }
                KeyCode::Char('/') => p.step = Step::Search,
                KeyCode::F(5) => match Center::open(&self.config_path, &self.workdir) {
                    Ok(center) => {
                        p.rows = center.rows(&p.live);
                        p.center = center;
                        p.notice = lang.pref(Word::Reload);
                    }
                    Err(e) => p.notice = lang.pref_error(e),
                },
                KeyCode::Enter | KeyCode::Char('e' | 'r') if let Some(f) = current => {
                    if f.kind == Kind::Action && key.code == KeyCode::Enter {
                        match f.key {
                            "/route" => self.route_command(""),
                            "/models" => self.open_profiles(""),
                            "/permissions mcp" => self.permissions_command("mcp"),
                            "/verify plan" => self.verify_command("plan", tx),
                            _ => self.permissions_command(""),
                        }
                        return;
                    }
                    if p.scope == Scope::Project && self.plan_mode {
                        p.notice = lang.pref(Word::Plan);
                    } else if f.kind == Kind::Route
                        && key.code == KeyCode::Enter
                        && p.scope == Scope::Global
                    {
                        self.wizard = Some(ConfigWizard::new(
                            &self.settings.vendor,
                            self.settings.endpoint.as_deref(),
                        ));
                        return;
                    } else if (key.code != KeyCode::Char('e') || f.kind == Kind::Key)
                        && let Err(e) = p.begin(f, key.code)
                    {
                        p.notice = lang.pref_error(e);
                    }
                }
                _ => {}
            },
        }
        self.preferences = Some(p);
    }
}
