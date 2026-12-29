//! Local extension manager. Nothing in this panel submits a chat message.
use super::*;
use crate::i18n::{Lang, skills::Word};
use baiji_app::{
    project::ServerStatus,
    skills::{Extensions, ServiceState, Status},
};
use tokio::task::JoinHandle;

pub(crate) const VIEWS: [Word; 5] = [
    Word::Skills,
    Word::History,
    Word::Plugins,
    Word::Mcp,
    Word::Diagnostics,
];

pub(crate) struct Row {
    pub label: String,
    pub detail: String,
    skill: Option<(String, bool)>,
}
pub(crate) struct Panel {
    data: Extensions,
    lang: Lang,
    pub view: usize,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub search: InputBuffer,
    pub editing: bool,
    pub detail: bool,
    pub scroll: usize,
    pub max: usize,
    pub notice: Option<Word>,
    worker: Option<JoinHandle<Result<Extensions, baiji_app::skills::Error>>>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

impl Panel {
    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }
    pub fn counts(&self) -> (usize, usize, usize) {
        let items = &self.data.skills.items;
        (
            items.iter().filter(|s| s.status == Status::Active).count(),
            items.len(),
            self.data.skills.calls.len(),
        )
    }
    pub fn hint(&self) -> Word {
        if let Some(w) = self.notice {
            return w;
        }
        match VIEWS[self.view] {
            Word::Skills if !self.data.skills.enabled => Word::AllOff,
            Word::History => Word::HistoryHint,
            Word::Plugins => Word::PluginHint,
            Word::Mcp if self.data.plan => Word::Plan,
            Word::Mcp => Word::McpHint,
            Word::Diagnostics if self.rows.is_empty() && self.search.text().is_empty() => {
                Word::Ready
            }
            _ => Word::ConfigHint,
        }
    }
    fn rebuild(&mut self) {
        use Word::*;
        let d = &self.data;
        let w = |key| self.lang.skill(key);
        let query = self.search.text().trim().to_lowercase();
        self.rows.clear();
        let mut add = |label: String, detail: String, skill: Option<(String, bool)>| {
            if query.is_empty()
                || label.to_lowercase().contains(&query)
                || detail.to_lowercase().contains(&query)
            {
                self.rows.push(Row {
                    label,
                    detail,
                    skill,
                });
            }
        };
        match VIEWS[self.view] {
            Skills => {
                for item in &d.skills.items {
                    let source = w(item.source.into());
                    let label = format!("{}  ·  {}  ·  {source}", item.name, w(item.status.into()));
                    add(
                        label,
                        format!(
                            "{source}  ·  {}/SKILL.md\n{}",
                            item.directory, item.description
                        ),
                        Some((item.name.clone(), item.status == Status::Active)),
                    );
                }
            }
            History => {
                for call in &d.skills.calls {
                    let label = format!(
                        "{}  ·  {}  ·  {}",
                        call.name.as_deref().unwrap_or("—"),
                        w(if call.bundled { File } else { Body }),
                        w(call.outcome.into())
                    );
                    add(
                        label,
                        format!(
                            "{}  ·  {}",
                            call.at,
                            call.source.map_or("—", |s| w(s.into()))
                        ),
                        None,
                    );
                }
            }
            Plugins => {
                for p in &d.plugins {
                    add(
                        format!("{}  ·  {}", p.id, w(Active)),
                        format!(
                            "{}\n{}  {}\n{}  {}",
                            p.description,
                            w(Tools),
                            p.tools.join(", "),
                            w(Hooks),
                            p.hooks
                        ),
                        None,
                    )
                }
                add(
                    format!("{}  ·  {}", w(CommandHooks), d.hooks),
                    w(PluginHint).into(),
                    None,
                );
            }
            Mcp | Diagnostics => {
                let doctor = VIEWS[self.view] == Diagnostics;
                if doctor {
                    if !d.skills.enabled {
                        add(w(AllOff).into(), w(ConfigHint).into(), None);
                    }
                    for issue in &d.skills.issues {
                        add(
                            format!(
                                "{}  ·  {}  ·  {}",
                                w(issue.source.into()),
                                issue.directory,
                                w(issue.problem.into())
                            ),
                            w(issue.problem.into()).into(),
                            None,
                        );
                    }
                }
                if !doctor || matches!(d.mcp.state, ServiceState::Invalid | ServiceState::Untrusted)
                {
                    add(
                        format!("MCP  ·  {}", w(d.mcp.state.into())),
                        w(McpHint).into(),
                        None,
                    );
                }
                if (d.skipped_for_plan || d.plan) && !d.mcp.servers.is_empty() {
                    add(
                        w(Plan).into(),
                        if d.skipped_for_plan {
                            w(NotLoaded)
                        } else {
                            w(McpHint)
                        }
                        .into(),
                        None,
                    );
                }
                for name in &d.mcp.servers {
                    if !d.servers.iter().any(|s| s.name == *name)
                        && (!doctor || d.mcp.state == ServiceState::Trusted)
                    {
                        let reason = if d.mcp.state == ServiceState::Trusted {
                            NotLoaded
                        } else {
                            Untrusted
                        };
                        add(name.clone(), w(reason).into(), None);
                    }
                }
                for server in &d.servers {
                    let status = w(server.status.into());
                    if !doctor
                        || matches!(
                            server.status,
                            ServerStatus::Failed | ServerStatus::Untrusted
                        )
                    {
                        add(
                            format!("{}  ·  {status}", server.name),
                            format!("{}  {}\n{status}", w(Tools), server.tools.len()),
                            None,
                        );
                    }
                    if server.skipped > 0 {
                        add(
                            format!("{}  ·  {}  {}", server.name, w(Skipped), server.skipped),
                            w(Skipped).into(),
                            None,
                        );
                    }
                    if !doctor {
                        for tool in &server.tools {
                            let params = tool
                                .parameters
                                .iter()
                                .map(|(name, required)| {
                                    if *required {
                                        format!("{name}*")
                                    } else {
                                        name.clone()
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            add(
                                tool.name.clone(),
                                format!(
                                    "{}  ·  {status}\n{}\n{}  {params}",
                                    server.name,
                                    tool.description,
                                    w(Params)
                                ),
                                None,
                            );
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.scroll = 0;
    }
    fn select_skill(&mut self, name: &str) -> bool {
        if let Some(i) = self
            .rows
            .iter()
            .position(|r| r.skill.as_ref().is_some_and(|(n, _)| n == name))
        {
            self.selected = i;
            true
        } else {
            self.notice = Some(Word::Unknown);
            false
        }
    }
    fn toggle(&mut self, session: &SessionManager, name: &str, on: bool) {
        match session.set_skill_enabled(name, on) {
            Ok(listing) => {
                self.data.skills = listing;
                self.rebuild();
                self.notice = Some(if on { Word::Active } else { Word::SessionOff });
            }
            Err(e) => self.notice = Some(e.into()),
        }
    }
    fn reload(&mut self, session: &SessionManager) {
        let session = session.clone();
        self.worker = Some(tokio::spawn(async move {
            session.reload_skills().await?;
            session.extensions()
        }));
    }
    pub(super) async fn receive(active: &mut Option<Self>) {
        let Some(p) = active else {
            return std::future::pending().await;
        };
        let Some(worker) = &mut p.worker else {
            return std::future::pending().await;
        };
        match worker.await {
            Ok(Ok(data)) => {
                p.data = data;
                p.rebuild();
                p.notice = Some(Word::Reloaded);
            }
            Ok(Err(e)) => p.notice = Some(e.into()),
            Err(_) => p.notice = Some(Word::Unavailable),
        }
        p.worker = None;
    }
    pub fn paste(&mut self, text: &str) {
        if self.editing && self.search.text().len() + text.len() <= 512 {
            self.search
                .insert_str(&sanitize_paste(text).replace('\n', " "));
            self.selected = 0;
            self.rebuild()
        }
    }
    fn switch(&mut self, i: usize) {
        self.view = i;
        self.search.clear();
        self.selected = 0;
        self.rebuild()
    }
    fn key(&mut self, key: KeyEvent, session: &SessionManager) -> bool {
        if self.loading() {
            return key.code == KeyCode::Esc;
        }
        self.notice = None;
        if self.editing {
            match key.code {
                KeyCode::Esc => {
                    self.search.clear();
                    self.editing = false;
                }
                KeyCode::Enter => self.editing = false,
                _ if self.search.text().len() < 512 || !matches!(key.code, KeyCode::Char(_)) => {
                    App::edit_key(&mut self.search, key);
                }
                _ => {}
            }
            self.selected = 0;
            self.rebuild();
            return false;
        }
        if self.detail {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.detail = false;
                    self.scroll = 0;
                }
                KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll = (self.scroll + 1).min(self.max),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                KeyCode::PageDown => self.scroll = (self.scroll + 8).min(self.max),
                _ => {}
            }
            return false;
        }
        let end = self.rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc if !self.search.text().is_empty() => self.switch(self.view),
            KeyCode::Esc => return true,
            KeyCode::Tab => self.switch((self.view + 1) % VIEWS.len()),
            KeyCode::BackTab => self.switch((self.view + VIEWS.len() - 1) % VIEWS.len()),
            KeyCode::Char(c @ '1'..='5') => self.switch(c as usize - '1' as usize),
            KeyCode::Char('/') => self.editing = true,
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(end),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = end,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => self.selected = (self.selected + 8).min(end),
            KeyCode::Enter if !self.rows.is_empty() => self.detail = true,
            KeyCode::Char(' ') if key.modifiers.is_empty() && key.kind == KeyEventKind::Press => {
                if let Some((name, on)) = self.rows.get(self.selected).and_then(|r| r.skill.clone())
                {
                    self.toggle(session, &name, !on)
                }
            }
            KeyCode::Char('r') | KeyCode::F(5) => self.reload(session),
            _ => {}
        }
        false
    }
}

impl App {
    pub(super) fn open_skills(&mut self, args: &str) {
        self.input.clear();
        let lang = self.strings.lang;
        if self.agent_running
            || self.lifecycle.pending.is_some()
            || self.verification.running
            || !self.images.batch.is_empty()
        {
            self.lines
                .push(ChatLine::System(lang.skill(Word::Busy).into()));
            return;
        }
        let Ok(data) = self.session.extensions() else {
            self.lines
                .push(ChatLine::System(lang.skill(Word::Unavailable).into()));
            return;
        };
        let mut p = Panel {
            data,
            lang,
            view: 0,
            rows: vec![],
            selected: 0,
            search: InputBuffer::new(),
            editing: false,
            detail: false,
            scroll: 0,
            max: 0,
            notice: None,
            worker: None,
        };
        let (action, tail) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let tail = tail.trim();
        p.rebuild();
        match action {
            "" | "list" if tail.is_empty() => {}
            "reload" if tail.is_empty() => p.reload(&self.session),
            "show" | "enable" | "disable" if !tail.is_empty() => {
                if p.select_skill(tail) {
                    if action == "show" {
                        p.detail = true
                    } else {
                        p.toggle(&self.session, tail, action == "enable")
                    }
                }
            }
            "history" | "plugins" | "mcp" | "doctor" => {
                p.view = match action {
                    "history" => 1,
                    "plugins" => 2,
                    "mcp" => 3,
                    _ => 4,
                };
                p.search.set(tail);
                p.rebuild();
            }
            _ => p.notice = Some(Word::Usage),
        }
        self.skills = Some(p);
    }
    pub(super) fn skills_key(&mut self, key: KeyEvent) {
        if self
            .skills
            .as_mut()
            .is_some_and(|p| p.key(key, &self.session))
        {
            self.skills = None;
        }
    }
}
