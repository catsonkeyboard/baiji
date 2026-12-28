//! The side panel owns its stream. Closing it drops the only receiver and
//! aborts the local request, independently of main-task cancellation.
use super::{App, ChatLine};
use baiji_ai::Role;
use baiji_app::side_question::{Finish, SideQuestion, Update};
use crossterm::event::KeyCode;

pub(crate) struct Panel {
    pub question: String,
    pub context_count: usize,
    pub answer: String,
    pub finish: Option<Finish>,
    stream: Option<SideQuestion>,
    pub offset: usize,
    pub max: usize,
    pub page: usize,
}

impl Panel {
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(panel) = active.as_mut() else {
            return std::future::pending().await;
        };
        let Some(request) = panel.stream.as_mut() else {
            return std::future::pending().await;
        };
        match request.recv().await.unwrap_or(Update::End(Finish::Failed)) {
            Update::Text(text) => panel.answer.push_str(&text),
            Update::End(status) => {
                panel.finish = Some(status);
                panel.stream = None;
                if matches!(status, Finish::Failed | Finish::Timeout) {
                    panel.answer.clear();
                }
            }
        }
    }
}

impl App {
    pub(super) fn start_btw(&mut self, args: &str) {
        if self.images.running.is_some() {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return;
        }
        let args = args.trim();
        let plain = args == "--no-context"
            || args
                .strip_prefix("--no-context")
                .is_some_and(|s| s.starts_with(char::is_whitespace));
        // A typo in the opt-out flag must never send context unexpectedly.
        if !plain && args.starts_with("--") {
            self.lines.push(ChatLine::System(
                self.strings.lang.commands().btw_usage.into(),
            ));
            return;
        }
        let question = if plain {
            args["--no-context".len()..].trim()
        } else {
            args
        };
        let recent = std::iter::once((Role::Assistant, self.streaming.as_str()))
            .chain(self.lines.iter().rev().filter_map(|line| match line {
                ChatLine::User(text) if !text.starts_with('/') => Some((Role::User, text.as_str())),
                ChatLine::Assistant(text) => Some((Role::Assistant, text.as_str())),
                _ => None,
            }))
            .take(if plain { 0 } else { usize::MAX });
        if let Some(stream) = self.session.side_question(question, recent) {
            self.btw = Some(Panel {
                question: question.to_owned(),
                context_count: stream.context_count,
                answer: String::new(),
                finish: None,
                stream: Some(stream),
                offset: 0,
                max: 0,
                page: 1,
            });
        } else {
            self.lines.push(ChatLine::System(
                self.strings.lang.commands().btw_usage.into(),
            ));
        }
    }

    pub(super) fn btw_key(&mut self, code: KeyCode) {
        let Some(panel) = self.btw.as_mut() else {
            return;
        };
        match code {
            KeyCode::Esc | KeyCode::Char('q') => self.btw = None,
            KeyCode::Up => panel.offset = panel.offset.saturating_sub(1),
            KeyCode::Down => panel.offset = (panel.offset + 1).min(panel.max),
            KeyCode::PageUp => panel.offset = panel.offset.saturating_sub(panel.page),
            KeyCode::PageDown => panel.offset = (panel.offset + panel.page).min(panel.max),
            KeyCode::Home => panel.offset = 0,
            KeyCode::End => panel.offset = panel.max,
            _ => {}
        }
    }
}
