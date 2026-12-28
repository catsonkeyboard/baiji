//! Only the local composer can stage pictures. Neither steering nor automatic
//! follow-ups consume a draft. A send is bound to reviewed in-memory bytes.
use super::*;
use crate::i18n::images::Word;
use baiji_app::{
    references::{self, References},
    vision::{self, Batch, Error, Source},
};
use futures::future::BoxFuture;

pub(super) type Loaded = Result<(Batch, Option<String>), Error>;

#[derive(Default)]
pub(crate) struct State {
    pub batch: Batch,
    pub panel: Option<Panel>,
    pub running: Option<String>,
    model: Option<String>,
    loading: Option<BoxFuture<'static, Loaded>>,
}

pub(crate) struct Panel {
    pub selected: usize,
    pub editing: Option<InputBuffer>,
    pub error: Option<Error>,
    pub busy: bool,
    send: Option<(String, Option<References>)>,
}

impl Panel {
    fn new(selected: usize) -> Self {
        Self {
            selected,
            editing: None,
            error: None,
            busy: false,
            send: None,
        }
    }
    pub fn prompt(&self) -> Option<&str> {
        self.send.as_ref().map(|(s, _)| s.as_str())
    }
    pub fn refs(&self) -> usize {
        self.send
            .as_ref()
            .and_then(|(_, r)| r.as_ref())
            .map_or(0, |r| r.items().len())
    }
}

impl State {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    fn start(&mut self, future: BoxFuture<'static, Loaded>) {
        let mut panel = Panel::new(self.batch.items().len());
        panel.busy = true;
        self.panel = Some(panel);
        self.loading = Some(future);
    }
    pub(super) async fn receive(&mut self) -> Loaded {
        let Some(job) = self.loading.as_mut() else {
            return std::future::pending().await;
        };
        job.await
    }
    pub(super) fn paste(&mut self, text: &str) {
        if let Some(input) = self.panel.as_mut().and_then(|p| p.editing.as_mut())
            && input.text().len() + text.len() <= 256
        {
            input.insert_str(&sanitize_paste(text.trim()));
        }
    }
}

impl App {
    fn routed_vision(&self) -> Option<baiji_app::routing::Destination> {
        if self.images.model.is_some() {
            return None;
        }
        self.session
            .route_destination(baiji_app::routing::Purpose::Vision)
    }
    pub(crate) fn image_model(&self) -> Option<String> {
        self.images
            .model
            .clone()
            .or_else(|| self.routed_vision().map(|d| d.model))
            .or_else(|| self.session.vision_model(&self.settings).map(str::to_owned))
    }
    pub(crate) fn image_vendor(&self) -> String {
        self.routed_vision()
            .map_or_else(|| self.settings.vendor.clone(), |d| d.vendor)
    }

    fn images_busy(&self) -> bool {
        self.agent_running || self.verification.running || self.lifecycle.pending.is_some()
    }
    pub(super) fn image_blocked(&mut self) {
        self.lines.push(ChatLine::System(
            self.strings.lang.image(Word::Blocked).into(),
        ));
    }
    fn image_files(&mut self, paths: Vec<String>, prompt: Option<String>) {
        let root = self.workdir.clone();
        let selection = self.selection.clone();
        let current = self.images.batch.clone();
        self.images.start(Box::pin(async move {
            let batch =
                tokio::task::spawn_blocking(move || current.with_files(&root, &selection, &paths))
                    .await
                    .map_err(|_| Error::Decode)??;
            Ok((batch, prompt))
        }));
    }

    pub(super) fn intercept_images(&mut self, text: &str) -> bool {
        if let Some((cmd, args)) = split_slash(text) {
            if cmd == "image" {
                self.input.clear();
                self.image_command(args);
                return true;
            }
            if !self.images.batch.is_empty() && cmd != "quit" {
                self.image_blocked();
                return true;
            }
            if cmd == "quit" {
                self.images.clear();
            }
            return false;
        }
        if let Some((prompt, paths)) = references::split_images(text) {
            if self.images_busy() {
                self.image_blocked();
            } else {
                self.image_files(paths, Some(prompt));
            }
            return true;
        }
        if !self.images.batch.is_empty() && text.is_empty() {
            self.image_command("");
            return true;
        }
        false
    }

    pub(super) fn image_command(&mut self, args: &str) {
        if self.images_busy() {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return;
        }
        let args = args.trim();
        let (cmd, value) = args
            .split_once(char::is_whitespace)
            .map_or((args, ""), |(k, v)| (k, v.trim()));
        match cmd {
            "" => self.images.panel = Some(Panel::new(0)),
            "paste" | "capture" if value.is_empty() => {
                let source = if cmd == "paste" {
                    Source::Clipboard
                } else {
                    Source::Region
                };
                let batch = self.images.batch.clone();
                self.images.start(Box::pin(async move {
                    Ok((vision::capture(batch, source).await?, None))
                }));
            }
            "add" if !value.is_empty() => {
                let path = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(value);
                self.image_files(vec![path.to_owned()], None);
            }
            "clear" if value.is_empty() => self.images.clear(),
            "remove"
                if let Ok(i) = value.parse::<usize>()
                    && i > 0
                    && i <= self.images.batch.items().len() =>
            {
                self.images.batch.remove(i - 1);
                if self.images.batch.is_empty() {
                    self.images.clear();
                }
            }
            "model"
                if !self.images.batch.is_empty()
                    && vision::valid_model(value)
                    && value != self.settings.api_key =>
            {
                self.images.model = (value != "default").then(|| value.into());
                self.images.panel = Some(Panel::new(0));
            }
            _ => self.lines.push(ChatLine::System(
                self.strings.lang.image(Word::Usage).into(),
            )),
        }
    }

    pub(super) fn show_images(&mut self, result: Loaded) {
        self.images.loading = None;
        self.images.panel = None;
        match result {
            Ok((batch, prompt)) => {
                let first = self.images.batch.items().len();
                self.images.batch = batch;
                if let Some(text) = prompt {
                    self.input.set(&text);
                    if !text.is_empty() && split_slash(&text).is_none() {
                        if !self.review_references(&text) {
                            self.review_images(text, None);
                        }
                        return;
                    }
                }
                self.images.panel = Some(Panel::new(first));
            }
            Err(e) => {
                self.lines
                    .push(ChatLine::System(self.strings.lang.image_error(e)));
                self.jump_to_bottom();
            }
        }
    }
    pub(super) fn review_images(&mut self, text: String, refs: Option<References>) {
        if self.images_busy() || split_slash(&text).is_some() {
            self.image_blocked();
            return;
        }
        let mut panel = Panel::new(0);
        panel.send = Some((text, refs));
        self.images.panel = Some(panel);
    }

    fn send_images(&mut self, panel: &mut Panel, tx: &mpsc::Sender<UiEvent>) -> Result<(), Error> {
        if self.images_busy() || self.images.batch.is_empty() {
            return Err(Error::Cancelled);
        }
        let model = self.image_model().ok_or(Error::Model)?;
        let vendor = self.image_vendor();
        let vision = if self.routed_vision().is_some() {
            None
        } else {
            self.session.vision_route(&self.settings, &model)?
        };
        let (text, references) = panel.send.take().ok_or(Error::Cancelled)?;
        let (input, images) = std::mem::take(&mut self.images.batch).attach(text.clone());
        self.images.clear();
        self.images.running = Some(format!("{vendor} · {model}"));
        self.input.clear();
        self.history.record(&text);
        self.lines.push(ChatLine::user(&input));
        self.auto_turns = 0;
        self.spawn_action(
            SessionAction::Conversation(RunRequest {
                input,
                images,
                references,
                vision,
            }),
            tx.clone(),
        );
        self.jump_to_bottom();
        Ok(())
    }
    pub(super) fn image_key(&mut self, key: KeyEvent, tx: &mpsc::Sender<UiEvent>) {
        let Some(mut panel) = self.images.panel.take() else {
            return;
        };
        panel.error = None;
        if let Some(input) = &mut panel.editing {
            match key.code {
                KeyCode::Esc => panel.editing = None,
                KeyCode::Enter => {
                    let model = input.text().trim();
                    if model.is_empty() || model == "default" {
                        self.images.model = None;
                        panel.editing = None;
                    } else if vision::valid_model(model) && model != self.settings.api_key {
                        self.images.model = Some(model.to_string());
                        panel.editing = None;
                    } else {
                        panel.error = Some(Error::Model);
                    }
                }
                _ => {
                    Self::edit_key(input, key);
                }
            }
        } else if key.code == KeyCode::Esc {
            self.images.loading = None;
            return;
        } else if !panel.busy && key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
            let len = self.images.batch.items().len();
            match key.code {
                KeyCode::Left | KeyCode::Up => panel.selected = panel.selected.saturating_sub(1),
                KeyCode::Right | KeyCode::Down => {
                    panel.selected = (panel.selected + 1).min(len.saturating_sub(1))
                }
                KeyCode::Char('d') if len > 0 => {
                    self.images.batch.remove(panel.selected);
                    if len == 1 {
                        self.images.clear();
                        return;
                    }
                    panel.selected = panel.selected.min(len - 2);
                }
                KeyCode::Char('x') => {
                    self.images.clear();
                    return;
                }
                KeyCode::Char('m') if len > 0 => {
                    let mut input = InputBuffer::new();
                    input.set(self.image_model().unwrap_or_default());
                    panel.editing = Some(input);
                }
                KeyCode::Char('y') if panel.send.is_some() => {
                    match self.send_images(&mut panel, tx) {
                        Ok(()) => return,
                        Err(e) => panel.error = Some(e),
                    }
                }
                KeyCode::Enter if panel.send.is_none() => return,
                _ => {}
            }
        }
        self.images.panel = Some(panel);
    }
}
