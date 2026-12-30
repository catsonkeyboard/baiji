//! The same local catalogue backs /help, spelling suggestions and Tab.
//! Selecting a command or an argument only edits the composer.
use super::{App, ChatLine, InputBuffer, helpers::SLASH_COMMANDS};
use crate::i18n::{Lang, fill};
use crossterm::event::{KeyCode, KeyEvent};
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum Group {
    All,
    Task,
    Session,
    Files,
    Model,
    Tools,
    Git,
    General,
    Template,
    External,
}

fn group(name: &str) -> Group {
    match name {
        "plan" | "spec" | "goal" | "progress" | "pause" | "continue" | "stop" | "todo"
        | "todos" => Group::Task,
        "chat" | "prompts" | "copy" | "projects" | "new" | "session" | "resume" | "fork"
        | "compact" | "context" | "memory" => Group::Session,
        "lsp" | "index" | "diff" | "changes" | "redo" | "checkpoint" | "undo" | "restore"
        | "verify" => Group::Files,
        "git" | "branch" | "history" | "blame" | "review" | "commit" => Group::Git,
        "ui" | "keys" | "route" | "image" | "model" | "models" | "config" | "settings"
        | "thinking" | "usage" => Group::Model,
        "skills" | "experts" | "subagents" | "tasks" | "kill" | "permissions" => Group::Tools,
        _ => Group::General,
    }
}

fn arguments(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "projects" => &[
            "list",
            "open",
            "new",
            "add-dir",
            "remove-dir",
            "pin",
            "unpin",
            "forget",
        ],
        "ui" => &[
            "theme",
            "language",
            "layout",
            "input_rows",
            "show_todos",
            "fold_tools",
            "mouse",
            "clipboard",
            "colors",
            "shortcuts",
        ],
        "usage" => &[
            "summary", "session", "project", "model", "vendor", "date", "source", "budget",
            "today", "week", "month", "all",
        ],
        "subagents" => &[
            "jobs", "roles", "summary", "show", "cancel", "retry", "model", "limit", "reload",
        ],
        "skills" => &[
            "list", "show", "enable", "disable", "reload", "history", "plugins", "mcp", "doctor",
        ],
        "lsp" => &[
            "status",
            "start",
            "stop",
            "restart",
            "definition",
            "references",
            "type",
            "hover",
            "signature",
            "diagnostics",
        ],
        "index" => &[
            "status",
            "build",
            "refresh",
            "rebuild",
            "overview",
            "search",
            "related",
            "impact",
            "migration",
            "flow",
            "task",
        ],
        "memory" => &[
            "list", "search", "add", "edit", "pin", "private", "delete", "pinned", "local",
            "expired", "merge", "purge", "import", "export",
        ],
        "route" => &["auto", "chat", "coding", "architecture"],
        "image" => &["add", "paste", "capture", "model", "remove", "clear"],
        "models" => &["add", "show", "use"],
        "settings" => &[
            "global", "project", "model", "routing", "ui", "tools", "verify", "context", "retry",
            "skills", "hooks", "web", "usage", "env", "mcp",
        ],
        "review" => &["diff", "staged"],
        "commit" => &["split", "en", "zh"],
        "git" => &["status", "diff", "staged"],
        "branch" => &["list", "create", "switch"],
        "history" => &["show"],
        "plan" => &["on", "off", "approve"],
        "spec" => &[
            "show", "list", "design", "stages", "check", "answer", "approve", "done", "off",
        ],
        "verify" => &[
            "plan", "last", "on", "off", "scope", "affected", "history", "compare", "budget",
        ],
        "thinking" => &["minimal", "low", "medium", "high", "off"],
        "experts" => &["on", "off"],
        "goal" => &["edit", "done", "off"],
        "todo" => &["add", "edit", "split", "next", "done", "remove"],
        "checkpoint" => &[
            "list",
            "storage",
            "persist on",
            "persist off",
            "limit",
            "drop",
        ],
        "changes" => &["history", "op"],
        "undo" => &["all", "task", "op", "hunk"],
        "btw" => &["--no-context"],
        "permissions" => &[
            "grants", "history", "revoke", "mcp", "trust", "untrust", "enable", "disable",
        ],
        "context" => &["pin", "unpin", "exclude", "include"],
        _ => &[],
    }
}

pub(crate) struct Entry {
    pub value: String,
    pub description: String,
    pub parameters: String,
    terms: String,
    group: Group,
}

impl Entry {
    fn new(
        value: String,
        description: String,
        group: Group,
        parameters: String,
        other: &str,
    ) -> Self {
        let terms = format!(
            "{value} {description} {parameters} {other} {} {}",
            Lang::En.commands().groups[group as usize],
            Lang::Zh.commands().groups[group as usize]
        )
        .to_lowercase();
        Self {
            value,
            description,
            parameters,
            group,
            terms,
        }
    }

    fn argument(value: String, description: String) -> Self {
        Self::new(value, description, Group::All, String::new(), "")
    }
}

pub(crate) struct Menu {
    entries: Vec<Entry>,
    visible: Vec<usize>,
    pub selected: usize,
    pub category: usize,
    pub query: InputBuffer,
    span: Option<Range<usize>>,
    pub page: usize,
}

impl Menu {
    fn new(entries: Vec<Entry>, query: &str, span: Option<Range<usize>>) -> Self {
        let mut menu = Self {
            entries,
            query: InputBuffer::new(),
            visible: Vec::new(),
            span,
            selected: 0,
            category: 0,
            page: 1,
        };
        menu.query.set(query);
        menu.filter();
        menu
    }
    pub(crate) fn is_help(&self) -> bool {
        self.span.is_none()
    }
    pub(crate) fn matches(&self) -> impl ExactSizeIterator<Item = &Entry> {
        self.visible.iter().map(|i| &self.entries[*i])
    }
    pub(crate) fn current(&self) -> Option<&Entry> {
        self.visible.get(self.selected).map(|i| &self.entries[*i])
    }
    fn filter(&mut self) {
        let query = self
            .query
            .text()
            .trim()
            .trim_start_matches('/')
            .to_lowercase();
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                ((self.category == 0 || self.category == e.group as usize)
                    && query.split_whitespace().all(|part| e.terms.contains(part)))
                .then_some(i)
            })
            .collect();
        if !query.is_empty() {
            self.visible.sort_by_key(|i| {
                let cmd = self.entries[*i]
                    .value
                    .trim_start_matches('/')
                    .to_lowercase();
                (cmd != query, !cmd.starts_with(&query))
            });
        }
        self.selected = 0;
    }
    fn cycle(&mut self, reverse: bool) {
        let count = Lang::En.commands().groups.len();
        for _ in 0..count {
            self.category = (self.category + if reverse { count - 1 } else { 1 }) % count;
            if self.category == 0
                || self
                    .entries
                    .iter()
                    .any(|e| e.group as usize == self.category)
            {
                break;
            }
        }
        self.filter();
    }
    pub(super) fn paste(&mut self, s: &str) {
        self.query.insert_str(&super::sanitize_paste(s));
        self.filter();
    }
}

impl App {
    fn catalog(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        for &(name, en, zh) in SLASH_COMMANDS {
            let (desc, other) = if self.strings.lang == Lang::Zh {
                (zh, en)
            } else {
                (en, zh)
            };
            entries.push(Entry::new(
                format!("/{name}"),
                desc.into(),
                group(name),
                arguments(name).join(" · "),
                other,
            ));
        }
        for (name, description) in &self.templates {
            entries.push(Entry::new(
                format!("/{name}"),
                description.clone(),
                Group::Template,
                String::new(),
                "",
            ));
        }
        for name in &self.external_commands {
            entries.push(Entry::new(
                format!("/{name}"),
                fill(self.strings.external_usage_tpl, &[name, name]),
                Group::External,
                String::new(),
                "",
            ));
        }
        entries
    }

    pub(super) fn open_help(&mut self, query: &str) {
        self.menu = Some(Menu::new(self.catalog(), query, None));
    }

    pub(crate) fn argument_hint(&self) -> Option<String> {
        let (cmd, _) = self.input.text().strip_prefix('/')?.split_once(' ')?;
        let choices = arguments(cmd);
        (!choices.is_empty()).then(|| format!("Tab  {}", choices.join(" · ")))
    }

    /// Reject extra arguments on fixed-arity local actions. Free-form
    /// objectives and template/agent prompts are never guessed or rewritten.
    pub(super) fn invalid_arguments(&mut self, cmd: &str, args: &str) -> bool {
        if args.is_empty() {
            return false;
        }
        let fixed = matches!(
            cmd,
            "quit"
                | "new"
                | "session"
                | "status"
                | "tasks"
                | "todos"
                | "compact"
                | "progress"
                | "pause"
                | "stop"
                | "continue"
                | "redo"
        );
        let arg = if cmd == "todo" {
            args.split_whitespace().next().unwrap_or_default()
        } else {
            args
        };
        let invalid = match cmd {
            "verify" | "todo" => !arguments(cmd).contains(&arg),
            "experts" => !arguments(cmd)
                .iter()
                .any(|word| word.eq_ignore_ascii_case(arg)),
            _ => false,
        };
        if !invalid && !fixed {
            return false;
        }
        let words = self.strings.lang.commands();
        let hint = if fixed {
            format!("/{cmd}")
        } else if let Some(word) = baiji_agent::suggest_name(arg, arguments(cmd).iter().copied()) {
            fill(words.suggest, &[&format!("{cmd} {word}")])
        } else {
            format!("/{cmd}  {}", arguments(cmd).join(" · "))
        };
        self.lines
            .push(ChatLine::System(fill(words.bad_args, &[&hint])));
        true
    }

    pub(super) fn unknown_command(&mut self, cmd: &str) {
        let names = self.command_names();
        let words = self.strings.lang.commands();
        let hint = baiji_agent::suggest_name(cmd, names.iter().map(String::as_str))
            .map(|hit| fill(words.suggest, &[&hit]))
            .unwrap_or_else(|| words.search_help.into());
        let name = crate::markdown::sanitize(&cmd.chars().take(64).collect::<String>());
        self.lines.push(ChatLine::System(fill(
            self.strings.cmd_unknown_tpl,
            &[&name, &hint],
        )));
    }

    /// Resolve the argument at the cursor without modifying the remaining
    /// text, including multi-line paste placeholders and case-sensitive IDs.
    pub(super) fn complete_argument(&mut self) -> bool {
        let text = self.input.text();
        let cursor = self.input.cursor();
        let Some(before) = text.get(..cursor) else {
            return false;
        };
        let Some((cmd, rest)) = before.strip_prefix('/').and_then(|s| s.split_once(' ')) else {
            return false;
        };
        if before.contains('\n')
            || (cmd != "context"
                && rest
                    .split_whitespace()
                    .last()
                    .is_some_and(|s| s.starts_with('@')))
        {
            return false;
        }
        let arg = rest.trim_start();
        let mut start = cursor - arg.len();
        let mut values = Vec::new();
        let mut whole = false;
        if cmd == "subagents"
            && let Some((verb, tail)) = arg.split_once(' ')
        {
            start = cursor - tail.trim_start().len();
            match verb {
                "show" | "cancel" | "retry" => {
                    for j in self.child_jobs() {
                        if verb == "cancel" && !j.state.active() || verb == "retry" && !j.retryable
                        {
                            continue;
                        }
                        values.push(Entry::argument(
                            j.id.to_string(),
                            self.strings.lang.child_state(j.state).into(),
                        ));
                    }
                }
                "model" => {
                    values.push(Entry::argument(
                        "default".into(),
                        self.strings.subagents_inherit.into(),
                    ));
                    for r in self
                        .session
                        .subagents()
                        .into_iter()
                        .filter(|r| !r.name.chars().any(char::is_whitespace))
                    {
                        values.push(Entry::argument(
                            crate::markdown::sanitize(&r.name),
                            self.strings
                                .lang
                                .child(crate::i18n::subagents::Word::Roles)
                                .into(),
                        ));
                    }
                }
                _ => {}
            }
        } else if cmd == "skills"
            && let Some((action, tail)) = arg.split_once(' ')
        {
            start = cursor - tail.trim_start().len();
            whole = true;
            if let Ok(data) = self.session.extensions() {
                if matches!(action, "show" | "enable" | "disable" | "history") {
                    for item in data.skills.items {
                        values.push(Entry::argument(
                            item.name,
                            self.strings.lang.skill(item.status.into()).into(),
                        ));
                    }
                } else if action == "mcp" {
                    for server in data.mcp.servers {
                        values.push(Entry::argument(server, "MCP".into()));
                    }
                }
            }
        } else if cmd == "memory"
            && let Some((action, tail)) = arg.split_once(' ')
        {
            start = cursor - tail.trim_start().len();
            match action {
                "list" | "add" => {
                    for kind in [
                        baiji_app::memory::Kind::Fact,
                        baiji_app::memory::Kind::Decision,
                        baiji_app::memory::Kind::Preference,
                        baiji_app::memory::Kind::Gotcha,
                    ] {
                        values.push(Entry::argument(
                            kind.as_str().to_owned(),
                            self.strings.lang.memory_kind(Some(kind)).into(),
                        ));
                    }
                }
                "edit" | "pin" | "delete" | "private"
                    if let Ok(book) = self.session.memory_book() =>
                {
                    for item in book.entries() {
                        values.push(Entry::argument(
                            item.short_id().to_owned(),
                            self.strings.lang.memory_kind(Some(item.kind)).into(),
                        ));
                    }
                }
                _ => {}
            }
        } else if cmd == "models"
            && let Some(tail) = arg
                .strip_prefix("use ")
                .or_else(|| arg.strip_prefix("show "))
        {
            start = cursor - tail.trim_start().len();
            if let Ok(library) =
                baiji_app::profiles::Library::open(&self.config_path, &self.workdir)
            {
                for name in library.names() {
                    let Ok(card) = library.card(&name) else {
                        continue;
                    };
                    values.push(Entry::argument(name, card.vendor.into()));
                }
            }
        } else if cmd == "settings" {
            let scoped = arg
                .strip_prefix("global ")
                .or_else(|| arg.strip_prefix("project "));
            if let Some(rest) = scoped {
                start = cursor - rest.trim_start().len();
            }
            let choices = if scoped.is_some() {
                baiji_app::preferences::GROUPS
            } else {
                arguments(cmd)
            };
            let description = self.strings.lang.pref(super::preferences::Word::Title);
            values.extend(
                choices
                    .iter()
                    .map(|v| Entry::argument((*v).into(), description.into())),
            );
            values.extend(
                baiji_app::preferences::FIELDS
                    .iter()
                    .filter(|f| f.editable() && f.group != "env" && !choices.contains(&f.key))
                    .map(|f| {
                        Entry::argument(f.key.into(), self.strings.lang.pref_group(f.group).into())
                    }),
            );
        } else if cmd == "commit"
            && let Some(tail) = arg.strip_prefix("split ")
        {
            start = cursor - tail.trim_start().len();
            values.extend(
                ["en", "zh"]
                    .into_iter()
                    .map(|s| Entry::argument(s.into(), self.strings.lang.advice().usage.into())),
            );
        } else if cmd == "review" {
            let desc = self.strings.lang.advice().usage;
            values.extend(
                arguments(cmd)
                    .iter()
                    .map(|s| Entry::argument(s.to_string(), desc.into())),
            );
            values.extend(
                self.git
                    .commits
                    .iter()
                    .map(|s| Entry::argument(s.clone(), self.strings.lang.git().history.into())),
            );
        } else if super::git::local(cmd) {
            let labels = self.strings.lang.git();
            let (verb, tail) = arg.split_once(' ').unwrap_or(("", arg));
            let (choices, description) = match (cmd, verb) {
                ("branch", "switch") => (&self.git.branches, labels.branches),
                ("git", "diff" | "staged") | ("blame", _) => (&self.git.paths, labels.work),
                ("history", "show") => (&self.git.commits, labels.history),
                _ => {
                    values.extend(
                        arguments(cmd)
                            .iter()
                            .map(|s| Entry::argument(s.to_string(), labels.usage.into())),
                    );
                    (&self.git.paths, "")
                }
            };
            if !description.is_empty() {
                whole = true;
                if cmd != "blame" {
                    start = cursor - tail.trim_start().len();
                }
                values.extend(
                    choices
                        .iter()
                        .filter(|s| s.trim() == *s && !s.chars().any(char::is_control))
                        .map(|s| Entry::argument(s.clone(), description.into())),
                );
            }
        } else if cmd == "permissions"
            && let Some((verb, tail)) = arg.split_once(' ')
        {
            whole = true;
            start = cursor - tail.trim_start().len();
            let desc = self
                .strings
                .lang
                .permission(crate::i18n::permissions::Word::Usage);
            match verb {
                "revoke" => {
                    for g in self.session.permissions().grants() {
                        values.push(Entry::argument(
                            g.id.to_string(),
                            crate::markdown::sanitize(&g.tool),
                        ));
                    }
                    values.push(Entry::argument("all".into(), desc.into()));
                }
                "enable" | "disable" => {
                    if let Some(access) = self.session.project_access() {
                        for server in &access.servers {
                            if !server.name.chars().any(char::is_control) {
                                values.push(Entry::argument(server.name.clone(), desc.into()));
                            }
                        }
                    }
                }
                _ => return false,
            }
        } else if cmd == "context"
            && let Some((verb, tail)) = arg.split_once(' ')
        {
            whole = true;
            start = cursor - tail.trim_start().len();
            let saved: Vec<_> = match verb {
                "unpin" => self.selection.pins().to_vec(),
                "include" => self
                    .selection
                    .exclusions()
                    .iter()
                    .map(|p| baiji_app::references::mention(&p.to_string_lossy()))
                    .collect(),
                _ => return false,
            };
            let desc = self.strings.lang.context_usage();
            values.extend(saved.into_iter().map(|s| Entry::argument(s, desc.into())));
            if values.is_empty() {
                return true;
            }
        } else if cmd == "todo"
            && let Some((verb, tail)) = arg.split_once(' ')
        {
            if !matches!(verb, "done" | "remove" | "edit" | "next" | "split")
                || tail.trim_start().contains(' ')
            {
                return false;
            }
            start = cursor - tail.trim_start().len();
            if let Some(todos) = &self.todos {
                if self.priority_scope().stages_active() {
                    return true;
                }
                let scope = (verb == "next").then(|| self.priority_scope());
                let items = todos.items();
                let waiting = items
                    .iter()
                    .filter(|t| t.status != baiji_harness::TodoStatus::Done)
                    .filter_map(|t| t.parent_id)
                    .collect::<std::collections::HashSet<_>>();
                let parents = items
                    .iter()
                    .filter_map(|t| t.parent_id)
                    .collect::<std::collections::HashSet<_>>();
                if verb == "split" && (self.plan_mode || !self.priority_scope().allows_split()) {
                    return true;
                }
                for todo in items {
                    if (verb == "split" && (todo.parent_id.is_some() || parents.contains(&todo.id)))
                        || (matches!(verb, "done" | "next" | "split")
                            && (todo.status == baiji_harness::TodoStatus::Done
                                || waiting.contains(&todo.id)))
                        || scope.as_ref().is_some_and(|s| !s.can_prioritize(todo.id))
                    {
                        continue;
                    }
                    values.push(Entry::argument(
                        todo.id.to_string(),
                        format!("{} {}", todo.status.marker(), todo.content),
                    ));
                }
            }
        } else if matches!(cmd, "changes" | "diff" | "undo")
            && let Some((verb, tail)) = arg.split_once(' ')
            && (matches!(verb, "op") || cmd == "undo" && matches!(verb, "hunk" | "task"))
        {
            let Some(history) = self.session.change_history() else {
                return false;
            };
            start = cursor - tail.trim_start().len();
            if verb == "hunk"
                && let Some((id, part)) = tail.trim_start().split_once(' ')
            {
                let Some(hunks) = id.parse().ok().and_then(|id| history.hunks(id).ok()) else {
                    return false;
                };
                start = cursor - part.trim_start().len();
                for h in hunks {
                    values.push(Entry::argument(
                        h.number.to_string(),
                        format!("-{},{}  +{},{}", h.old_line, h.removed, h.new_line, h.added),
                    ));
                }
            } else {
                let mut seen = std::collections::HashSet::new();
                for op in history.operations() {
                    let id = if verb == "task" { op.task } else { op.id };
                    if seen.insert(id) {
                        values.push(Entry::argument(
                            id.to_string(),
                            format!("#{}  {}", op.task, crate::markdown::sanitize(&op.path)),
                        ));
                    }
                }
            }
        } else if cmd == "checkpoint"
            && let Some(part) = arg.strip_prefix("drop ")
        {
            whole = true;
            start = cursor - part.trim_start().len();
            if let Some(history) = self.session.change_history() {
                for mark in history.checkpoints() {
                    values.push(Entry::argument(
                        mark,
                        self.strings.lang.commands().checkpoint.into(),
                    ));
                }
            }
        } else if matches!(cmd, "diff" | "undo") {
            whole = true;
            let words = self.strings.lang.commands();
            if cmd == "undo" {
                values.push(Entry::argument("all".into(), words.all_changes.into()));
                values.extend(["op", "task", "hunk"].iter().map(|v| {
                    Entry::argument(v.to_string(), self.strings.lang.changes().usage.into())
                }));
            }
            if let Some(history) = self.session.change_history() {
                for path in history.review_paths() {
                    let value = if path.starts_with("op ")
                        || cmd == "undo"
                            && (path == "all"
                                || path.starts_with("hunk ")
                                || path.starts_with("task "))
                    {
                        format!("./{path}")
                    } else {
                        path
                    };
                    values.push(Entry::argument(value, words.tracked.into()));
                }
            }
        } else if cmd == "restore" {
            whole = true;
            if let Some(history) = self.session.change_history() {
                for mark in history.checkpoints() {
                    values.push(Entry::argument(
                        mark,
                        self.strings.lang.commands().checkpoint.into(),
                    ));
                }
            }
        } else if cmd == "kill" {
            if let Some(jobs) = &self.jobs {
                for (id, _, _, state) in jobs.snapshot() {
                    if state == baiji_app::JobState::Running {
                        values.push(Entry::argument(id.to_string(), state.label()));
                    }
                }
            }
        } else if cmd == "help" {
            self.menu = Some(Menu::new(self.catalog(), arg, None));
            return true;
        } else {
            let desc = SLASH_COMMANDS
                .iter()
                .find(|(c, _, _)| *c == cmd)
                .map(|(_, en, zh)| {
                    if self.strings.lang == Lang::Zh {
                        *zh
                    } else {
                        *en
                    }
                })
                .unwrap_or("");
            values.extend(
                arguments(cmd)
                    .iter()
                    .map(|v| Entry::argument((*v).into(), desc.into())),
            );
        }
        let prefix = text[start..cursor].to_ascii_lowercase();
        values.retain(|e| e.value.to_ascii_lowercase().starts_with(&prefix));
        let end = if whole {
            // A checkpoint or path may contain spaces. Do not destroy a
            // suffix or a pasted block when the cursor is in the middle.
            if cursor != text.len() {
                return false;
            }
            cursor
        } else {
            cursor
                + text[cursor..]
                    .find(char::is_whitespace)
                    .unwrap_or(text.len() - cursor)
        };
        match values.len() {
            0 => return false,
            1 => self.insert_choice(start..end, &values[0].value),
            _ => self.menu = Some(Menu::new(values, "", Some(start..end))),
        }
        true
    }

    fn insert_choice(&mut self, span: Range<usize>, value: &str) {
        let add_space = span.end == self.input.text().len();
        self.input.replace(span, value);
        if add_space {
            self.input.insert_char(' ');
        }
    }

    pub(super) fn menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = &mut self.menu else { return };
        let last = menu.visible.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::F(1) => self.menu = None,
            KeyCode::Up => menu.selected = menu.selected.saturating_sub(1),
            KeyCode::Down => menu.selected = (menu.selected + 1).min(last),
            KeyCode::PageUp => menu.selected = menu.selected.saturating_sub(menu.page),
            KeyCode::PageDown => menu.selected = (menu.selected + menu.page).min(last),
            KeyCode::Home => menu.selected = 0,
            KeyCode::End => menu.selected = last,
            KeyCode::Left | KeyCode::BackTab if menu.is_help() => menu.cycle(true),
            KeyCode::Right if menu.is_help() => menu.cycle(false),
            KeyCode::Enter | KeyCode::Tab => {
                let Some(choice) = menu.current().map(|e| e.value.clone()) else {
                    return;
                };
                let span = menu.span.clone();
                self.menu = None;
                if let Some(span) = span {
                    self.insert_choice(span, &choice);
                } else {
                    // Keep an existing F1 draft as the argument. Selecting
                    // help never dispatches a command or approves work.
                    let text = self.input.text();
                    if text.starts_with('/') {
                        let end = text.find(char::is_whitespace).unwrap_or(text.len());
                        self.insert_choice(0..end, &choice);
                    } else {
                        self.input.replace(0..0, &format!("{choice} "));
                    }
                }
            }
            _ => {
                if Self::edit_key(&mut menu.query, key) {
                    menu.filter();
                }
            }
        }
    }
}
