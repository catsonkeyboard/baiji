//! 本地会话管理。标题与标记单独保存，既不改写对话，也不改变会话写锁的日志版本。
use crate::{JsonlStore, Record, SessionMeta, TodoStatus, persist::records};
use anyhow::{Context, Result, ensure};
use baiji_ai::Role;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionLabels {
    pub title: Option<String>,
    pub favorite: bool,
    pub pinned: bool,
    pub archived: bool,
}

impl SessionLabels {
    pub(crate) fn read(log: &Path) -> Result<Self> {
        let path = log.with_extension("meta.json");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
            Ok(meta) => ensure!(meta.is_file(), "invalid session labels file"),
        }
        serde_json::from_reader(fs::File::open(&path)?)
            .with_context(|| format!("invalid session labels: {}", path.display()))
    }

    pub(crate) fn apply(&self, meta: &mut SessionMeta) {
        if let Some(title) = &self.title {
            meta.title = Some(title.clone());
        }
    }
}

#[derive(Default)]
pub struct SessionCatalog {
    pub sessions: Vec<SessionMeta>,
    pub labels: HashMap<String, SessionLabels>,
}

#[derive(Debug, Clone)]
pub enum SessionEdit {
    Rename(String),
    Favorite(bool),
    Pin(bool),
    Archive(bool),
}

#[derive(Debug, Serialize)]
pub struct SessionSummary {
    pub meta: SessionMeta,
    pub labels: SessionLabels,
    pub turns: usize,
    pub tool_calls: usize,
    pub open_todos: usize,
    pub total_todos: usize,
    pub first_question: String,
    pub last_answer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<crate::TaskProgress>,
}

#[derive(Clone)]
pub struct SessionLibrary {
    workspace: Option<PathBuf>,
    store: JsonlStore,
    project: Option<String>,
}

fn excerpt(text: &str) -> String {
    let mut excerpt = text
        .split_whitespace()
        .take(120)
        .collect::<Vec<_>>()
        .join(" ");
    if let Some((end, _)) = excerpt.char_indices().nth(160) {
        excerpt.truncate(end);
        excerpt.push('…');
    }
    excerpt.retain(|c| !c.is_control());
    excerpt
}

impl SessionLibrary {
    /// 构造只读入口时不创建目录，以便未配置的 CLI 也能查看会话。
    pub fn new(dir: PathBuf, project: Option<String>) -> Self {
        Self {
            workspace: None,
            store: JsonlStore { dir },
            project,
        }
    }

    pub fn with_workspace(mut self, root: &Path) -> Self {
        if self.project.as_ref() == Some(&crate::project_key(root)) {
            self.workspace = Some(root.to_owned());
        }
        self
    }

    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub fn check_session(&self, id: &str) -> Result<()> {
        self.owned(id).map(|_| ())
    }

    fn owned(&self, id: &str) -> Result<(PathBuf, SessionMeta)> {
        let path = self.store.file_path(id)?;
        ensure!(
            fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()),
            "session not found: {id}"
        );
        let meta = self.store.metadata(id)?;
        meta.check_project(self.project.as_deref())?;
        Ok((path, meta))
    }

    pub fn catalog(&self, query: &str, cancel: &CancellationToken) -> Result<SessionCatalog> {
        let mut catalog = JsonlStore::catalog_in(&self.store.dir, cancel)?;
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(catalog);
        }
        let mut hits = Vec::new();
        for meta in catalog.sessions {
            ensure!(!cancel.is_cancelled(), "search cancelled");
            let matches = [
                Some(meta.id.as_str()),
                meta.title.as_deref(),
                meta.project.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|s| s.to_lowercase().contains(&needle));
            // 跨项目仅在可见元信息中搜索，不扫描其它项目的对话内容。
            if matches {
                hits.push(meta);
            } else if meta.check_project(self.project.as_deref()).is_ok() {
                for row in records(&self.store.file_path(&meta.id)?)? {
                    ensure!(!cancel.is_cancelled(), "search cancelled");
                    if let Record::Message { message } = row?
                        && let Some(text) = crate::recall::searchable_text(message, false)
                        && text.to_lowercase().contains(&needle)
                    {
                        hits.push(meta);
                        break;
                    }
                }
            }
        }
        catalog.sessions = hits;
        Ok(catalog)
    }

    /// 自动恢复只接受当前项目，旧版无归属记录必须由用户显式选择。
    pub fn latest(&self) -> Result<String> {
        self.latest_available()?.context(
            "当前项目没有可继续的会话。使用 baiji --sessions 查看，或运行 baiji 新建会话。",
        )
    }
    pub fn latest_available(&self) -> Result<Option<String>> {
        let catalog = JsonlStore::catalog_in(&self.store.dir, &CancellationToken::new())?;
        let mut candidates = Vec::new();
        for meta in catalog.sessions {
            if meta.project.is_none()
                || meta.project != self.project
                || catalog
                    .labels
                    .get(&meta.id)
                    .is_some_and(|flags| flags.archived)
            {
                continue;
            }
            let path = self.store.file_path(&meta.id)?;
            candidates.push((path.metadata()?.modified()?, meta.created_at, meta.id));
        }
        candidates.sort_unstable();
        for (_, _, id) in candidates.into_iter().rev() {
            let mut saved_task = false;
            let mut pending_todos = false;
            for row in records(&self.store.file_path(&id)?)? {
                match row? {
                    Record::Message { message }
                        if message.role == Role::User && !message.content.trim().is_empty() =>
                    {
                        return Ok(Some(id));
                    }
                    // A crash may happen after /goal or /spec but before
                    // the first prompt is submitted.
                    Record::Todo { items } => {
                        pending_todos = items.iter().any(|item| item.status != TodoStatus::Done)
                    }
                    Record::Task { state } => {
                        saved_task = state.goal.is_some() || state.spec.is_some()
                    }
                    _ => {}
                }
            }
            if saved_task || pending_todos {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    pub fn edit(&self, id: &str, edit: SessionEdit) -> Result<SessionLabels> {
        let (path, _) = self.owned(id)?;
        let _lock = self.store.lock(id, None)?;
        let mut labels = SessionLabels::read(&path)?;
        match edit {
            SessionEdit::Rename(title) => {
                let title = title.trim();
                ensure!(
                    !title.is_empty()
                        && title.chars().count() <= 120
                        && !title.chars().any(char::is_control),
                    "expected a single-line title of 1–120 characters"
                );
                labels.title = Some(title.into());
            }
            SessionEdit::Favorite(v) => labels.favorite = v,
            SessionEdit::Pin(v) => labels.pinned = v,
            SessionEdit::Archive(v) => labels.archived = v,
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.store.dir)?;
        serde_json::to_writer(&mut tmp, &labels)?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(path.with_extension("meta.json"))?;
        Ok(labels)
    }

    pub fn summary(&self, id: &str) -> Result<SessionSummary> {
        let (path, mut meta) = self.owned(id)?;
        let labels = SessionLabels::read(&path)?;
        labels.apply(&mut meta);
        let mut result = SessionSummary {
            meta,
            labels,
            turns: 0,
            tool_calls: 0,
            open_todos: 0,
            total_todos: 0,
            first_question: String::new(),
            last_answer: String::new(),
            task: None,
        };
        let mut todos = Vec::new();
        let mut workflow = crate::Workflow::default();
        for record in records(&path)? {
            match record? {
                Record::Message { message } => {
                    result.tool_calls += message.tool_calls.as_ref().map_or(0, Vec::len);
                    let role = message.role;
                    if let Some(text) = crate::recall::searchable_text(message, false) {
                        if role == Role::User {
                            result.turns += 1;
                            if result.first_question.is_empty() {
                                result.first_question = excerpt(&text);
                            }
                        } else {
                            result.last_answer = excerpt(&text);
                        }
                    }
                }
                Record::Task { state } => workflow = *state,
                Record::Todo { items } => {
                    result.total_todos = items.len();
                    result.open_todos = items
                        .iter()
                        .filter(|i| i.status != TodoStatus::Done)
                        .count();
                    todos = items;
                }
                _ => {}
            }
        }
        if !matches!(
            workflow.status,
            crate::TaskStatus::Running | crate::TaskStatus::Verifying
        ) || !self.store.has_writer(id)?
        {
            workflow.on_replay(&todos);
        }
        result.task = workflow.progress(&todos);
        if let Some(info) = result.task.as_mut()
            && info.phase == Some(crate::SpecPhase::Draft)
            && !matches!(
                info.status,
                crate::TaskStatus::Cancelled
                    | crate::TaskStatus::Running
                    | crate::TaskStatus::Verifying
            )
            && let Some(root) = &self.workspace
            && let Some(spec) = workflow.spec.as_ref().filter(|s| s.structured)
        {
            info.assess_draft(crate::design::check(root, &spec.slug), spec.staged);
        }
        if let Some(info) = result.task.as_mut()
            && info.delivery.is_some()
            && !matches!(
                info.status,
                crate::TaskStatus::Cancelled
                    | crate::TaskStatus::Running
                    | crate::TaskStatus::Verifying
            )
            && let Some(root) = &self.workspace
            && workflow.delivery_files(root, &todos, false).is_err()
        {
            info.status = crate::TaskStatus::Blocked;
            info.blocker = Some(crate::TaskBlock::OutputChanged);
            info.can_continue = false;
        }
        Ok(result)
    }

    /// 导出未压缩的对话正文。工具参数、工具结果、推理、系统消息和摘要都不导出。
    pub fn export(&self, id: &str, dest: &Path) -> Result<usize> {
        let (log, mut meta) = self.owned(id)?;
        SessionLabels::read(&log)?.apply(&mut meta);
        let json = match dest
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("md" | "markdown") => false,
            Some("json") => true,
            _ => anyhow::bail!("choose a .md or .json file"),
        };
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        ensure!(
            !parent
                .canonicalize()?
                .starts_with(self.store.dir.canonicalize()?),
            "choose a destination outside session storage"
        );
        ensure!(!dest.try_exists()?, "export destination already exists");
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let mut count = 0;
        {
            let mut out = BufWriter::new(&mut tmp);
            if json {
                write!(out, "{{\"session\":")?;
                serde_json::to_writer(&mut out, &meta)?;
                write!(out, ",\"messages\":[")?;
            } else {
                writeln!(
                    out,
                    "# {}\n\n`{}` · {}\n",
                    meta.title.as_deref().unwrap_or(id),
                    id,
                    meta.created_at
                )?;
            }
            for row in records(&log)? {
                if let Record::Message { message } = row? {
                    let role = message.role;
                    let Some(content) = crate::recall::searchable_text(message, false) else {
                        continue;
                    };
                    if json {
                        if count > 0 {
                            write!(out, ",")?;
                        }
                        serde_json::to_writer(
                            &mut out,
                            &serde_json::json!({"role":role,"content":content}),
                        )?;
                    } else {
                        let name = if role == Role::User {
                            "User"
                        } else {
                            "Assistant"
                        };
                        writeln!(out, "## {name}\n\n{content}\n")?;
                    }
                    count += 1;
                }
            }
            if json {
                writeln!(out, "]}}")?;
            }
            out.flush()?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(dest)
            .context("cannot create the export file")?;
        Ok(count)
    }
}
