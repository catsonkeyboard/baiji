//! 先完成全局配置，再装配会话。这里没有工具、MCP、聊天历史或模型对话。
use super::{App, InputBuffer, terminal, wizard};
use crate::{Lang, Strings, Theme, i18n};
use anyhow::Result;
use baiji_ai::{ModelInfo, VendorPreset};
use baiji_app::{
    ConfigConflict,
    setup::{Selection, Setup},
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::future::BoxFuture;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin},
    style::{Modifier, Style},
    widgets::{Block, BorderType, List, ListState, Paragraph, Wrap},
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Language,
    Vendor,
    Endpoint,
    Key,
    Model,
    Manual,
    Review,
}

impl Step {
    fn index(self) -> usize {
        match self {
            Self::Language => 0,
            Self::Vendor => 1,
            Self::Endpoint => 2,
            Self::Key => 3,
            Self::Model | Self::Manual => 4,
            Self::Review => 5,
        }
    }
}

struct Wizard<'a> {
    setup: &'a Setup,
    step: Step,
    lang: Lang,
    vendor: &'static VendorPreset,
    endpoint: Option<&'static str>,
    key: InputBuffer,
    model: InputBuffer,
    models: Vec<ModelInfo>,
    selected: usize,
    probe: Option<BoxFuture<'static, Vec<ModelInfo>>>,
    listed: bool,
    manual: bool,
    error: Option<&'static str>,
}

impl<'a> Wizard<'a> {
    fn new(setup: &'a Setup) -> Self {
        let cfg = setup.initial();
        let lang = cfg
            .ui
            .as_ref()
            .and_then(|u| Lang::parse(&u.language))
            .unwrap_or_default();
        let vendor = baiji_ai::find_vendor(&cfg.vendor).unwrap_or(&baiji_ai::all_vendors()[0]);
        let endpoint = cfg
            .endpoint
            .as_deref()
            .and_then(|name| vendor.find_endpoint(name))
            .map(|e| e.name);
        Self {
            setup,
            step: Step::Language,
            lang,
            vendor,
            endpoint,
            key: InputBuffer::new(),
            model: InputBuffer::new(),
            models: Vec::new(),
            selected: usize::from(lang == Lang::Zh),
            probe: None,
            listed: false,
            manual: false,
            error: None,
        }
    }

    fn selection(&self) -> Selection<'_> {
        Selection {
            vendor: self.vendor,
            endpoint: self.endpoint,
            key: self.key.text().trim(),
            model: (self.step == Step::Review).then(|| self.model.text().trim()),
            language: match self.lang {
                Lang::En => "en",
                Lang::Zh => "zh",
            },
        }
    }

    fn go(&mut self, step: Step) {
        self.probe = None;
        self.error = None;
        self.step = step;
        self.selected = match step {
            Step::Language => usize::from(self.lang == Lang::Zh),
            Step::Vendor => baiji_ai::all_vendors()
                .iter()
                .position(|v| v.id == self.vendor.id)
                .unwrap_or(0),
            Step::Endpoint => self
                .vendor
                .endpoint_names()
                .iter()
                .position(|&e| e == self.endpoint.unwrap_or("api"))
                .unwrap_or(0),
            Step::Model if !self.model.is_empty() => self
                .models
                .iter()
                .position(|entry| entry.id == self.model.text())
                .unwrap_or(self.models.len() + usize::from(!self.vendor.subscription())),
            _ => 0,
        };
    }

    fn back(&mut self) {
        self.go(match self.step {
            Step::Language => Step::Language,
            Step::Vendor => Step::Language,
            Step::Endpoint => Step::Vendor,
            Step::Key => Step::Endpoint,
            Step::Model if self.vendor.subscription() => Step::Vendor,
            Step::Model => Step::Key,
            Step::Manual => Step::Model,
            Step::Review if self.manual => Step::Manual,
            Step::Review => Step::Model,
        });
    }

    fn probe(&mut self) {
        let Ok(route) = self.setup.provider(&self.selection()) else {
            self.go(Step::Key);
            self.error = Some(self.lang.setup().invalid_key);
            return;
        };
        self.error = None;
        self.probe = Some(Box::pin(async move {
            let Ok(Ok(models)) =
                tokio::time::timeout(Duration::from_secs(15), baiji_ai::list_models(&route)).await
            else {
                return vec![];
            };
            // 不把服务端错误体、URL 或回显的凭证带到界面。
            models
                .into_iter()
                .filter(|model| {
                    let id = &model.id;
                    !id.trim().is_empty()
                        && !id.contains('$')
                        && !id.chars().any(char::is_control)
                        && !id.contains(&route.api_key)
                })
                .collect()
        }));
    }

    fn finish_probe(&mut self, models: Vec<ModelInfo>) {
        self.probe = None;
        self.listed = !models.is_empty();
        if self.listed {
            self.selected = models
                .iter()
                .position(|entry| entry.id == self.model.text())
                .unwrap_or(0);
            self.models = models;
        } else {
            self.models.clear();
            self.error = Some(self.lang.setup().failed);
            self.selected = self.models.len() + 1;
        }
    }

    fn enter(&mut self) {
        let text = self.lang.setup();
        match self.step {
            Step::Language => {
                self.lang = if self.selected == 0 {
                    Lang::En
                } else {
                    Lang::Zh
                };
                self.go(Step::Vendor);
            }
            Step::Vendor => {
                let vendor = &baiji_ai::all_vendors()[self.selected];
                if !self.setup.can_select(vendor) {
                    self.error = Some(text.restricted);
                    return;
                }
                if self.vendor.id != vendor.id {
                    self.key.clear();
                    self.model.clear();
                    self.endpoint = self
                        .setup
                        .initial()
                        .endpoint
                        .as_deref()
                        .filter(|_| self.setup.same_vendor(vendor))
                        .and_then(|name| vendor.find_endpoint(name))
                        .map(|e| e.name);
                    self.vendor = vendor;
                }
                if self.vendor.subscription() {
                    self.endpoint = None;
                    self.key.clear();
                    self.listed = false;
                    let id = if self.setup.same_vendor(self.vendor) {
                        self.setup.initial().configured_model()
                    } else {
                        None
                    };
                    self.models = vec![ModelInfo {
                        id: id.unwrap_or(baiji_ai::chatgpt::DEFAULT_MODEL).into(),
                        ..Default::default()
                    }];
                    self.go(Step::Model);
                } else {
                    self.go(Step::Endpoint);
                }
            }
            Step::Endpoint => {
                let endpoint = self
                    .selected
                    .checked_sub(1)
                    .map(|i| self.vendor.variants[i].name);
                if endpoint != self.endpoint {
                    self.model.clear();
                }
                self.endpoint = endpoint;
                self.go(Step::Key);
            }
            Step::Key => {
                if self.setup.provider(&self.selection()).is_err() {
                    self.error = Some(text.invalid_key);
                    return;
                }
                self.listed = false;
                self.models.clear();
                let cfg = self.setup.initial();
                let same = self.setup.same_vendor(self.vendor)
                    && cfg.endpoint.as_deref().unwrap_or("api") == self.endpoint.unwrap_or("api");
                let saved = same.then(|| cfg.configured_model()).flatten();
                let default = self
                    .endpoint
                    .and_then(|name| self.vendor.find_endpoint(name))
                    .and_then(|v| v.default_model);
                if let Some(id) = saved.or(default) {
                    self.models.push(ModelInfo {
                        id: id.to_owned(),
                        ..Default::default()
                    });
                }
                self.go(Step::Model);
            }
            Step::Model => {
                if let Some(entry) = self.models.get(self.selected) {
                    self.model.set(&entry.id);
                    self.manual = false;
                    self.go(Step::Review);
                } else if self.selected == self.models.len() && !self.vendor.subscription() {
                    self.probe();
                } else {
                    self.go(Step::Manual);
                }
            }
            Step::Manual => {
                let id = self.model.text().trim();
                if id.is_empty() || id.contains('$') || id.chars().any(char::is_control) {
                    self.error = Some(text.invalid_model);
                    return;
                }
                self.manual = true;
                self.go(Step::Review);
            }
            Step::Review => {}
        }
    }

    fn handle(&mut self, event: Event) -> Option<Finish> {
        let input = match self.step {
            Step::Key => Some(&mut self.key),
            Step::Manual => Some(&mut self.model),
            _ => None,
        };
        if let Event::Paste(value) = event {
            if let Some(input) = input {
                self.error = None;
                input.insert_str(&super::sanitize_paste(&value));
            }
            return None;
        }
        let Event::Key(key) = event else { return None };
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.code == KeyCode::Esc
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('c' | 'C')))
        {
            return Some(Finish::Cancelled);
        }
        if key.code == KeyCode::BackTab {
            self.back();
        } else if self.step == Step::Model && matches!(key.code, KeyCode::Char('m' | 'M')) {
            self.go(Step::Manual);
        } else if self.probe.is_some() {
            return None;
        } else if key.code == KeyCode::Enter {
            self.enter();
        } else if let Some(input) = input {
            self.error = None;
            App::edit_key(input, key);
        } else if self.step == Step::Review && matches!(key.code, KeyCode::Char('s' | 'S')) {
            let text = self.lang.setup();
            match self.setup.save(&self.selection()) {
                Ok(config) => return Some(Finish::Saved(Box::new(config))),
                Err(err) => {
                    self.error = Some(match err.downcast_ref::<ConfigConflict>() {
                        Some(ConfigConflict::Changed) => text.conflict,
                        Some(ConfigConflict::Busy) => Strings::for_lang(self.lang).cmd_config_busy,
                        _ => text.cannot_save,
                    });
                }
            }
        } else {
            let len = match self.step {
                Step::Language => 2,
                Step::Vendor => baiji_ai::all_vendors().len(),
                Step::Endpoint => 1 + self.vendor.variants.len(),
                Step::Model => self.models.len() + if self.vendor.subscription() { 1 } else { 2 },
                _ => 1,
            };
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.selected = (self.selected + 1).min(len - 1)
                }
                KeyCode::Home => self.selected = 0,
                KeyCode::End => self.selected = len - 1,
                _ => return None,
            }
            self.error = None;
        }
        None
    }

    fn draw(&self, frame: &mut Frame) {
        let ui = self.setup.initial().ui.as_ref();
        let theme = ui.map(Theme::from_config).unwrap_or_default();
        let t = self.lang.setup();
        let strings = Strings::for_lang(self.lang);
        let width = frame.area().width;
        let area = frame.area().inner(Margin {
            horizontal: width.saturating_sub(94) / 2 + u16::from(width > 32),
            vertical: frame.area().height.saturating_sub(22) / 2,
        });
        let mut title = format!(
            " baiji  ·  {} / 6  ·  {} ",
            self.step.index() + 1,
            t.steps[self.step.index()]
        );
        if matches!(self.step, Step::Key | Step::Model | Step::Manual) {
            title.push_str(&format!(
                "· {} / {} ",
                self.vendor.id,
                self.endpoint.unwrap_or("api")
            ));
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(title)
            .border_style(Style::default().fg(theme.accent));
        let inner = block.inner(area).inner(Margin {
            horizontal: 1,
            vertical: 0,
        });
        frame.render_widget(block, area);
        let hint = match self.step {
            Step::Key => {
                let keep = self.setup.has_saved_key(self.vendor);
                i18n::fill(
                    if keep { t.reuse } else { t.key_hint },
                    &[&format!("${}", self.vendor.api_key_env)],
                )
            }
            Step::Model if self.probe.is_some() => strings.wizard_fetching.into(),
            Step::Model if self.vendor.subscription() => self.lang.subscription_hint().into(),
            Step::Model => t.select.into(),
            Step::Manual => strings.wizard_manual_prompt.into(),
            _ => t.global.into(),
        };
        let footer = match self.step {
            Step::Review => t.review,
            Step::Key | Step::Manual => t.input,
            _ => t.navigate,
        };
        let note = self
            .error
            .or_else(|| self.setup.custom_route().then_some(t.custom));
        let [hint_area, body, status, keys] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(if note.is_some() { 2 } else { 0 }),
            Constraint::Length(2),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(hint).wrap(Wrap { trim: false }), hint_area);
        if let Some(note) = note {
            frame.render_widget(
                Paragraph::new(note)
                    .style(Style::default().fg(theme.error))
                    .wrap(Wrap { trim: false }),
                status,
            );
        }
        frame.render_widget(
            Paragraph::new(footer)
                .style(Style::default().fg(theme.accent))
                .wrap(Wrap { trim: false }),
            keys,
        );

        let rows = match self.step {
            Step::Language => vec!["English".to_owned(), "简体中文".to_owned()],
            Step::Vendor => wizard::vendor_rows(),
            Step::Endpoint if self.setup.custom_route() => self
                .vendor
                .endpoint_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            Step::Endpoint => wizard::endpoint_rows(self.vendor, &strings),
            Step::Key | Step::Manual => {
                let line = if self.step == Step::Key {
                    wizard::masked_input(&self.key, body.width.saturating_sub(2) as usize)
                } else {
                    let (a, b) = self.model.text().split_at(self.model.cursor());
                    format!("{a}▏{b}")
                };
                frame.render_widget(
                    Paragraph::new(format!("› {line}"))
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.user)),
                    body,
                );
                return;
            }
            Step::Model => {
                if self.probe.is_some() {
                    return;
                }
                let mut rows: Vec<_> = self.models.iter().map(|m| m.id.clone()).collect();
                if !self.vendor.subscription() {
                    rows.push(t.check.into());
                }
                rows.push(strings.wizard_manual_entry.into());
                rows
            }
            Step::Review => {
                let choice = self.selection();
                let key_kind = if self.vendor.subscription() {
                    "ChatGPT · codex login"
                } else if choice.key.is_empty() && self.setup.has_saved_key(self.vendor) {
                    t.kept
                } else if choice.key.is_empty() || choice.key.starts_with('$') {
                    t.reference
                } else {
                    t.literal
                };
                let probe = if self.listed && !self.manual {
                    t.listed
                } else {
                    t.manual
                };
                let review = format!(
                    "{}    {}\n{}    {}\n{}    {}\n{}    {}\n{}    {}\n\n{}",
                    t.steps[0],
                    choice.language,
                    t.steps[1],
                    self.vendor.display_name,
                    t.steps[2],
                    if self.vendor.subscription() {
                        "Codex CLI"
                    } else {
                        self.endpoint.unwrap_or("api")
                    },
                    t.steps[3],
                    key_kind,
                    t.steps[4],
                    self.model.text().trim(),
                    probe
                );
                frame.render_widget(Paragraph::new(review).wrap(Wrap { trim: false }), body);
                return;
            }
        };
        let mut state = ListState::default().with_selected(Some(self.selected));
        frame.render_stateful_widget(
            List::new(rows).highlight_symbol("› ").highlight_style(
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.highlight)
                    .add_modifier(Modifier::BOLD),
            ),
            body,
            &mut state,
        );
    }
}

enum Finish {
    Cancelled,
    Saved(Box<baiji_app::AppConfig>),
}

async fn next_event() -> std::io::Result<Event> {
    while !event::poll(Duration::ZERO)? {
        tokio::time::sleep(Duration::from_millis(32)).await;
    }
    event::read()
}

/// 不启动常驻键盘线程，避免向导退出后与主 TUI 争抢输入。
pub async fn run_setup(
    setup: &Setup,
    cache: Option<&baiji_app::ModelManager>,
) -> Result<Option<Lang>> {
    let mut wizard = Wizard::new(setup);
    let mut terminal = ratatui::try_init()?;
    terminal::enable_input_modes();
    let result = async {
        loop {
            terminal.draw(|frame| wizard.draw(frame))?;
            let event = if let Some(probe) = &mut wizard.probe {
                tokio::select! {
                    event = next_event() => event?,
                    models = probe => {
                        wizard.finish_probe(models);
                        continue;
                    }
                }
            } else {
                next_event().await?
            };
            match wizard.handle(event) {
                Some(Finish::Cancelled) => break Ok(None),
                Some(Finish::Saved(config)) => {
                    if let Some(cache) = cache {
                        let info = wizard
                            .models
                            .iter()
                            .find(|m| Some(m.id.as_str()) == config.configured_model());
                        cache.prime_setup(&config, info).await?;
                    }
                    break Ok(Some(wizard.lang));
                }
                None => {}
            }
        }
    }
    .await;
    terminal::restore_input_modes();
    ratatui::try_restore()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};

    fn press(wizard: &mut Wizard<'_>, code: KeyCode) -> Option<Finish> {
        wizard.handle(Event::Key(KeyEvent::from(code)))
    }

    fn screen(wizard: &Wizard<'_>, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| wizard.draw(frame)).unwrap();
        term.backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn default_subscription_skips_keys_and_model_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let setup = Setup::open(&path).unwrap();
        let mut w = Wizard::new(&setup);
        w.enter();
        w.enter();
        assert_eq!(w.step, Step::Model);
        assert_eq!(w.vendor.id, "chatgpt");
        assert!(w.probe.is_none() && w.key.is_empty());
        w.enter();
        assert_eq!(w.step, Step::Review);
        assert!(screen(&w, 110, 26).contains("codex login"));
        assert!(matches!(
            press(&mut w, KeyCode::Char('s')),
            Some(Finish::Saved(_))
        ));
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(data["api_key"].is_null());
        assert_eq!(data["model"], baiji_ai::chatgpt::DEFAULT_MODEL);
    }

    #[test]
    fn first_run_masks_key_and_only_saves_on_the_review_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".baiji/config.json");
        let setup = Setup::open(&path).unwrap();
        let mut wizard = Wizard::new(&setup);
        assert!(screen(&wizard, 84, 24).contains("Language"));
        press(&mut wizard, KeyCode::Down);
        wizard.enter();
        assert_eq!(wizard.lang, Lang::Zh);
        wizard.selected = baiji_ai::all_vendors()
            .iter()
            .position(|v| v.id == "glm")
            .unwrap();
        wizard.enter();
        assert_eq!(wizard.vendor.id, "glm");
        wizard.selected = wizard
            .vendor
            .endpoint_names()
            .iter()
            .position(|v| *v == "coding")
            .unwrap();
        wizard.enter();
        assert_eq!(wizard.endpoint, Some("coding"));
        assert!(screen(&wizard, 90, 24).contains("$ZHIPU_API_KEY"));
        wizard.handle(Event::Paste("synthetic-credential".into()));
        for (width, height) in [(10, 5), (45, 14), (90, 24)] {
            let rendered = screen(&wizard, width, height);
            assert!(!rendered.contains("synthetic"));
            if width >= 45 {
                assert!(rendered.contains("•••"));
            }
        }
        wizard.enter();
        assert_eq!(wizard.step, Step::Model);
        assert!(wizard.probe.is_none());
        press(&mut wizard, KeyCode::Char('m'));
        wizard.enter();
        assert!(wizard.error.is_some());
        wizard.handle(Event::Paste("MyModel-7".into()));
        wizard.enter();
        assert_eq!(wizard.step, Step::Review);
        // TestBackend 用空单元格填充中文字符的第二列。
        let review = screen(&wizard, 100, 24).replace(' ', "");
        assert!(review.contains("MyModel-7") && review.contains("明文"));
        assert!(!review.contains("synthetic"));
        assert!(press(&mut wizard, KeyCode::Enter).is_none());
        assert!(!path.exists());
        assert!(matches!(
            press(&mut wizard, KeyCode::Char('s')),
            Some(Finish::Saved(_))
        ));
        let cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(cfg["ui"]["language"], "zh");
        assert_eq!(cfg["endpoint"], "coding");
        assert_eq!(cfg["model"], "MyModel-7");
    }

    #[test]
    fn invalid_reference_backtracking_and_cancellation_are_safe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let setup = Setup::open(&path).unwrap();
        let mut wizard = Wizard::new(&setup);
        wizard.go(Step::Key);
        wizard.key.set("$BAIJI_INVALID_TEST_UNRESOLVED_472");
        wizard.enter();
        assert_eq!(wizard.step, Step::Key);
        assert!(wizard.error.is_some() && wizard.probe.is_none());
        press(&mut wizard, KeyCode::BackTab);
        press(&mut wizard, KeyCode::BackTab);
        assert_eq!(wizard.step, Step::Vendor);
        press(&mut wizard, KeyCode::Home);
        wizard.enter();
        assert_eq!(wizard.vendor.id, "openai");
        assert!(wizard.key.is_empty());
        assert!(matches!(
            press(&mut wizard, KeyCode::Esc),
            Some(Finish::Cancelled)
        ));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn discovery_can_be_cancelled_and_a_failed_list_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let setup = Setup::open(&path).unwrap();
        let mut wizard = Wizard::new(&setup);
        wizard.vendor = baiji_ai::find_vendor("openai").unwrap();
        wizard.go(Step::Key);
        wizard.key.set("synthetic-key");
        wizard.enter();
        wizard.enter();
        assert!(wizard.probe.is_some());
        press(&mut wizard, KeyCode::Char('m'));
        assert_eq!(wizard.step, Step::Manual);
        assert!(wizard.probe.is_none());
        wizard.back();
        wizard.finish_probe(vec![]);
        assert!(wizard.error.is_some());
        press(&mut wizard, KeyCode::Up);
        wizard.enter();
        assert!(wizard.probe.is_some());
        let model = ModelInfo {
            id: "Fixture-7".into(),
            context_length: Some(8192),
            ..Default::default()
        };
        wizard.finish_probe(vec![model]);
        wizard.enter();
        assert_eq!(wizard.step, Step::Review);
        assert_eq!(wizard.model.text(), "Fixture-7");
        assert!(screen(&wizard, 88, 22).contains("listing succeeded"));
        let Some(Finish::Saved(config)) = press(&mut wizard, KeyCode::Char('S')) else {
            panic!("expected a saved configuration");
        };
        let manager = baiji_app::ModelManager::default();
        manager
            .prime_setup(&config, wizard.models.first())
            .await
            .unwrap();
        assert_eq!(manager.cached_models(), ["Fixture-7"]);
    }
}
