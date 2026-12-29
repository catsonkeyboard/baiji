//! Local, non-chat commands. Starting a language server authorizes that
//! language for this workspace session only. Paste never accepts the prompt.
use super::*;
use crate::i18n::lsp::Word;
use baiji_app::lsp::{self, Error, Language, Manager, Query, Report, Status};
use tokio::task::JoinHandle;

#[derive(Clone)]
enum Command {
    Status,
    Start(Language, bool),
    Stop(Option<Language>),
    Query(Query),
}
impl Command {
    fn parse(args: &str) -> lsp::Result<Self> {
        let (action, target) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let target = target.trim();
        let lang = || Language::parse(target).ok_or(Error::Language);
        match action {
            "" | "status" if target.is_empty() => Ok(Self::Status),
            "start" | "restart" => Ok(Self::Start(lang()?, action == "restart")),
            "stop" if target == "all" => Ok(Self::Stop(None)),
            "stop" => Ok(Self::Stop(Some(lang()?))),
            _ => Query::parse(action, target).map(Self::Query),
        }
    }
}
pub(crate) struct Panel {
    manager: Manager,
    command: Command,
    pub statuses: Vec<Status>,
    pub report: Option<Report>,
    pub selected: usize,
    pub confirm: Option<Language>,
    pub error: Option<Error>,
    pub source: Option<Vec<(usize, String)>>,
    pub scroll: usize,
    pub max: usize,
    worker: Option<JoinHandle<lsp::Result<Option<Report>>>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(job) = self.worker.take() {
            job.abort();
        }
    }
}
impl Panel {
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    pub fn location(&self) -> Option<&lsp::Location> {
        let r = self.report.as_ref()?;
        r.locations
            .get(self.selected)
            .or_else(|| r.diagnostics.get(self.selected).map(|d| &d.location))
    }
    fn run(&mut self, command: Command, approved: bool) {
        self.command = command.clone();
        self.error = None;
        self.confirm = None;
        self.report = None;
        self.source = None;
        self.scroll = 0;
        self.max = 0;
        let language = match &command {
            Command::Status => {
                self.statuses = self.manager.statuses();
                return;
            }
            Command::Start(l, _) => Some(*l),
            Command::Query(q) => q.language().ok(),
            Command::Stop(_) => None,
        };
        if let Some(lang) = language {
            self.selected = Language::ALL.iter().position(|l| *l == lang).unwrap();
            if !self.manager.enabled() {
                self.error = Some(Error::Disabled);
                return;
            }
            if !approved && !self.manager.automatic(lang) {
                self.confirm = Some(lang);
                return;
            }
        }
        let manager = self.manager.clone();
        self.worker = Some(tokio::spawn(async move {
            match command {
                Command::Start(l, restart) => manager.start(l, restart).await?,
                Command::Stop(Some(l)) => manager.stop(l).await,
                Command::Stop(None) => manager.shutdown().await,
                Command::Query(q) => return manager.query(&q, true).await.map(Some),
                Command::Status => {}
            }
            Ok(None)
        }));
    }
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(job) = &mut p.worker else {
            return std::future::pending().await;
        };
        match job.await {
            Ok(Ok(report)) => {
                if report.is_some() {
                    p.selected = 0;
                }
                p.report = report;
            }
            Ok(Err(e)) => p.error = Some(e),
            Err(_) => p.error = Some(Error::Stopped),
        }
        p.worker = None;
        p.statuses = p.manager.statuses();
    }
}
impl App {
    pub(super) fn open_lsp(&mut self, args: &str) {
        self.input.clear();
        let lang = self.strings.lang;
        if self.agent_running
            || self.lifecycle.pending.is_some()
            || self.verification.running
            || !self.images.batch.is_empty()
        {
            self.lines
                .push(ChatLine::System(lang.lsp_word(Word::Busy).into()));
            return;
        }
        let Ok(command) = Command::parse(args) else {
            self.lines
                .push(ChatLine::System(lang.lsp_word(Word::Usage).into()));
            return;
        };
        let Some(manager) = self.session.lsp().cloned() else {
            self.lines
                .push(ChatLine::System(lang.lsp_error(Error::Disabled)));
            return;
        };
        let mut p = Panel {
            statuses: manager.statuses(),
            manager,
            command: Command::Status,
            report: None,
            selected: 0,
            confirm: None,
            error: None,
            worker: None,
            source: None,
            scroll: 0,
            max: 0,
        };
        p.run(command, false);
        self.lsp = Some(p);
    }
    pub(super) fn lsp_key(&mut self, key: KeyEvent) {
        let Some(p) = self.lsp.as_mut() else { return };
        if key.code == KeyCode::Esc {
            if p.source.take().is_some() {
                p.scroll = 0;
                p.error = None;
            } else {
                self.lsp = None;
            }
            return;
        }
        if p.loading() || !key.modifiers.is_empty() {
            return;
        }
        if p.confirm.is_some() {
            match key.code {
                KeyCode::Char('y') if key.kind == KeyEventKind::Press => {
                    p.run(p.command.clone(), true)
                }
                KeyCode::Char('n') => self.lsp = None,
                _ => {}
            }
            return;
        }
        let count = p.report.as_ref().map_or(p.statuses.len(), |r| {
            r.locations.len() + r.diagnostics.len()
        });
        let list = p.source.is_none() && count > 0;
        let lang = Language::ALL[p.selected.min(3)];
        match key.code {
            KeyCode::F(5) => p.run(
                if p.report.is_some() || p.error.is_some() {
                    p.command.clone()
                } else {
                    Command::Status
                },
                false,
            ),
            KeyCode::Up if list => {
                p.selected = p.selected.saturating_sub(1);
                p.scroll = 0;
            }
            KeyCode::Down if list => {
                p.selected = (p.selected + 1).min(count - 1);
                p.scroll = 0;
            }
            KeyCode::Up => p.scroll = p.scroll.saturating_sub(1),
            KeyCode::Down => p.scroll = (p.scroll + 1).min(p.max),
            KeyCode::PageUp => p.scroll = p.scroll.saturating_sub(8),
            KeyCode::PageDown => p.scroll = (p.scroll + 8).min(p.max),
            KeyCode::Enter if p.report.is_none() => p.run(Command::Start(lang, false), false),
            KeyCode::Char('r') if p.report.is_none() => p.run(Command::Start(lang, true), false),
            KeyCode::Char('s') if p.report.is_none() => p.run(Command::Stop(Some(lang)), false),
            KeyCode::Enter => {
                if let Some(loc) = p.location() {
                    match lsp::excerpt(&self.workdir, &loc.path, loc.line) {
                        Ok(lines) => {
                            p.source = Some(lines);
                            p.scroll = 0;
                        }
                        Err(e) => p.error = Some(e),
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_require_explicit_targets() {
        assert!(matches!(
            Command::parse("stop all"),
            Ok(Command::Stop(None))
        ));
        assert!(Command::parse("start").is_err());
        assert!(Command::parse("status x").is_err());
        assert!(Command::parse("restart python --bad").is_err());
        assert!(
            matches!(Command::parse("refs my file.ts:4:7"),Ok(Command::Query(q)) if q.column==7)
        );
    }
}
