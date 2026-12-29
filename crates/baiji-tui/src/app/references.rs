//! File completion, per-session selection and immutable send previews.
use super::{App, ChatLine, UiEvent, split_slash};
use baiji_app::references::{self, Completion, References, Selection};
use baiji_harness::ContextReport;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::{sync::mpsc, task::JoinHandle};

pub(crate) enum Panel {
    Loading(JoinHandle<anyhow::Result<Loaded>>),
    Paths {
        matches: Completion,
        selected: usize,
        marked: Vec<usize>,
    },
    Context {
        body: String,
        scroll: usize,
        page: usize,
        max: usize,
    },
    Review {
        text: String,
        refs: References,
        focus: usize,
        jump: bool,
        report: Option<ContextReport>,
        details: Option<String>,
        scroll: usize,
        page: usize,
        max: usize,
    },
}

pub(crate) enum Loaded {
    Paths(Option<Completion>),
    Review(String, References, Option<ContextReport>),
    Context(Selection, Option<ContextReport>, Option<usize>),
}

impl App {
    fn accepts_references(&self, text: &str) -> bool {
        split_slash(text).is_none_or(|(cmd, args)| {
            let action = args.to_ascii_lowercase();
            match cmd {
                "settings" | "models" | "route" | "memory" | "index" | "lsp" | "skills"
                | "subagents" | "projects" | "usage" | "chat" | "prompts" | "keys" | "copy"
                | "ui" => false,
                "plan" => !matches!(action.as_str(), "" | "on" | "off" | "approve"),
                "goal" => {
                    !args.starts_with("edit ") && !matches!(action.as_str(), "" | "off" | "done")
                }
                "spec" => !matches!(
                    action.as_str(),
                    "" | "show" | "list" | "approve" | "off" | "done"
                ),
                _ => self.templates.iter().any(|(name, _)| name == cmd),
            }
        })
    }

    pub(super) fn complete_reference(&mut self) {
        let input = self.input.text();
        if self.agent_running
            || !input.contains('@')
            || !(self.accepts_references(input)
                || input.starts_with("/context pin ")
                || input.starts_with("/context exclude "))
        {
            return;
        }
        let root = self.workdir.clone();
        let text = input.to_owned();
        let cursor = self.input.cursor();
        let selection = self.selection.clone();
        self.reference_panel = Some(Panel::Loading(tokio::task::spawn_blocking(move || {
            selection.complete(&root, &text, cursor).map(Loaded::Paths)
        })));
    }

    pub(super) fn review_references(&mut self, text: &str) -> bool {
        if !self.accepts_references(text) {
            return false;
        }
        let explicit = references::has_references(text);
        // Steering messages and automatic continuations never inherit pins.
        if !explicit && (self.agent_running || self.selection.pins().is_empty()) {
            return false;
        }
        if self.agent_running {
            self.lines
                .push(ChatLine::System(self.strings.refs_busy.into()));
            self.jump_to_bottom();
        } else {
            let root = self.workdir.clone();
            let text = text.to_owned();
            let selection = self.selection.clone();
            let session = self.session.clone();
            self.reference_panel = Some(Panel::Loading(tokio::task::spawn_blocking(move || {
                let refs = selection.prepare(&root, &text)?;
                Ok(Loaded::Review(text, refs, session.context_report()))
            })));
        }
        true
    }

    pub(super) fn open_context(&mut self, args: &str) {
        if self.agent_running {
            if !args.is_empty() {
                self.lines
                    .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
                return;
            }
            self.show_references(Ok(Loaded::Context(
                self.selection.clone(),
                None,
                Some(self.active_attachments),
            )));
            return;
        }
        let change = if args.is_empty() {
            None
        } else {
            let (action, arg) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
            if !matches!(action, "pin" | "unpin" | "exclude" | "include") || arg.trim().is_empty() {
                self.lines
                    .push(ChatLine::System(self.strings.lang.context_usage().into()));
                return;
            }
            Some((action.to_owned(), arg.trim().to_owned()))
        };
        let mut selection = self.selection.clone();
        let root = self.workdir.clone();
        let session = self.session.clone();
        self.reference_panel = Some(Panel::Loading(tokio::task::spawn_blocking(move || {
            if let Some((action, arg)) = change {
                selection.update(&root, &action, &arg)?;
            }
            // A stale pin must not prevent inspecting or removing other rules.
            let cost = if selection.pins().is_empty() {
                Some(0)
            } else {
                selection.prepare(&root, "").ok().map(|refs| refs.tokens())
            };
            Ok(Loaded::Context(selection, session.context_report(), cost))
        })));
    }

    pub(super) async fn receive_references(panel: &mut Option<Panel>) -> anyhow::Result<Loaded> {
        let Some(Panel::Loading(task)) = panel else {
            return std::future::pending().await;
        };
        task.await?
    }

    pub(super) fn show_references(&mut self, result: anyhow::Result<Loaded>) {
        self.reference_panel = None;
        match result {
            Ok(Loaded::Paths(None)) => {}
            Ok(Loaded::Paths(Some(matches))) if matches.choices.is_empty() => {
                self.lines
                    .push(ChatLine::System(self.strings.refs_empty.into()));
                self.jump_to_bottom();
            }
            Ok(Loaded::Paths(Some(matches))) if matches.choices.len() == 1 => {
                self.insert_references(&matches, &[0]);
            }
            Ok(Loaded::Paths(Some(matches))) => {
                self.reference_panel = Some(Panel::Paths {
                    matches,
                    selected: 0,
                    marked: Vec::new(),
                });
            }
            Ok(Loaded::Review(text, refs, report)) => {
                self.reference_panel = Some(Panel::Review {
                    text,
                    refs,
                    report,
                    details: None,
                    focus: 0,
                    jump: false,
                    scroll: 0,
                    page: 1,
                    max: 0,
                });
            }
            Ok(Loaded::Context(selection, report, cost)) => {
                self.selection = selection;
                self.input.clear();
                self.reference_panel = Some(Panel::Context {
                    body: self.strings.lang.context_summary(
                        report,
                        cost,
                        &self.selection,
                        self.context_tokens,
                        self.tokens_saved,
                    ),
                    scroll: 0,
                    page: 1,
                    max: 0,
                });
            }
            Err(error) => self.reference_error(error),
        }
    }

    fn reference_error(&mut self, error: anyhow::Error) {
        let detail = crate::markdown::sanitize(&format!("{error:#}"));
        self.lines.push(ChatLine::System(crate::i18n::fill(
            self.strings.refs_error,
            &[&detail],
        )));
        self.jump_to_bottom();
    }

    fn insert_references(&mut self, matches: &Completion, indices: &[usize]) {
        let mut value = indices
            .iter()
            .map(|i| {
                let mut name = references::mention(&matches.choices[*i]);
                name.push_str(&matches.suffix);
                name
            })
            .collect::<Vec<_>>()
            .join(" ");
        let directory = indices.len() == 1 && matches.choices[indices[0]].ends_with('/');
        if !directory && self.input.text().len() == matches.span.end {
            value.push(' ');
        }
        self.input.replace(matches.span.clone(), &value);
        if directory && value.ends_with('"') {
            self.input.move_left();
        }
    }

    pub(super) async fn handle_reference_key(
        &mut self,
        key: KeyEvent,
        tx: &mpsc::Sender<UiEvent>,
    ) -> bool {
        if key.code == KeyCode::Esc {
            self.reference_panel = None;
            return false;
        }
        let plain = key.modifiers == KeyModifiers::NONE;
        let Some(panel) = self.reference_panel.as_mut() else {
            return false;
        };
        match panel {
            Panel::Loading(_) => {}
            Panel::Paths {
                matches,
                selected,
                marked,
            } => match key.code {
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => *selected = (*selected + 1).min(matches.choices.len() - 1),
                KeyCode::Home => *selected = 0,
                KeyCode::End => *selected = matches.choices.len() - 1,
                KeyCode::PageUp => *selected = selected.saturating_sub(7),
                KeyCode::PageDown => *selected = (*selected + 7).min(matches.choices.len() - 1),
                KeyCode::Char(' ') if plain => {
                    if marked.contains(selected) {
                        marked.retain(|i| i != selected);
                    } else if marked.len() < references::MAX_ITEMS
                        && !self.input.text().starts_with("/context ")
                    {
                        marked.push(*selected);
                    }
                }
                KeyCode::Tab | KeyCode::Enter => {
                    if marked.is_empty() {
                        marked.push(*selected);
                    }
                    if let Some(Panel::Paths {
                        matches, marked, ..
                    }) = self.reference_panel.take()
                    {
                        self.insert_references(&matches, &marked);
                    }
                }
                _ => {}
            },
            Panel::Context {
                scroll, page, max, ..
            } => {
                if key.code == KeyCode::Char('q') {
                    self.reference_panel = None;
                } else {
                    scroll_panel(key.code, scroll, *page, *max);
                }
            }
            Panel::Review {
                scroll,
                page,
                max,
                refs,
                focus,
                jump,
                report,
                details,
                ..
            } => {
                if plain && key.code == KeyCode::Char('c') {
                    if details.take().is_none() {
                        *details = Some(self.strings.lang.context_summary(
                            *report,
                            Some(refs.tokens()),
                            &self.selection,
                            self.context_tokens,
                            self.tokens_saved,
                        ));
                    } else {
                        *jump = true;
                    }
                    *scroll = 0;
                } else if details.is_some() || !plain {
                    scroll_panel(key.code, scroll, *page, *max);
                } else {
                    match key.code {
                        KeyCode::Left | KeyCode::Right | KeyCode::Char('1'..='8') => {
                            let index = match key.code {
                                KeyCode::Left => focus.saturating_sub(1),
                                KeyCode::Right => *focus + 1,
                                KeyCode::Char(n) => n as usize - '1' as usize,
                                _ => unreachable!(),
                            };
                            if index < refs.items().len() {
                                *focus = index;
                                *jump = true;
                            }
                        }
                        KeyCode::Char('p') if !refs.items().is_empty() => {
                            if let Err(error) = self.selection.toggle_pin(&refs.items()[*focus]) {
                                self.reference_panel = None;
                                self.reference_error(error);
                            } else {
                                *jump = true;
                            }
                        }
                        KeyCode::Char('d' | 'x') if !refs.items().is_empty() => {
                            if key.code == KeyCode::Char('x') {
                                if let Err(error) = self.selection.exclude_preview(refs, *focus) {
                                    self.reference_panel = None;
                                    self.reference_error(error);
                                    return false;
                                }
                            } else {
                                refs.remove(*focus);
                            }
                            *focus = (*focus).min(refs.items().len().saturating_sub(1));
                            *jump = true;
                        }
                        KeyCode::Char('y') => {
                            if let Some(Panel::Review { text, refs, .. }) =
                                self.reference_panel.take()
                            {
                                self.selection.remember(&refs);
                                return self
                                    .submit_prepared(
                                        tx,
                                        text,
                                        (!refs.items().is_empty()).then_some(refs),
                                    )
                                    .await;
                            }
                        }
                        _ => scroll_panel(key.code, scroll, *page, *max),
                    }
                }
            }
        }
        false
    }
}

fn scroll_panel(key: KeyCode, scroll: &mut usize, page: usize, max: usize) {
    *scroll = match key {
        KeyCode::Up => scroll.saturating_sub(1),
        KeyCode::Down => (*scroll + 1).min(max),
        KeyCode::PageUp => scroll.saturating_sub(page),
        KeyCode::PageDown => (*scroll + page).min(max),
        KeyCode::Home => 0,
        KeyCode::End => max,
        _ => *scroll,
    };
}
