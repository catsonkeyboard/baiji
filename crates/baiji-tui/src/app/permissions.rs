//! The panel is a local control surface. The agent cannot create a grant by
//! emitting text, and a late approval never reuses a key typed into this panel.
use super::{App, ChatLine};
use crate::i18n::{fill, permissions::Word::*};
use baiji_agent::{
    ConfirmationDecision as Reply,
    permissions::{Decision, Scope},
};
use baiji_app::project::TrustReview;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Page {
    Grants,
    History,
    Project,
}
enum Action {
    Grant(Reply),
    Trust(TrustReview),
    Untrust,
    Service(String, bool),
}

pub(crate) struct Panel {
    page: Page,
    action: Option<Action>,
    pub title: &'static str,
    pub body: String,
    pub keys: &'static str,
    pub scroll: usize,
    pub max: usize,
    pub height: usize,
    pub from_approval: bool,
}
impl Panel {
    pub fn confirming(&self) -> bool {
        self.action.is_some()
    }
}

impl App {
    fn access_rows(&self, choices: bool) -> Vec<String> {
        let lang = self.strings.lang;
        let word = |key| lang.permission(key);
        let mut rows = Vec::new();
        if choices && let Some(p) = &self.pending {
            rows.push(format!("▶ {}", crate::markdown::sanitize(&p.tool_name)));
            if p.task_scope {
                rows.push(word(TaskHint).to_owned());
                if let Some(dir) = &p.directory {
                    rows.push(format!("{}  {:?}", word(FolderHint), dir));
                }
                if let Some(class) = p.command_class {
                    rows.push(format!("{}  {class}", word(CommandHint)));
                }
            }
            rows.push(
                word(if p.reason.is_some() || self.verification.running {
                    OnlyOnce
                } else {
                    OnceHint
                })
                .to_owned(),
            );
            rows.push(String::new());
        }
        let grants = self.session.permissions().grants();
        if grants.is_empty() {
            rows.push(word(NoGrants).into());
        }
        for g in grants {
            let scope = match g.scope {
                Scope::Run => word(Run).into(),
                Scope::Task => word(Task).into(),
                Scope::Directory(path) => format!("{} {path:?}", word(Directory)),
                Scope::Command(class) => format!("{} {class}", word(Command)),
            };
            rows.push(format!(
                "#{}  {}  {scope}",
                g.id,
                crate::markdown::sanitize(&g.tool)
            ));
        }
        rows.push(word(RevokeHelp).into());
        rows.push(format!("\n{}", word(Policy)));
        let tools = self.session.required_tools();
        rows.push(format!(
            "{}  {}",
            word(Required),
            if tools.is_empty() {
                "—".into()
            } else {
                crate::markdown::sanitize(&tools.join(", "))
            }
        ));
        if let Some(policy) = self.session.project_access() {
            rows.push(word(if policy.readonly { Auto } else { Manual }).into());
            rows.push(fill(word(Limits), &[&policy.prefixes, &policy.roots]));
        }
        rows.push(format!("\n{}", word(Usage)));
        rows
    }

    fn history_rows(&self) -> Vec<String> {
        let lang = self.strings.lang;
        let mut rows = vec![lang.permission(HistoryNote).to_string()];
        let history = self.session.permissions().history();
        if history.is_empty() {
            rows.push(lang.permission(NoHistory).to_owned());
        }
        for event in history {
            let secs = event
                .time
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                % 86400;
            let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
            let id = event.grant.map_or_else(String::new, |v| format!(" #{v}"));
            let risk = if event.escalated {
                format!(" · {}", lang.permission(Danger))
            } else {
                String::new()
            };
            rows.push(format!(
                "{h:02}:{m:02}:{s:02}  {}  {}{id}{risk}",
                crate::markdown::sanitize(&event.tool),
                lang.approval_label(event.decision)
            ));
        }
        rows
    }

    fn project_rows(&self) -> Vec<String> {
        let lang = self.strings.lang;
        let word = |key| lang.permission(key);
        let Some(access) = self.session.project_access() else {
            return vec![word(NoProject).into()];
        };
        let mut rows = vec![
            format!("{:?}", self.workdir.join("mcporter.json")),
            word(Source).into(),
        ];
        if self.plan_mode || access.skipped_for_plan {
            rows.push(word(Plan).into());
        }
        match access.inspect() {
            Ok(review) => {
                let status = match (&review.fingerprint, review.trusted, review.recorded) {
                    (None, _, false) => NoConfig,
                    (_, true, _) => Trusted,
                    (_, _, true) => Changed,
                    _ => Untrusted,
                };
                rows.push(word(status).into());
                if let Some(hash) = review.fingerprint {
                    rows.push(format!("SHA-256  {hash}"));
                    rows.push(format!("{}  {:?}", word(Configured), review.names));
                }
            }
            Err(_) => rows.push(word(Invalid).into()),
        }
        rows.push(format!("\n{} ({})", word(Loaded), access.servers.len()));
        for service in &access.servers {
            rows.push(format!(
                "{:?}  {}  ·  {}",
                service.name,
                lang.server_label(service.status()),
                service.tools
            ));
        }
        rows.push(format!("\n{}", word(Manage)));
        rows
    }

    fn permissions_page(&mut self, page: Page, message: Option<String>, from_approval: bool) {
        let word = |key| self.strings.lang.permission(key);
        let (title, mut rows) = match page {
            Page::Grants => (Grants, self.access_rows(from_approval)),
            Page::History => (History, self.history_rows()),
            Page::Project => (Project, self.project_rows()),
        };
        if let Some(message) = message {
            rows.insert(0, format!("{message}\n"));
        }
        self.permissions_panel = Some(Panel {
            page,
            title: word(title),
            body: rows.join("\n"),
            keys: word(Keys),
            action: None,
            scroll: 0,
            max: 0,
            height: 1,
            from_approval,
        });
    }

    fn permission_confirmation(&mut self, action: Action, body: String) {
        let approval = matches!(action, Action::Grant(_));
        let word = |key| self.strings.lang.permission(key);
        self.permissions_panel = Some(Panel {
            page: if approval {
                Page::Grants
            } else {
                Page::Project
            },
            action: Some(action),
            body,
            keys: word(Confirm),
            title: word(if approval { Grants } else { Project }),
            scroll: 0,
            max: 0,
            height: 1,
            from_approval: approval,
        });
    }

    pub(super) fn permissions_command(&mut self, args: &str) {
        let from_approval = self.pending.is_some();
        let lang = self.strings.lang;
        let word = |key| lang.permission(key);
        let (verb, arg) = args
            .split_once(char::is_whitespace)
            .map_or((args, ""), |(a, b)| (a, b.trim()));
        let usage = || word(Usage).to_string();
        let mut invalid = None;
        match (verb, arg) {
            ("" | "grants", "") => self.permissions_page(Page::Grants, None, from_approval),
            ("history", "") => self.permissions_page(Page::History, None, from_approval),
            ("mcp", "") => self.permissions_page(Page::Project, None, from_approval),
            ("revoke", id) if id == "all" || id.parse::<u64>().is_ok_and(|id| id > 0) => {
                let target = if id == "all" {
                    None
                } else {
                    Some(id.parse().expect("validated permission number"))
                };
                let n = self.session.permissions().revoke(target);
                let note = if n > 0 {
                    format!("{} {n}", word(Revoked))
                } else {
                    word(NoMatch).into()
                };
                self.permissions_page(Page::Grants, Some(note), from_approval);
            }
            ("trust" | "untrust" | "enable" | "disable", _) => {
                if self.agent_running || from_approval {
                    invalid = Some(word(Busy).into());
                } else if let Some(access) = self.session.project_access() {
                    let path = self.workdir.join("mcporter.json");
                    match (verb, arg) {
                        ("trust", "") => match access.inspect() {
                            Ok(review) if review.fingerprint.is_some() => {
                                let body = format!(
                                    "{}\n\n{path:?}\nSHA-256  {}\n{}  {:?}",
                                    word(Trust),
                                    review.fingerprint.as_deref().unwrap(),
                                    word(Configured),
                                    review.names
                                );
                                self.permission_confirmation(Action::Trust(review), body);
                            }
                            _ => invalid = Some(word(Refresh).into()),
                        },
                        ("untrust", "") => self.permission_confirmation(
                            Action::Untrust,
                            format!("{}\n\n{path:?}", word(Untrust)),
                        ),
                        ("enable" | "disable", name)
                            if access
                                .servers
                                .iter()
                                .any(|s| s.name == name && !name.is_empty()) =>
                        {
                            let on = verb == "enable";
                            self.permission_confirmation(
                                Action::Service(name.to_owned(), on),
                                format!(
                                    "{}\n\n{name:?}\n{path:?}",
                                    word(if on { Enable } else { Disable })
                                ),
                            );
                        }
                        _ => invalid = Some(usage()),
                    }
                } else {
                    invalid = Some(word(NoProject).into());
                }
            }
            _ => invalid = Some(usage()),
        }
        if let Some(note) = invalid {
            if from_approval {
                self.lifecycle.approval_note = Some(note);
            } else {
                self.lines.push(ChatLine::System(note));
                self.jump_to_bottom();
            }
        } else if !from_approval {
            self.input.clear();
        }
    }

    fn request_scope(&mut self, key: char) {
        let Some(p) = &self.pending else { return };
        if !p.task_scope || p.reason.is_some() || self.verification.running {
            return;
        }
        let word = |key| self.strings.lang.permission(key);
        let (action, description) = match key {
            't' => (Reply::AllowTask, word(TaskHint).to_owned()),
            'd' if let Some(dir) = &p.directory => (
                Reply::AllowDirectory,
                format!("{}\n{dir:?}", word(FolderHint)),
            ),
            'c' if let Some(class) = p.command_class => (
                Reply::AllowCommand,
                format!("{}\n{class}", word(CommandHint)),
            ),
            _ => return,
        };
        self.permission_confirmation(
            Action::Grant(action),
            format!(
                "{}\n\n{}\n{}",
                word(ScopeWarning),
                crate::markdown::sanitize(&p.tool_name),
                description
            ),
        );
    }

    fn confirm_permission(&mut self, action: Action) {
        if let Action::Grant(reply) = action {
            if self
                .pending
                .as_ref()
                .is_some_and(|p| p.task_scope && p.reason.is_none() && !p.reply.is_closed())
                && !self.control.cancel.is_cancelled()
            {
                self.resolve_confirmation(reply);
            }
            return;
        }
        if self.agent_running || self.pending.is_some() {
            return;
        }
        let Some(access) = self.session.project_access() else {
            return;
        };
        let result = match action {
            Action::Trust(review) => access.trust_reviewed(&review),
            Action::Untrust => access.revoke(),
            Action::Service(name, on) => access.service(&name, on),
            Action::Grant(_) => unreachable!(),
        };
        let note = self
            .strings
            .lang
            .permission(if result.is_ok() { Saved } else { Failed });
        self.permissions_page(Page::Project, Some(note.to_string()), false);
    }

    pub(super) fn permission_key(&mut self, key: KeyEvent) {
        let Some(panel) = &mut self.permissions_panel else {
            return;
        };
        let approval = panel.from_approval;
        let page = panel.page;
        let plain = key.modifiers == KeyModifiers::NONE;
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q' | 'n')) {
            self.permissions_panel = None;
            return;
        }
        match key.code {
            KeyCode::Up => panel.scroll = panel.scroll.saturating_sub(1),
            KeyCode::Down => panel.scroll = (panel.scroll + 1).min(panel.max),
            KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(panel.height),
            KeyCode::PageDown => panel.scroll = (panel.scroll + panel.height).min(panel.max),
            KeyCode::Home => panel.scroll = 0,
            KeyCode::End => panel.scroll = panel.max,
            KeyCode::Char('y') if plain && panel.confirming() => {
                let action = panel.action.take().unwrap();
                self.permissions_panel = None;
                self.confirm_permission(action);
            }
            _ if panel.confirming() || !plain => {}
            KeyCode::Char(k @ ('t' | 'd' | 'c')) if approval && page == Page::Grants => {
                self.request_scope(k)
            }
            KeyCode::Char('r') => self.permissions_page(page, None, approval),
            KeyCode::Left | KeyCode::Right => {
                let next = match (page, key.code) {
                    (Page::Grants, KeyCode::Right) | (Page::Project, KeyCode::Left) => {
                        Page::History
                    }
                    (Page::History, KeyCode::Right) | (Page::Grants, KeyCode::Left) => {
                        Page::Project
                    }
                    _ => Page::Grants,
                };
                self.permissions_page(next, None, approval);
            }
            _ => {}
        }
    }

    pub(super) fn resolve_confirmation(&mut self, reply: Reply) {
        let Some(p) = self.pending.as_ref() else {
            return;
        };
        let decision = match &reply {
            Reply::Allow => Decision::Once,
            Reply::AllowAll => Decision::Run,
            Reply::AllowTask => Decision::Task,
            Reply::AllowCommand => Decision::Command,
            Reply::AllowDirectory => Decision::Directory,
            Reply::Deny(_) => Decision::Denied,
        };
        let name = crate::markdown::sanitize(&p.tool_name);
        let note = self.strings.lang.approval_label(decision);
        self.dismiss_pending(reply);
        self.lines
            .push(ChatLine::System(format!("⚠ {name} · {note}")));
        self.scroll_to_bottom();
    }
}
