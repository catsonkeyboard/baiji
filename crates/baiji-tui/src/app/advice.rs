//! Patch review and commit drafting are separate from ordinary chat and tool
//! approval. No repository write can follow a model result without two keys.
use super::{App, ChatLine, InputBuffer};
use crate::i18n::Lang;
use baiji_app::git::{
    CommitPlan, Error, PatchKind, Repository,
    advice::{Answer, Failure, Mode, Snapshot},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{collections::BTreeSet, sync::Arc};
use tokio::task::JoinHandle;

pub(super) fn local(cmd: &str) -> bool {
    matches!(cmd, "review" | "commit")
}

fn parse(cmd: &str, args: &str, lang: Lang) -> Option<(Mode, bool)> {
    let mut zh = lang == Lang::Zh;
    let mode = match cmd {
        "review" => match args {
            "" => Mode::Working,
            "diff" => Mode::Unstaged,
            "staged" => Mode::Staged,
            id if (7..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_hexdigit()) => {
                Mode::Revision(id.into())
            }
            _ => return None,
        },
        "commit" => {
            let mut words = args.split_whitespace().peekable();
            let split = words.next_if_eq(&"split").is_some();
            match words.next() {
                Some("zh") => zh = true,
                Some("en") => zh = false,
                None => {}
                _ => return None,
            }
            if words.next().is_some() {
                return None;
            }
            Mode::Commit { split }
        }
        _ => return None,
    };
    Some((mode, zh))
}

pub(super) enum Update {
    Opened(Arc<Snapshot>),
    Answer(Answer),
    Failed(Failure),
    Ready(Box<CommitPlan>),
    Published(String, Arc<Snapshot>),
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum Step {
    Loading,
    Preview,
    Sending,
    Results,
    Editing,
    Preparing,
    Confirm,
    Publishing,
    Finished,
    Failed,
}

#[derive(Default)]
pub(crate) struct Editor {
    fields: [InputBuffer; 2],
    active: usize,
}
impl Editor {
    pub fn lines(&self) -> [String; 2] {
        std::array::from_fn(|i| {
            let mut value = self.fields[i].text().to_owned();
            if i == self.active {
                value.insert(self.fields[i].cursor(), '▏');
            }
            value
        })
    }
}
pub(crate) struct Panel {
    pub editor: Editor,
    pub step: Step,
    job: Option<JoinHandle<Result<Update, Error>>>,
    pub snapshot: Option<Arc<Snapshot>>,
    pub selected: BTreeSet<usize>,
    pub answer: Option<Answer>,
    pub focus: usize,
    pub zh: bool,
    pub patch: bool,
    pub plan: Option<Box<CommitPlan>>,
    pub notice: String,
    pub scroll: usize,
    pub page: usize,
    pub max: usize,
    pub rendered: Option<(usize, Vec<ratatui::text::Line<'static>>)>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(job) = &self.job
            && self.step != Step::Publishing
        {
            job.abort();
        }
    }
}

impl Panel {
    pub(super) async fn receive(panel: &mut Option<Self>) -> Result<Update, Error> {
        let Some(job) = panel.as_mut().and_then(|p| p.job.as_mut()) else {
            return std::future::pending().await;
        };
        job.await.map_err(|_| Error::Failed)?
    }
    pub(super) fn paste(&mut self, text: &str) {
        if self.step == Step::Editing {
            let field = &mut self.editor.fields[self.editor.active];
            let clean = super::sanitize_paste(text);
            if field.text().len() + clean.len() <= 4096 {
                field.insert_str(&clean);
                self.rendered = None;
            }
        }
    }

    fn edit(&mut self, key: KeyEvent, lang: Lang) {
        self.rendered = None;
        self.notice.clear();
        match key.code {
            KeyCode::Esc => self.step = Step::Results,
            KeyCode::Tab | KeyCode::BackTab => self.editor.active = 1 - self.editor.active,
            KeyCode::Enter => {
                let Some(Answer::Drafts(groups)) = &mut self.answer else {
                    return;
                };
                if groups[self.focus].revise(
                    self.zh,
                    self.editor.fields[0].text(),
                    self.editor.fields[1].text(),
                ) {
                    self.step = Step::Results;
                } else {
                    self.notice = lang.advice().invalid.into();
                }
            }
            _ => {
                let field = &mut self.editor.fields[self.editor.active];
                if field.text().len() < 4096
                    || !matches!(key.code, KeyCode::Char(_))
                    || key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    App::edit_key(field, key);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.scroll = 0;
        self.rendered = None;
        self.patch = false;
    }
    pub fn count(&self) -> usize {
        match &self.answer {
            Some(Answer::Drafts(groups)) => groups.len(),
            Some(Answer::Review(issues)) => issues.len(),
            None => self.snapshot.as_ref().map_or(0, |s| s.files().len()),
        }
    }
    pub fn can_commit(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.can_commit())
            && self.step == Step::Results
            && matches!(&self.answer,Some(Answer::Drafts(groups)) if !groups.is_empty())
    }

    pub fn heading(&self, lang: Lang) -> String {
        let w = lang.advice();
        let git = lang.git();
        let Some(s) = &self.snapshot else {
            return git.loading.into();
        };
        let action = match s.mode() {
            Mode::Commit { split: true } => w.split,
            Mode::Commit { split: false } => w.draft,
            _ => w.review,
        };
        let source = match s.kind() {
            PatchKind::Staged => git.staged,
            PatchKind::Diff => git.work,
            PatchKind::Working => w.working,
            PatchKind::Last => s.revision().unwrap_or("HEAD"),
        };
        format!("{action} · {source}")
    }
}

impl App {
    pub(super) fn advice_command(&mut self, cmd: &str, args: &str) {
        let lang = self.strings.lang;
        let Some((mode, zh)) = parse(cmd, args, lang) else {
            self.lines
                .push(ChatLine::System(lang.advice().usage.into()));
            return;
        };
        if self.agent_running || self.pending.is_some() {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return;
        }
        let root = self.workdir.clone();
        let exclusions = self.selection.exclusions().to_vec();
        let job = tokio::task::spawn_blocking(move || {
            let snapshot = Repository::open(&root)?.advice(mode, &exclusions)?;
            Ok(Update::Opened(Arc::new(snapshot)))
        });
        self.advice = Some(Panel {
            step: Step::Loading,
            editor: Default::default(),
            job: Some(job),
            snapshot: None,
            selected: BTreeSet::new(),
            answer: None,
            focus: 0,
            zh,
            patch: false,
            plan: None,
            notice: String::new(),
            scroll: 0,
            page: 1,
            max: 0,
            rendered: None,
        });
    }

    pub(super) fn show_advice(&mut self, result: Result<Update, Error>) {
        let Some(panel) = self.advice.as_mut() else {
            return;
        };
        let lang = self.strings.lang;
        panel.job = None;
        panel.reset();
        match result {
            Err(error) if panel.step == Step::Loading => {
                self.advice = None;
                self.lines
                    .push(ChatLine::System(format!("Git · {}", lang.git_error(error))));
                self.jump_to_bottom();
            }
            Err(error) => {
                let publishing = panel.step == Step::Publishing;
                panel.notice = lang.git_error(error);
                panel.step = Step::Results;
                if publishing {
                    self.spawn_dirty_refresh();
                }
            }
            Ok(Update::Opened(snapshot)) => {
                self.input.clear();
                panel.selected = snapshot.all();
                panel.snapshot = Some(snapshot);
                panel.step = Step::Preview;
            }
            Ok(Update::Answer(answer)) => {
                panel.focus = 0;
                panel.answer = Some(answer);
                panel.step = Step::Results;
            }
            Ok(Update::Failed(err)) => {
                panel.notice = lang.analysis_error(err).into();
                panel.step = Step::Failed;
            }
            Ok(Update::Ready(plan)) => {
                panel.plan = Some(plan);
                panel.step = Step::Confirm;
            }
            Ok(Update::Published(id, snapshot)) => {
                panel.snapshot = Some(snapshot);
                panel.notice = format!("{}  {id}", lang.advice().committed);
                if let Some(Answer::Drafts(groups)) = &mut panel.answer {
                    groups.remove(panel.focus);
                    panel.focus = 0;
                    panel.step = if groups.is_empty() {
                        Step::Finished
                    } else {
                        Step::Results
                    };
                }
                self.awaiting_plan = false;
                self.git.commits.clear();
                self.spawn_dirty_refresh();
            }
        }
    }

    pub(super) fn advice_key(&mut self, key: KeyEvent) {
        let Some(panel) = self.advice.as_mut() else {
            return;
        };
        if panel.step == Step::Editing {
            panel.edit(key, self.strings.lang);
            return;
        }
        if panel.step == Step::Publishing {
            return;
        }
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
            if panel.step == Step::Confirm {
                panel.plan = None;
                panel.step = Step::Results;
                panel.reset();
            } else {
                self.advice = None;
            }
            return;
        }
        if self.pending.is_some() || self.agent_running || panel.job.is_some() {
            return;
        }
        let plain = key.modifiers == KeyModifiers::NONE;
        let Some(snapshot) = panel.snapshot.clone() else {
            return;
        };
        match key.code {
            KeyCode::Up => panel.scroll = panel.scroll.saturating_sub(1),
            KeyCode::Down => panel.scroll = (panel.scroll + 1).min(panel.max),
            KeyCode::Home => panel.scroll = 0,
            KeyCode::End => panel.scroll = panel.max,
            KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(panel.page),
            KeyCode::PageDown => panel.scroll = (panel.scroll + panel.page).min(panel.max),
            _ if !plain => {}
            KeyCode::Left | KeyCode::Right
                if matches!(panel.step, Step::Preview | Step::Results) && panel.count() > 0 =>
            {
                let len = panel.count();
                panel.focus = (panel.focus
                    + if key.code == KeyCode::Right {
                        1
                    } else {
                        len - 1
                    })
                    % len;
                panel.reset();
            }
            KeyCode::Char(' ') if panel.step == Step::Preview => {
                let id = panel.focus + 1;
                if !panel.selected.remove(&id) {
                    panel.selected.insert(id);
                }
                panel.notice.clear();
                panel.reset();
            }
            KeyCode::Char('y') if panel.step == Step::Preview => {
                if panel.selected.is_empty() {
                    panel.notice = self.strings.lang.advice().no_selection.into();
                    panel.rendered = None;
                    return;
                }
                let selected = panel.selected.clone();
                let session = self.session.clone();
                let zh = panel.zh;
                panel.step = Step::Sending;
                panel.notice.clear();
                panel.reset();
                panel.job = Some(tokio::spawn(async move {
                    Ok(
                        match session.analyze_patch(&snapshot, &selected, zh).await {
                            Ok(answer) => Update::Answer(answer),
                            Err(err) => Update::Failed(err),
                        },
                    )
                }));
            }
            KeyCode::Char('r') if panel.step == Step::Failed => {
                panel.notice.clear();
                panel.step = Step::Preview;
                panel.reset();
            }
            KeyCode::Char('d') if panel.step == Step::Results => {
                panel.scroll = 0;
                panel.rendered = None;
                panel.patch = !panel.patch;
            }
            KeyCode::Char('l')
                if panel.step == Step::Results
                    && matches!(panel.answer, Some(Answer::Drafts(_))) =>
            {
                panel.zh = !panel.zh;
                panel.reset();
            }
            KeyCode::Char('e') if panel.step == Step::Results => {
                let Some(Answer::Drafts(groups)) = &panel.answer else {
                    return;
                };
                let message = groups[panel.focus].message(panel.zh);
                let Some((header, body)) = message.split_once("\n\n") else {
                    return;
                };
                panel.editor.fields[0].set(header);
                panel.editor.fields[1].set(body);
                panel.editor.active = 0;
                panel.notice.clear();
                panel.step = Step::Editing;
                panel.reset();
            }
            KeyCode::Char('c') if panel.can_commit() && !self.plan_mode => {
                let Some(Answer::Drafts(groups)) = &panel.answer else {
                    return;
                };
                let draft = groups[panel.focus].clone();
                let zh = panel.zh;
                panel.notice.clear();
                panel.step = Step::Preparing;
                panel.reset();
                panel.job = Some(tokio::task::spawn_blocking(move || {
                    Ok(Update::Ready(Box::new(snapshot.commit_plan(&draft, zh)?)))
                }));
            }
            KeyCode::Char('y') if panel.step == Step::Confirm && !self.plan_mode => {
                let Some(plan) = panel.plan.take() else {
                    return;
                };
                panel.step = Step::Publishing;
                panel.reset();
                panel.job = Some(tokio::task::spawn_blocking(move || {
                    let (id, next) = plan.apply_group(&snapshot)?;
                    Ok(Update::Published(id, Arc::new(next)))
                }));
            }
            _ => {}
        }
    }
}
