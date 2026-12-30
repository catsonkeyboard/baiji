//! recall 工具：检索历史会话 / 取回原始对话
//!
//! 会话 JSONL 只追加、保留全部原文（压缩只改内存视图），所以这里能找回：
//! - 过去会话里讨论过的内容（默认限定当前项目）
//! - 当前会话里已被摘要压缩掉的原始轮次（`session: "current"`）
//!
//! 两种模式：
//! - 搜索：`query` → 关键词打分（短语命中、词覆盖率、命中密度），每个会话最多 2 条
//! - 读取：`session` + `around` 或 `start`/`end` → 返回这些消息的原文（截断）
//!
//! 当前会话直接定位，其他搜索按修改时间倒序逐行扫描，最多检查 300 个文件。

use crate::persist::Record;
use anyhow::Result;
use async_trait::async_trait;
use baiji_agent::{AgentTool, ToolOutput};
use baiji_ai::{Message, Role};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio_util::sync::CancellationToken;

/// 搜索最多扫描的会话文件数（按修改时间倒序）
pub const MAX_SESSION_FILES: usize = 300;
const SNIPPET_CHARS: usize = 240;
const READ_MESSAGE_CHARS: usize = 1500;
const READ_TOOL_RESULT_CHARS: usize = 300;
const MAX_PER_SESSION: usize = 2;

/// 当前会话 id 的共享句柄（harness 每次 run 开始时写入）
pub type SessionCursor = Arc<RwLock<Option<String>>>;

#[derive(Clone)]
pub struct RecallTool {
    sessions_dir: PathBuf,
    project: Option<String>,
    current: SessionCursor,
    scoped: bool,
}

impl RecallTool {
    pub fn new(
        sessions_dir: impl Into<PathBuf>,
        project: Option<String>,
        current: SessionCursor,
    ) -> Self {
        Self {
            sessions_dir: sessions_dir.into(),
            project,
            current,
            scoped: false,
        }
    }

    /// Application sessions may inspect their own project only. Legacy
    /// untagged logs are reachable solely through an explicit current session.
    pub fn project_scoped(mut self) -> Self {
        self.scoped = true;
        self
    }

    fn visible(&self, meta: &crate::SessionMeta) -> bool {
        !self.scoped
            || (meta.project.is_some() && meta.project == self.project)
            || (meta.project.is_none() && self.current_id().as_ref() == Some(&meta.id))
    }

    fn current_id(&self) -> Option<String> {
        self.current.read().ok().and_then(|g| g.clone())
    }
}

/// 只保留最近的候选文件，避免目录内会话数量决定排序占用的内存。
fn session_files(dir: &Path, cancel: &CancellationToken) -> Vec<PathBuf> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut recent = BinaryHeap::with_capacity(MAX_SESSION_FILES + 1);
    for entry in entries.flatten() {
        if cancel.is_cancelled() {
            break;
        }
        let path = entry.path();
        if !path.extension().is_some_and(|e| e == "jsonl")
            || !entry.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        recent.push(Reverse((mtime, path)));
        if recent.len() > MAX_SESSION_FILES {
            recent.pop();
        }
    }
    recent
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((_, path))| path)
        .collect()
}

/// 原始编号只由 Message 行决定，Summary 和待办不占号。检查归属后才读取正文。
fn visit_messages(
    path: &Path,
    accept: impl FnOnce(&crate::SessionMeta, &crate::SessionLabels) -> bool,
    cancel: &CancellationToken,
    mut visit: impl FnMut(usize, Message),
) -> Option<(crate::SessionMeta, usize)> {
    let id = path.file_stem()?.to_str()?;
    if !crate::JsonlStore::valid_id(id) || cancel.is_cancelled() {
        return None;
    }
    let mut records = crate::persist::records(path).ok()?;
    let Record::Started { mut meta } = records.next()?.ok()? else {
        return None;
    };
    let labels = crate::SessionLabels::read(path).ok()?;
    if meta.id != id || !accept(&meta, &labels) {
        return None;
    }
    let mut count = 0;
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        let Some(row) = records.next() else { break };
        match row.ok()? {
            Record::Title { title } => meta.title = Some(title),
            Record::Message { message } => {
                visit(count, message);
                count += 1;
            }
            Record::Started { .. } => return None,
            _ => {}
        }
    }
    labels.apply(&mut meta);
    Some((meta, count))
}

const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "of", "and", "or", "to", "in", "on", "is", "are", "was", "for", "with", "it",
    "this", "that", "we", "how", "what", "did", "do", "be", "at", "by", "from",
];

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{3040}'..='\u{30FF}' | '\u{AC00}'..='\u{D7AF}')
}

/// 查询分词：ASCII 词（小写、≥2 字符、去停用词）+ CJK 二元组（孤字单独成词）
pub fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut push = |t: String| {
        if !terms.contains(&t) {
            terms.push(t);
        }
    };
    let mut word = String::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let flush_cjk = |run: &mut Vec<char>, push: &mut dyn FnMut(String)| {
        match run.len() {
            0 => {}
            1 => push(run[0].to_string()),
            _ => {
                for pair in run.windows(2) {
                    push(pair.iter().collect());
                }
            }
        }
        run.clear();
    };
    for c in query.chars().chain(std::iter::once(' ')) {
        if is_cjk(c) {
            if !word.is_empty() {
                let w = std::mem::take(&mut word).to_lowercase();
                if w.chars().count() >= 2 && !STOP_WORDS.contains(&w.as_str()) {
                    push(w);
                }
            }
            cjk_run.push(c);
        } else {
            flush_cjk(&mut cjk_run, &mut push);
            if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' {
                word.push(c);
            } else if !word.is_empty() {
                let w = std::mem::take(&mut word)
                    .trim_matches(|c| c == '.' || c == '-')
                    .to_lowercase();
                if w.chars().count() >= 2 && !STOP_WORDS.contains(&w.as_str()) {
                    push(w);
                }
            }
        }
    }
    terms
}

/// 消息文本打分：None = 命中词数不够
fn score_text(text_lower: &str, terms: &[String], phrase: &str) -> Option<f64> {
    if terms.is_empty() {
        return None;
    }
    let matched: Vec<&String> = terms
        .iter()
        .filter(|t| text_lower.contains(t.as_str()))
        .collect();
    let needed = match terms.len() {
        1 => 1,
        2 | 3 => 2,
        n => n.div_ceil(2),
    };
    if matched.len() < needed {
        return None;
    }
    let coverage = matched.len() as f64 / terms.len() as f64;
    let occurrences: usize = matched
        .iter()
        .map(|t| text_lower.matches(t.as_str()).count().min(5))
        .sum();
    let density = occurrences as f64 / (text_lower.len() as f64 / 400.0 + 1.0);
    let phrase_bonus = if phrase.chars().count() > 3 && text_lower.contains(phrase) {
        4.0
    } else {
        0.0
    };
    Some(phrase_bonus + coverage * 3.0 + matched.len() as f64 * 0.25 + density.min(2.0))
}

/// 命中处附近的单行摘要
fn snippet(text: &str, lower: &str, terms: &[String]) -> String {
    let matched = terms
        .iter()
        .filter_map(|term| lower.find(term.as_str()))
        .min()
        .unwrap_or(0);
    // 一个原字符可以展开为多个小写字符，不能将小写串的位置直接用于原串。
    let first = if text.is_ascii() {
        matched
    } else {
        let mut bytes = 0;
        text.chars()
            .take_while(|ch| {
                bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
                bytes <= matched
            })
            .count()
    };
    let start = first.saturating_sub(SNIPPET_CHARS / 3);
    let mut chars = text.chars().skip(start);
    let selected: String = chars.by_ref().take(SNIPPET_CHARS).collect();
    let mut out = selected.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        out.insert(0, '…');
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// 直接接管当前行文本，普通会话检索不复制工具输出。
pub(crate) fn searchable_text(message: Message, include_tools: bool) -> Option<String> {
    match message.role {
        Role::User | Role::Assistant
            if !message.content.trim().is_empty()
                && !message.content.starts_with("[system notice]") =>
        {
            Some(message.content)
        }
        Role::Tool if include_tools => {
            let mut results = message.tool_results?.into_iter();
            let mut text = results.next()?.content;
            for result in results {
                text.push('\n');
                text.push_str(&result.content);
            }
            Some(text)
        }
        _ => None,
    }
}

fn role_label(role: &Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
        Role::System => "system",
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}… [{} more chars]", s.chars().count() - max)
}

struct Hit {
    score: f64,
    rank: usize,
    session: String,
    created_at: String,
    title: Option<String>,
    index: usize,
    role: &'static str,
    snippet: String,
}

impl RecallTool {
    fn search(
        &self,
        query: &str,
        scope: &str,
        limit: usize,
        include_tools: bool,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        let terms = query_terms(query);
        if terms.is_empty() {
            return ToolOutput::err("[Error] query has no searchable terms");
        }
        let phrase = query.trim().to_lowercase();
        let current = self.current_id();
        let mut hits: Vec<Hit> = Vec::new();
        let mut scanned = 0;
        let candidates = if scope == "current" {
            current
                .as_deref()
                .filter(|id| crate::JsonlStore::valid_id(id))
                .map(|id| self.sessions_dir.join(format!("{id}.jsonl")))
                .into_iter()
                .collect()
        } else {
            session_files(&self.sessions_dir, cancel)
        };
        for (rank, path) in candidates.into_iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let mut best: Vec<(f64, usize, &str, String)> = Vec::with_capacity(MAX_PER_SESSION + 1);
            let accept = |meta: &crate::SessionMeta, labels: &crate::SessionLabels| {
                self.visible(meta)
                    && (scope == "current" || !labels.archived)
                    && (scope != "project"
                        || meta.project.is_none()
                        || meta.project == self.project)
            };
            let Some((meta, _)) = visit_messages(&path, accept, cancel, |index, message| {
                let role = role_label(&message.role);
                let Some(text) = searchable_text(message, include_tools) else {
                    return;
                };
                let lower = text.to_lowercase();
                let Some(score) = score_text(&lower, &terms, &phrase) else {
                    return;
                };
                // 同分时使用原始消息顺序。只有能进入前两名才生成摘要。
                let pos = best.partition_point(|(previous, ..)| *previous >= score);
                if pos < MAX_PER_SESSION {
                    best.insert(pos, (score, index, role, snippet(&text, &lower, &terms)));
                    best.truncate(MAX_PER_SESSION);
                }
            }) else {
                continue;
            };
            scanned += 1;
            for (score, index, role, snippet) in best {
                hits.push(Hit {
                    score,
                    rank,
                    session: meta.id.clone(),
                    created_at: meta.created_at.clone(),
                    title: meta.title.as_deref().map(|t| truncate_chars(t, 60)),
                    index,
                    role,
                    snippet,
                });
            }
        }
        // 相关度优先，同分时更新的会话在前
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.rank.cmp(&b.rank)));
        hits.truncate(limit);
        if hits.is_empty() {
            return ToolOutput::ok(format!(
                "No matches for \"{query}\" (scope: {scope}, {scanned} sessions searched)."
            ));
        }
        let mut out = format!(
            "{} match(es) for \"{query}\" (scope: {scope}, {scanned} sessions searched):\n",
            hits.len()
        );
        for (i, hit) in hits.iter().enumerate() {
            let date = hit.created_at.get(..10).unwrap_or(&hit.created_at);
            let mut label = format!("{date} · {}", hit.session);
            if current.as_deref() == Some(hit.session.as_str()) {
                label.push_str(" (current)");
            }
            if let Some(title) = &hit.title {
                label.push_str(&format!(" · \"{title}\""));
            }
            out.push_str(&format!(
                "{}. [{label}] #{} {}: {}\n",
                i + 1,
                hit.index,
                hit.role,
                hit.snippet
            ));
        }
        out.push_str("Read the surrounding turns with recall {session, around: <#>}.");
        ToolOutput::ok(out)
    }

    fn read(
        &self,
        session: &str,
        start: usize,
        end: usize,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        let id = if session == "current" {
            match self.current_id() {
                Some(id) => id,
                None => return ToolOutput::err("[Error] no current session yet"),
            }
        } else {
            session.to_string()
        };
        if !crate::JsonlStore::valid_id(&id) {
            return ToolOutput::err("[Error] invalid session id");
        }
        let path = self.sessions_dir.join(format!("{id}.jsonl"));
        let mut out = String::new();
        let mut last_before = None;
        let Some((meta, count)) = visit_messages(
            &path,
            |meta, _| self.visible(meta),
            cancel,
            |index, message| {
                if index < start {
                    last_before = Some(message);
                } else if index <= end {
                    last_before = None;
                    render_message(&mut out, index, &message);
                }
            },
        ) else {
            return ToolOutput::err(format!("[Error] session '{id}' not found"));
        };
        if count == 0 {
            return ToolOutput::ok(format!("Session {id} has no messages."));
        }
        let last = count - 1;
        if let Some(message) = last_before {
            render_message(&mut out, last, &message);
        }
        let (start, end) = (start.min(last), end.min(last));
        let title = meta
            .title
            .as_deref()
            .map(|t| format!(" \"{}\"", truncate_chars(t, 60)))
            .unwrap_or_default();
        ToolOutput::ok(format!(
            "Session {id}{title} — messages #{start}..#{end} of {count}:\n{out}"
        ))
    }
}

fn render_message(out: &mut String, index: usize, message: &Message) {
    out.push_str(&format!("\n#{index} {}:", role_label(&message.role)));
    if !message.content.trim().is_empty() {
        out.push_str(&format!(
            " {}",
            truncate_chars(message.content.trim(), READ_MESSAGE_CHARS)
        ));
    }
    for call in message.tool_calls.iter().flatten() {
        out.push_str(&format!(
            "\n  → {}({})",
            call.name,
            truncate_chars(&call.arguments.to_string(), 200)
        ));
    }
    for result in message.tool_results.iter().flatten() {
        out.push_str(&format!(
            "\n  ⎿ {}",
            truncate_chars(result.content.trim(), READ_TOOL_RESULT_CHARS)
        ));
    }
}

#[async_trait]
impl AgentTool for RecallTool {
    fn name(&self) -> &str {
        "recall"
    }

    fn concise_description(&self) -> Option<&str> {
        if self.scoped {
            return Some(self.description());
        }
        Some(
            "Search past conversations by query (default project, limit 8 max 30, tool outputs opt-in). Read session ID or current with around (±3) or start/end (max 40 messages).",
        )
    }

    fn description(&self) -> &str {
        if self.scoped {
            return "Search conversations in this project or read turns from the current session. Use query, or session plus around/start/end.";
        }
        "Search past conversations, or read back raw turns that context compaction summarized away. \
         Search: {query, scope?: project (default) | current | all, limit?}. \
         Read: {session: <id> | \"current\", around: <#>} or {session, start, end} using message \
         numbers from search results."
    }

    fn parameters(&self) -> Value {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Keywords or a phrase to find"},
                "scope": {"type": "string", "enum": ["project", "current", "all"], "description": "Which sessions to search (default project)"},
                "limit": {"type": "integer", "description": "Max results (default 8, max 30)"},
                "include_tool_output": {"type": "boolean", "description": "Also search tool results (default false)"},
                "session": {"type": "string", "description": "Session id to read, or \"current\""},
                "around": {"type": "integer", "description": "Read ±3 messages around this message number"},
                "start": {"type": "integer", "description": "First message number to read"},
                "end": {"type": "integer", "description": "Last message number to read (max 40 messages per call)"}
            }
        });
        if self.scoped {
            schema["properties"]["scope"]["enum"] = serde_json::json!(["project", "current"]);
        }
        schema
    }

    fn parallel(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        if let Some(session) = args["session"].as_str().filter(|s| !s.trim().is_empty()) {
            let (start, end) = match (args["around"].as_u64(), args["start"].as_u64()) {
                (Some(around), _) => (around.saturating_sub(3), around.saturating_add(3)),
                (None, Some(start)) => {
                    let end = args["end"].as_u64().unwrap_or(start.saturating_add(10));
                    (start, end.max(start))
                }
                (None, None) => (0, 10),
            };
            let end = end.min(start.saturating_add(39));
            let me = self.clone();
            let session = session.to_string();
            return Ok(tokio::task::spawn_blocking(move || {
                me.read(&session, start as usize, end as usize, &cancel)
            })
            .await
            .unwrap_or_else(|e| ToolOutput::err(format!("[Error] recall failed: {e}"))));
        }
        let Some(query) = args["query"].as_str().filter(|q| !q.trim().is_empty()) else {
            return Ok(ToolOutput::err(
                "[Error] pass either query (to search) or session (to read turns)",
            ));
        };
        if self.scoped && args["scope"] == "all" {
            return Ok(ToolOutput::policy_denied(
                "Recall is scoped to this project.",
            ));
        }
        let scope = match args["scope"].as_str() {
            Some(s @ ("project" | "current" | "all")) => s.to_string(),
            _ => "project".to_string(),
        };
        let limit = args["limit"].as_u64().unwrap_or(8).clamp(1, 30) as usize;
        let include_tools = args["include_tool_output"].as_bool().unwrap_or(false);
        let me = self.clone();
        let query = query.to_string();
        Ok(tokio::task::spawn_blocking(move || {
            me.search(&query, &scope, limit, include_tools, &cancel)
        })
        .await
        .unwrap_or_else(|e| ToolOutput::err(format!("[Error] recall failed: {e}"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persist::JsonlStore;
    use crate::session::SessionMeta;

    fn write_session(store: &JsonlStore, id: &str, project: Option<&str>, msgs: &[(Role, &str)]) {
        store
            .append(
                id,
                &Record::Started {
                    meta: SessionMeta {
                        id: id.to_string(),
                        parent_id: None,
                        created_at: "2026-10-01T10:00:00+08:00".to_string(),
                        title: Some(format!("title {id}")),
                        project: project.map(str::to_string),
                    },
                },
            )
            .unwrap();
        for (role, text) in msgs {
            let message = match role {
                Role::User => Message::user(*text),
                _ => Message::assistant(*text),
            };
            store.append(id, &Record::Message { message }).unwrap();
        }
    }

    fn tool(dir: &Path, current: Option<&str>) -> RecallTool {
        RecallTool::new(
            dir,
            Some("proj".to_string()),
            Arc::new(RwLock::new(current.map(str::to_string))),
        )
    }

    #[tokio::test]
    async fn current_search_is_independent_of_recent_file_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(
            &store,
            "pinned",
            Some("proj"),
            &[(Role::User, "find exactly this")],
        );
        std::fs::File::options()
            .write(true)
            .open(dir.path().join("pinned.jsonl"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        for n in 0..MAX_SESSION_FILES {
            std::fs::write(dir.path().join(format!("other_{n}.jsonl")), b"{}\n").unwrap();
        }
        let out = tool(dir.path(), Some("pinned"))
            .execute(serde_json::json!({"query":"exactly","scope":"current"}))
            .await
            .unwrap();
        assert!(
            out.content.contains("pinned (current)") && out.content.contains("1 sessions searched"),
            "{}",
            out.content
        );
    }

    #[test]
    fn unicode_case_expansion_keeps_the_match_inside_the_snippet() {
        let text = format!("{}匹配位置", "İ".repeat(300));
        assert!(snippet(&text, &text.to_lowercase(), &["匹配".to_owned()]).contains("匹配位置"));
    }

    #[tokio::test]
    async fn search_skips_foreign_bodies_and_headerless_files_even_on_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(&store, "here", None, &[(Role::User, "old chat")]);
        write_session(
            &store,
            "there",
            Some("other"),
            &[(Role::User, "private data")],
        );
        let row = Record::Message {
            message: Message::user("phantom"),
        };
        std::fs::write(
            dir.path().join("broken.jsonl"),
            serde_json::to_vec(&row).unwrap(),
        )
        .unwrap();
        let tool = tool(dir.path(), None);
        let out = tool
            .execute(serde_json::json!({"query":"phantom"}))
            .await
            .unwrap();
        assert!(
            out.content.starts_with("No matches") && out.content.contains("1 sessions searched"),
            "{}",
            out.content
        );
        assert!(
            tool.execute(serde_json::json!({"session":"broken"}))
                .await
                .unwrap()
                .is_error
        );
    }

    #[tokio::test]
    async fn invalid_message_fields_do_not_shift_recall_indices() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(&store, "bad", Some("proj"), &[(Role::User, "first")]);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("bad.jsonl"))
            .unwrap();
        use std::io::Write;
        file.write_all(
            br#"{"record":"message","message":{"role":"tool","content":"","tool_results":false}}
{"record":"message","message":{"role":"assistant","content":"target"}}
"#,
        )
        .unwrap();
        drop(file);
        let tool = tool(dir.path(), Some("bad"));
        let hit = tool
            .execute(serde_json::json!({"query":"target"}))
            .await
            .unwrap();
        let page = tool
            .execute(serde_json::json!({"session":"bad","start":1,"end":1}))
            .await
            .unwrap();
        assert!(
            hit.content.contains("#1 assistant: target"),
            "{}",
            hit.content
        );
        assert!(page.content.contains("#1 assistant: target"));
        assert_eq!(store.load("bad").unwrap().messages.len(), 2);
    }

    #[tokio::test]
    async fn raw_indices_survive_summary_bad_tail_and_optional_tool_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(&store, "raw", Some("proj"), &[(Role::User, "before")]);
        let result = baiji_ai::ToolResult {
            tool_call_id: "c".into(),
            content: "tool-only-needle".into(),
            status: None,
        };
        for record in [
            Record::Title {
                title: "updated".into(),
            },
            Record::Message {
                message: Message::tool("").with_tool_results(vec![result]),
            },
            Record::Summary {
                content: "ignored".into(),
                kept_messages: Some(0),
            },
            Record::Message {
                message: Message::assistant("after"),
            },
        ] {
            store.append("raw", &record).unwrap();
        }
        use std::io::Write;
        let path = dir.path().join("raw.jsonl");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"message\":\xe4\xb8")
            .unwrap();
        let tool = tool(dir.path(), Some("raw"));
        for (term, tools, expected) in [
            ("tool-only-needle", false, "No matches"),
            ("tool-only-needle", true, "#1 tool"),
            ("after", false, "#2 assistant"),
            ("before", false, "#0 user"),
        ] {
            let result = tool
                .execute(serde_json::json!({"query":term,"include_tool_output":tools}))
                .await
                .unwrap();
            assert!(result.content.contains(expected), "{}", result.content);
        }
        let page = tool
            .execute(serde_json::json!({"session":"current","start":1,"end":2}))
            .await
            .unwrap();
        assert!(page.content.contains("updated") && page.content.contains("#2 assistant: after"));
        assert!(!page.content.contains("before"));
    }

    #[test]
    fn cancelled_scan_and_foreign_project_stop_before_visiting_more_messages() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(
            &store,
            "source",
            Some("proj"),
            &[(Role::User, "one"), (Role::Assistant, "two")],
        );
        let path = dir.path().join("source.jsonl");
        let token = CancellationToken::new();
        assert!(
            visit_messages(
                &path,
                |_, _| false,
                &token,
                |_, _| panic!("foreign message")
            )
            .is_none()
        );
        let mut seen = 0;
        let result = visit_messages(
            &path,
            |_, _| true,
            &token,
            |_, _| {
                seen += 1;
                token.cancel();
            },
        );
        assert!(result.is_none());
        assert_eq!(seen, 1);
    }

    #[test]
    fn test_query_terms_ascii_and_cjk() {
        assert_eq!(
            query_terms("How does the Retry-After header work?"),
            vec!["does", "retry-after", "header", "work"]
        );
        assert_eq!(query_terms("压缩策略"), vec!["压缩", "缩策", "策略"]);
        assert_eq!(query_terms("JSONL 存储 a"), vec!["jsonl", "存储"]);
    }

    #[tokio::test]
    async fn archived_conversations_are_only_recalled_explicitly() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(&store, "sample", Some("proj"), &[(Role::User, "upgrade")]);
        let lib = crate::SessionLibrary::new(dir.path().into(), Some("proj".into()));
        lib.edit("sample", crate::SessionEdit::Rename("custom title".into()))
            .unwrap();
        lib.edit("sample", crate::SessionEdit::Archive(true))
            .unwrap();
        let tool = tool(dir.path(), Some("sample"));
        for scope in ["project", "all", "current"] {
            let out = tool
                .execute(serde_json::json!({"query":"upgrade","scope":scope}))
                .await
                .unwrap();
            assert_eq!(
                out.content.contains("custom title"),
                scope == "current",
                "{}",
                out.content
            );
            assert_eq!(
                out.content.contains("#0 user: upgrade"),
                scope == "current",
                "{}",
                out.content
            );
        }
    }

    #[tokio::test]
    async fn project_scoped_recall_rejects_foreign_ids_and_untagged_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        for (id, owner) in [
            ("active", Some("proj")),
            ("foreign", Some("elsewhere")),
            ("legacy", None),
        ] {
            write_session(&store, id, owner, &[(Role::User, "special evidence")]);
        }
        let local = tool(dir.path(), Some("active")).project_scoped();
        for id in ["foreign", "legacy"] {
            let out = local
                .execute(serde_json::json!({"session":id}))
                .await
                .unwrap();
            assert!(out.is_error && !out.content.contains("evidence"));
        }
        let out = local
            .execute(serde_json::json!({"query":"evidence"}))
            .await
            .unwrap();
        assert!(
            out.content.contains("active")
                && !out.content.contains("legacy")
                && !out.content.contains("foreign")
        );
        let all = local
            .execute(serde_json::json!({"scope":"all","query":"evidence"}))
            .await
            .unwrap();
        assert!(all.is_error && !all.content.contains("evidence"));
        let old = tool(dir.path(), Some("legacy")).project_scoped();
        let current = old
            .execute(serde_json::json!({"session":"current"}))
            .await
            .unwrap();
        assert!(current.content.contains("evidence"));
    }

    #[tokio::test]
    async fn test_search_scopes_rank_and_snippets() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        write_session(
            &store,
            "s_old",
            Some("proj"),
            &[
                (
                    Role::User,
                    "we decided to use exponential backoff for retries",
                ),
                (
                    Role::Assistant,
                    "Yes: retry with exponential backoff, capped at 30s.",
                ),
            ],
        );
        write_session(
            &store,
            "s_other",
            Some("elsewhere"),
            &[(Role::User, "exponential backoff in another project")],
        );
        write_session(
            &store,
            "s_now",
            Some("proj"),
            &[(Role::User, "unrelated chat")],
        );
        let tool = tool(dir.path(), Some("s_now"));
        let out = tool
            .execute(serde_json::json!({"query": "exponential backoff"}))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("s_old"), "{}", out.content);
        assert!(
            !out.content.contains("s_other"),
            "project scope: {}",
            out.content
        );
        assert!(out.content.contains("#0 user"), "{}", out.content);

        let out = tool
            .execute(serde_json::json!({"query": "exponential backoff", "scope": "all"}))
            .await
            .unwrap();
        assert!(out.content.contains("s_other"), "{}", out.content);

        let out = tool
            .execute(serde_json::json!({"query": "kubernetes"}))
            .await
            .unwrap();
        assert!(out.content.starts_with("No matches"), "{}", out.content);
    }

    #[tokio::test]
    async fn test_read_current_session_turns() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let msgs: Vec<(Role, String)> = (0..10)
            .map(|i| {
                (
                    if i % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    format!("message {i}"),
                )
            })
            .collect();
        let refs: Vec<(Role, &str)> = msgs.iter().map(|(r, t)| (*r, t.as_str())).collect();
        write_session(&store, "s_now", Some("proj"), &refs);
        let tool = tool(dir.path(), Some("s_now"));

        assert!(
            tool.read("../s_now", 0, 1, &CancellationToken::new())
                .is_error
        );
        let last = tool
            .execute(serde_json::json!({"session":"current","around":u64::MAX}))
            .await
            .unwrap();
        assert!(last.content.contains("#9 assistant: message 9"));

        let out = tool
            .execute(serde_json::json!({"session": "current", "around": 5}))
            .await
            .unwrap();
        assert!(
            out.content.contains("#2 user: message 2"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("#8 user: message 8"),
            "{}",
            out.content
        );
        assert!(!out.content.contains("#9"), "{}", out.content);

        let out = tool
            .execute(serde_json::json!({"session": "s_now", "start": 8, "end": 50}))
            .await
            .unwrap();
        assert!(
            out.content.contains("#9 assistant: message 9"),
            "{}",
            out.content
        );

        let out = tool
            .execute(serde_json::json!({"session": "../../etc/passwd"}))
            .await
            .unwrap();
        assert!(out.is_error);
    }

    #[tokio::test]
    async fn test_requires_query_or_session() {
        let dir = tempfile::tempdir().unwrap();
        let out = tool(dir.path(), None)
            .execute(serde_json::json!({}))
            .await
            .unwrap();
        assert!(out.is_error);
    }
}
