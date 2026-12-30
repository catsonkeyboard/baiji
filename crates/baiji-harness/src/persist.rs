//! JSONL 持久化
//!
//! 每个会话一个文件（`<id>.jsonl`），记录逐条追加：
//! - `Started`：会话元信息（首条）
//! - `Message`：对话消息（含工具调用/结果）
//! - `Summary`：上下文压缩标记
//! - `Task`：工作流、任务状态与验证摘要，独立于模型消息和压缩记录
//! - `Todo`：任务清单快照（每次变更后追加，重放取最后一条）
//!
//! 重放语义：`Message` 按序回放；`Summary` 把此前的消息折叠为
//! `[摘要 System 消息] + 最近 kept_messages 条`，与压缩发生时内存中的状态一致
//! （文件仍保留全部原文供审计；恢复会话不会把已压缩的历史重新加载回来）。

use crate::session::{Session, SessionMeta};
use crate::todo::TodoItem;
use anyhow::{Context, Result};
use baiji_ai::Message;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// 一条持久化记录
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum Record {
    Started {
        meta: SessionMeta,
    },
    /// 会话标题（首条用户消息确定后追加；文件只追加，无法回填 Started）
    Title {
        title: String,
    },
    Message {
        message: Message,
    },
    Summary {
        content: String,
        /// 压缩后保留的最近消息条数（都已写在本记录之前）。
        /// 重放时据此丢弃更早的消息；旧文件无此字段（None）= 旧语义，原文全部保留
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_messages: Option<usize>,
    },
    /// 任务清单快照（todo 工具每次变更后由 harness 追加；重放取最后一条）
    Todo {
        items: Vec<TodoItem>,
    },
    /// Last complete workflow snapshot wins, independently of message compaction.
    Task {
        state: Box<crate::Workflow>,
    },
    /// 一次运行结束时的上下文节省台账（Context IR 摘要）。
    /// token 字段带 serde default：旧记录缺失时按 0 解析（回放时本就被忽略）
    Ledger {
        tool_calls: u32,
        original_bytes: u64,
        delivered_bytes: u64,
        #[serde(default)]
        original_tokens: u64,
        #[serde(default)]
        delivered_tokens: u64,
    },
}

#[derive(Debug)]
pub enum SessionConflict {
    Busy,
    Changed,
}

impl std::fmt::Display for SessionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "session is busy",
            Self::Changed => "session changed in another client; resume it before continuing",
        })
    }
}

impl std::error::Error for SessionConflict {}

/// Explicitly unlock before closing. Concurrent process creation may briefly
/// retain a duplicate descriptor, delaying an implicit unlock on last close.
#[derive(Debug)]
pub(crate) struct SessionLock(std::fs::File);

impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// JSONL 存储目录
#[derive(Debug, Clone)]
pub struct JsonlStore {
    pub(crate) dir: PathBuf,
}

impl JsonlStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).ok();
        Self { dir }
    }

    pub(crate) fn valid_id(id: &str) -> bool {
        !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    }

    /// 会话标识也是并发控制的键，不能通过删除字符把不同输入映射到同一文件。
    pub(crate) fn file_path(&self, session_id: &str) -> Result<PathBuf> {
        anyhow::ensure!(Self::valid_id(session_id), "invalid session id");
        Ok(self.dir.join(format!("{session_id}.jsonl")))
    }

    pub fn exists(&self, session_id: &str) -> bool {
        self.file_path(session_id).is_ok_and(|path| path.is_file())
    }

    pub(crate) fn metadata(&self, id: &str) -> Result<SessionMeta> {
        read_meta(&self.file_path(id)?).context("invalid session metadata")
    }

    /// 装配前先核对归属，避免为了不匹配的会话去查询模型或启动 MCP。
    pub fn check_project(&self, id: &str, project: &str) -> Result<()> {
        self.metadata(id)?.check_project(Some(project))
    }

    /// 会话只追加，文件长度标识当前内存已经重放到的位置。
    pub(crate) fn revision(&self, id: &str) -> Result<u64> {
        Ok(std::fs::metadata(self.file_path(id)?)?.len())
    }

    /// 持有到整次写入操作结束。Unix 的文件锁是协作式的，Windows 使用独立锁文件，
    /// 避免排他锁阻止持有者自行打开日志追加记录。锁随文件句柄关闭自动释放。
    pub(crate) fn lock(&self, id: &str, expected: Option<u64>) -> Result<SessionLock> {
        let path = self.file_path(id)?;
        #[cfg(windows)]
        let path = path.with_extension("lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(cfg!(windows))
            .truncate(false)
            .open(path)
            .with_context(|| format!("open session file for '{id}'"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(SessionConflict::Busy),
            Err(std::fs::TryLockError::Error(err)) => return Err(err).context("lock session file"),
        }
        let guard = SessionLock(file);
        if let Some(expected) = expected {
            anyhow::ensure!(self.revision(id)? == expected, SessionConflict::Changed);
        }
        Ok(guard)
    }

    /// An offline summary can inspect a live log. A running marker alone
    /// does not distinguish an active process from a previous crash.
    pub(crate) fn has_writer(&self, id: &str) -> Result<bool> {
        let path = self.file_path(id)?;
        #[cfg(windows)]
        let path = path.with_extension("lock");
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match file.try_lock_shared() {
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
            Ok(()) => {
                file.unlock()?;
                Ok(false)
            }
        }
    }

    pub(crate) fn resume(&self, id: &str) -> Result<(Session, u64, crate::Workflow)> {
        let _lock = self.lock(id, None)?;
        let (session, task) = self.replay(id)?;
        Ok((session, self.revision(id)?, task))
    }

    /// 准备期间取消仍须向客户端返回可恢复的会话。只建立元信息，不追加提示词。
    pub fn empty_session(&self, project: String) -> Result<String> {
        let mut session = Session::new(None);
        session.meta.project = Some(project);
        self.create_session(&session)?;
        Ok(session.meta.id)
    }

    /// 新会话与分叉必须独占创建。写入一个完整快照后再让调用方切换当前会话。
    pub(crate) fn create_session(&self, session: &Session) -> Result<u64> {
        let id = &session.meta.id;
        let file = std::fs::File::create_new(self.file_path(id)?)?;
        let _lock = self.lock(id, None)?;
        let mut writer = std::io::BufWriter::new(file);
        let mut write_record = |record: Record| -> Result<()> {
            serde_json::to_writer(&mut writer, &record)?;
            writer.write_all(b"\n")?;
            Ok(())
        };
        write_record(Record::Started {
            meta: session.meta.clone(),
        })?;
        for message in &session.messages {
            write_record(Record::Message {
                message: message.clone(),
            })?;
        }
        if !session.todos.is_empty() {
            write_record(Record::Todo {
                items: session.todos.clone(),
            })?;
        }
        writer.flush()?;
        writer.get_ref().sync_data()?;
        self.revision(id)
    }

    /// 追加一条记录（同步小写入，O(1)）。
    ///
    /// 整行（含换行）一次 `write_all` 写出并 fsync，尽量避免崩溃留下半行；
    /// 若文件尾部已是半行（上次崩溃所致），先补换行，避免新记录粘在坏行上。
    pub fn append(&self, session_id: &str, record: &Record) -> Result<()> {
        let path = self.file_path(session_id)?;
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?;
        let _lock = self.lock(session_id, None)?;
        self.append_locked(session_id, record)
    }

    /// 一次运行内由调用方持有会话锁，避免重复锁定同一日志。
    pub(crate) fn append_locked(&self, session_id: &str, record: &Record) -> Result<()> {
        self.append_batch(session_id, std::slice::from_ref(record))
    }

    /// 一批相关记录仍逐行编码，一次写入和同步。原有 JSONL 读取器可直接回放。
    pub(crate) fn append_batch(&self, session_id: &str, records: &[Record]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut lines = Vec::new();
        for record in records {
            serde_json::to_writer(&mut lines, record).context("serialize record")?;
            lines.push(b'\n');
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(self.file_path(session_id)?)
            .with_context(|| format!("open session file for '{}'", session_id))?;
        if !ends_with_newline(&mut file)? {
            lines.insert(0, b'\n');
        }
        append_verified(&mut file, &lines, |file, bytes| {
            file.write_all(bytes)?;
            file.sync_data()
        })
    }

    /// 加载会话：重放记录
    pub fn load(&self, session_id: &str) -> Result<Session> {
        self.replay(session_id).map(|(session, _)| session)
    }

    fn replay(&self, session_id: &str) -> Result<(Session, crate::Workflow)> {
        let mut task = crate::Workflow::default();
        let path = self.file_path(session_id)?;
        if !path.exists() {
            anyhow::bail!("session '{}' not found at {}", session_id, path.display());
        }

        let mut session: Option<Session> = None;
        let mut messages: Vec<Message> = Vec::new();
        for record in records(&path)? {
            match record? {
                Record::Started { meta } => {
                    if session.is_none() {
                        session = Some(Session {
                            meta,
                            messages: Vec::new(),
                            todos: Vec::new(),
                        });
                    }
                }
                Record::Title { title } => {
                    if let Some(session) = session.as_mut() {
                        session.meta.title = Some(title);
                    }
                }
                Record::Message { message } => messages.push(message),
                Record::Summary {
                    content,
                    kept_messages,
                } => {
                    let summary = Message::system(format!("[Conversation Summary]\n{content}"));
                    match kept_messages {
                        Some(kept) => {
                            let tail = messages.split_off(messages.len().saturating_sub(kept));
                            messages = vec![summary];
                            messages.extend(tail);
                        }
                        // 旧文件：无法得知保留了多少，维持旧行为
                        None => messages.push(summary),
                    }
                }
                // 任务清单：快照语义，最后一条生效
                Record::Todo { items } => {
                    if let Some(session) = session.as_mut() {
                        session.todos = items;
                    }
                }
                // 台账只作审计，不进入对话历史
                Record::Task { state } => task = *state,
                Record::Ledger { .. } => {}
            }
        }

        let mut session = session.context("session file missing Started record")?;
        anyhow::ensure!(
            session.meta.id == session_id,
            "session id does not match its record"
        );
        reconcile_tool_history(&mut messages);
        session.messages = messages;
        session.derive_title();
        // 辅助文件损坏不应阻止用户按 ID 恢复原始对话，也不应被自动修复覆盖。
        match crate::SessionLabels::read(&path) {
            Ok(labels) => labels.apply(&mut session.meta),
            Err(error) => tracing::warn!(%error, "ignoring unreadable session labels on resume"),
        }
        Ok((session, task))
    }

    /// 列出全部会话元信息（按文件名排序）
    pub fn list(&self) -> Result<Vec<SessionMeta>> {
        Self::list_in(&self.dir)
    }

    /// 仅枚举已有日志，不创建存储目录。只有目录不存在时才将其视为空列表。
    pub fn list_in(dir: &std::path::Path) -> Result<Vec<SessionMeta>> {
        Ok(Self::catalog_in(dir, &CancellationToken::new())?.sessions)
    }

    pub(crate) fn catalog_in(
        dir: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<crate::SessionCatalog> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Default::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("读取会话目录 {}", dir.display()));
            }
        };
        let mut catalog = crate::SessionCatalog::default();
        let mut files = Vec::new();
        let mut labeled = std::collections::HashSet::new();
        for entry in entries {
            anyhow::ensure!(!cancel.is_cancelled(), "search cancelled");
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "jsonl") && entry.file_type()?.is_file() {
                files.push(path);
            } else if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".meta.json"))
            {
                labeled.insert(id.to_owned());
            }
        }
        files.sort();

        for file in files {
            anyhow::ensure!(!cancel.is_cancelled(), "search cancelled");
            if let Some(mut meta) = read_meta(&file) {
                if labeled.contains(&meta.id) {
                    // 无法确定归档状态时，排除这一条，避免误选或影响其它会话。
                    let labels = match crate::SessionLabels::read(&file) {
                        Ok(labels) => labels,
                        Err(error) => {
                            tracing::warn!(%error, "skipping session with unreadable labels");
                            continue;
                        }
                    };
                    labels.apply(&mut meta);
                    catalog.labels.insert(meta.id.clone(), labels);
                }
                catalog.sessions.push(meta);
            }
        }
        Ok(catalog)
    }
}

/// 崩溃或跳过损坏的行后，按每批调用的 ID 核对紧随其后的结果。
/// 仅调整回放视图，保留原始日志和消息条数，避免后续 Summary 的计数偏移。
fn reconcile_tool_history(mut messages: &mut [Message]) {
    use baiji_ai::Role;
    use std::collections::HashMap;

    while let Some((message, tail)) = messages.split_first_mut() {
        messages = tail;
        if message.role == Role::Tool {
            // 没有对应调用。各协议只会发送实际存在的 tool_results。
            message.tool_results = None;
            continue;
        }
        let Some(calls) = message
            .tool_calls
            .as_mut()
            .filter(|_| message.role == Role::Assistant)
        else {
            continue;
        };
        let count = messages.iter().take_while(|m| m.role == Role::Tool).count();
        let (rows, rest) = messages.split_at_mut(count);
        messages = rest;
        // 最常见的单次调用不分配索引。
        if let ([call], [row]) = (calls.as_slice(), &*rows)
            && let Some([result]) = row.tool_results.as_deref()
            && !call.id.is_empty()
            && call.id == result.tool_call_id
        {
            continue;
        }
        let mut counts = HashMap::<String, (usize, usize)>::new();
        for call in calls.iter() {
            counts.entry(call.id.clone()).or_default().0 += 1;
        }
        for result in rows.iter().flat_map(|m| m.tool_results.iter().flatten()) {
            if let Some(pair) = counts.get_mut(&result.tool_call_id) {
                pair.1 += 1;
            }
        }
        let paired = |id: &str| !id.is_empty() && counts.get(id) == Some(&(1, 1));
        for row in rows {
            if let Some(results) = &mut row.tool_results {
                results.retain(|r| paired(&r.tool_call_id));
                if results.is_empty() {
                    row.tool_results = None;
                }
            }
        }
        let mut missing = Vec::new();
        calls.retain(|call| {
            if paired(&call.id) {
                true
            } else {
                missing.push(call.name.clone());
                false
            }
        });
        if calls.is_empty() {
            message.tool_calls = None;
        }
        if !missing.is_empty() {
            message.reasoning = None;
            if !message.content.is_empty() {
                message.content.push('\n');
            }
            message.content.push_str(&format!(
                "[Interrupted] No unambiguous results for {}. Execution status unknown. Verify any side effects before retrying.",
                missing.join(", ")
            ));
        }
    }
}

/// 常见消息直接解码，避免内部标签枚举先分配整条 JSON 树。检索和回放
/// 必须使用同一份 Message 校验规则，否则损坏的工具记录会让消息编号错位。
fn decode_record(line: &str) -> serde_json::Result<Record> {
    #[derive(Deserialize)]
    enum MessageTag {
        #[serde(rename = "message")]
        Message,
    }
    #[derive(Deserialize)]
    struct MessageRow {
        #[serde(rename = "record")]
        _tag: MessageTag,
        message: Message,
    }
    if let Ok(row) = serde_json::from_str::<MessageRow>(line) {
        return Ok(Record::Message {
            message: row.message,
        });
    }
    serde_json::from_str(line)
}

/// 恢复和 recall 共用逐条重放逻辑。以打开时的长度为界，避免追赶正在追加的日志。
/// 复用行缓冲区，坏行跳过，真正的 I/O 错误仍由调用方处理。
pub(crate) fn records(
    path: &std::path::Path,
) -> std::io::Result<impl Iterator<Item = std::io::Result<Record>> + '_> {
    use std::io::{BufRead, BufReader, Read};
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(len));
    let mut bytes = Vec::new();
    let mut line_no = 0usize;
    Ok(std::iter::from_fn(move || {
        loop {
            bytes.clear();
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) => return None,
                Ok(_) => line_no += 1,
                Err(e) => return Some(Err(e)),
            }
            let repaired;
            let line = match std::str::from_utf8(&bytes) {
                Ok(line) => line,
                Err(_) => {
                    repaired = String::from_utf8_lossy(&bytes);
                    &repaired
                }
            };
            if line.trim_start().is_empty() {
                continue;
            }
            match decode_record(line) {
                Ok(record) => return Some(Ok(record)),
                Err(error) => tracing::warn!(
                    "skipping corrupt record at {}:{line_no}: {error}",
                    path.display()
                ),
            }
        }
    }))
}

/// 持有会话写锁期间，批次由起始偏移和完整序列化字节标识。首次写入或同步失败时，
/// 核对新增的字节，只补尚未写出的后缀。完整写出后只重试同步，绝不重复追加整批。
fn append_verified(
    file: &mut std::fs::File,
    batch: &[u8],
    mut write_and_sync: impl FnMut(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let start = file.metadata()?.len();
    let Err(first) = write_and_sync(file, batch) else {
        return Ok(());
    };
    let end = file.metadata()?.len();
    anyhow::ensure!(
        end >= start && end - start <= batch.len() as u64,
        "session log length changed during append: {first}"
    );
    let mut prefix = vec![0; (end - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut prefix)?;
    anyhow::ensure!(
        batch.starts_with(&prefix),
        "session log prefix changed during append: {first}"
    );
    write_and_sync(file, &batch[prefix.len()..])
        .with_context(|| format!("session append retry failed after {first}"))?;
    Ok(())
}

/// 文件为空或以换行结尾时返回 true
fn ends_with_newline(file: &mut std::fs::File) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    if file.metadata()?.len() == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] == b'\n')
}

/// 列表用的轻量读取：只看文件头部几行（Started → 首条 user 消息 → Title），
/// 不加载整个会话。旧文件没有 Title 记录时，用首条 user 消息现场推导。
fn read_meta(path: &std::path::Path) -> Option<SessionMeta> {
    use std::io::BufRead;
    const HEAD_LINES: usize = 8;
    let file = std::fs::File::open(path).ok()?;
    let mut meta: Option<SessionMeta> = None;
    let mut first_user: Option<String> = None;

    // Mode changes can precede the first prompt. Do not spend the
    // message header budget on the state records written by this version.
    for line in std::io::BufReader::new(file)
        .lines()
        .take(64)
        .filter(|line| {
            !line
                .as_ref()
                .is_ok_and(|s| s.starts_with(r#"{"record":"task","#))
        })
        .take(HEAD_LINES)
    {
        let Ok(line) = line else { break };
        match serde_json::from_str::<Record>(&line) {
            Ok(Record::Started { meta: started }) if meta.is_none() => meta = Some(started),
            Ok(Record::Title { title }) => {
                meta.as_mut()?.title = Some(title);
                break;
            }
            Ok(Record::Message { message })
                if first_user.is_none() && message.role == baiji_ai::Role::User =>
            {
                first_user = Some(message.content);
            }
            _ => {}
        }
    }

    let mut meta = meta?;
    if !JsonlStore::valid_id(&meta.id) || path.file_stem()?.to_str()? != meta.id {
        return None;
    }
    if meta.title.is_none() {
        meta.title = first_user.map(|content| crate::session::title_from(&content));
    }
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_ai::Role;

    #[test]
    fn streaming_records_are_a_snapshot_and_support_legacy_field_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.jsonl");
        let legacy = r#"{"message":{"role":"user","content":"old"},"record":"message"}"#;
        std::fs::write(&path, format!("{legacy}\n")).unwrap();
        let mut snapshot = records(&path).unwrap();
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap(),
            "{legacy}"
        )
        .unwrap();
        assert!(
            matches!(snapshot.next().unwrap().unwrap(), Record::Message { message } if message.content=="old")
        );
        assert!(snapshot.next().is_none());
        assert_eq!(records(&path).unwrap().count(), 2);
    }

    #[test]
    fn append_retry_only_writes_the_verified_missing_suffix() {
        use std::io::{Read, Seek};
        let batch = b"first\nsecond\ntodo\n";
        for written in [0, 2, 6, 11, batch.len()] {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(b"header\n").unwrap();
            let mut attempts = 0;
            append_verified(&mut file, batch, |file, suffix| {
                attempts += 1;
                if attempts == 1 {
                    file.write_all(&suffix[..written])?;
                    return Err(std::io::Error::other("injected write/sync failure"));
                }
                assert_eq!(suffix, &batch[written..]);
                file.write_all(suffix)?;
                file.sync_data()
            })
            .unwrap();
            assert_eq!(attempts, 2);
            file.rewind().unwrap();
            let mut bytes = vec![];
            file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"header\nfirst\nsecond\ntodo\n");
        }
    }

    #[test]
    fn append_retry_rejects_unknown_bytes_and_never_duplicates_on_repeated_sync_error() {
        for first in [b"wrong\n", b"right\n"] {
            let mut file = tempfile::tempfile().unwrap();
            let mut attempts = 0;
            let result = append_verified(&mut file, b"right\n", |file, suffix| {
                attempts += 1;
                if attempts == 1 {
                    file.write_all(first)?;
                } else {
                    assert!(suffix.is_empty());
                }
                Err(std::io::Error::other("injected failure"))
            });
            assert!(result.is_err());
            assert_eq!(attempts, if first == b"right\n" { 2 } else { 1 });
            assert_eq!(file.metadata().unwrap().len(), 6);
        }
    }

    #[test]
    fn test_exists_reports_written_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = crate::session::Session::new(None);
        store
            .append(
                &session.meta.id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        assert!(store.exists(&session.meta.id));
        assert!(!store.exists("nope_1"));
        assert!(!store.exists("../etc/passwd"));
    }

    #[test]
    fn review_session_ids_are_not_normalized_to_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = Session::new(None);
        let id = &session.meta.id;
        let record = Record::Started {
            meta: session.meta.clone(),
        };
        store.append(id, &record).unwrap();
        for alias in [
            format!("../{id}"),
            format!("{id}."),
            format!("{id}/"),
            String::new(),
        ] {
            assert!(!store.exists(&alias));
            assert!(store.load(&alias).is_err());
            assert!(store.append(&alias, &record).is_err());
        }
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn releasing_the_writer_does_not_wait_for_duplicated_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let id = store.empty_session("project".into()).unwrap();
        let guard = store.lock(&id, None).unwrap();
        let duplicate = guard.0.try_clone().unwrap();
        assert!(store.has_writer(&id).unwrap());
        drop(guard);
        let next = store.lock(&id, None).unwrap();
        drop(duplicate);
        assert!(store.has_writer(&id).unwrap());
        drop(next);
        assert!(!store.has_writer(&id).unwrap());
    }

    #[test]
    fn session_writer_lock_crosses_processes() {
        const CHILD_DIR: &str = "BAIJI_TEST_LOCK_CHILD_DIR";
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let store = JsonlStore::new(dir);
            let error = store.lock("session", None).unwrap_err();
            assert_eq!(error.to_string(), "session is busy");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let mut session = Session::new(None);
        session.meta.id = "session".into();
        let revision = store.create_session(&session).unwrap();
        let lock = store.lock("session", Some(revision)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "persist::tests::session_writer_lock_crosses_processes",
            ])
            .env(CHILD_DIR, dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        assert!(
            store
                .append(
                    "session",
                    &Record::Title {
                        title: "conflict".into()
                    }
                )
                .is_err()
        );
        drop(lock);
        assert!(store.lock("session", Some(revision)).is_ok());
    }

    #[test]
    fn test_append_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());

        let mut session = Session::new(None);
        session.messages.push(Message::user("hello"));
        session.messages.push(Message::assistant("hi there"));

        store
            .append(
                &session.meta.id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        for message in &session.messages {
            store
                .append(
                    &session.meta.id,
                    &Record::Message {
                        message: message.clone(),
                    },
                )
                .unwrap();
        }

        let loaded = store.load(&session.meta.id).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].content, "hello");
        assert_eq!(loaded.messages[1].content, "hi there");
        assert_eq!(loaded.meta.id, session.meta.id);
    }

    #[test]
    fn test_summary_record_becomes_system_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = Session::new(None);

        store
            .append(
                &session.meta.id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        store
            .append(
                &session.meta.id,
                &Record::Message {
                    message: Message::user("q1"),
                },
            )
            .unwrap();
        store
            .append(
                &session.meta.id,
                &Record::Summary {
                    content: "early turns condensed".into(),
                    kept_messages: None,
                },
            )
            .unwrap();

        let loaded = store.load(&session.meta.id).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[1].role, Role::System);
        assert!(
            loaded.messages[1]
                .content
                .contains("[Conversation Summary]")
        );
    }

    #[test]
    fn test_summary_with_kept_count_replays_compacted_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = Session::new(None);
        let id = &session.meta.id;

        store
            .append(
                id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        for text in ["q1", "a1", "q2", "a2", "q3"] {
            store
                .append(
                    id,
                    &Record::Message {
                        message: Message::user(text),
                    },
                )
                .unwrap();
        }
        store
            .append(
                id,
                &Record::Summary {
                    content: "q1/q2 condensed".into(),
                    kept_messages: Some(1),
                },
            )
            .unwrap();
        store
            .append(
                id,
                &Record::Message {
                    message: Message::assistant("a3"),
                },
            )
            .unwrap();

        let loaded = store.load(id).unwrap();
        let contents: Vec<&str> = loaded.messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec!["[Conversation Summary]\nq1/q2 condensed", "q3", "a3"],
            "resume must not reload history that was already compacted"
        );
    }

    #[test]
    fn partial_tool_batch_keeps_only_unambiguous_pairs_on_replay() {
        use baiji_ai::{ToolCall, ToolResult, ToolStatus};
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let mut session = Session::new(None);
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: format!("tool_{id}"),
            arguments: serde_json::json!({}),
        };
        let result = |id: &str| ToolResult {
            tool_call_id: id.into(),
            content: format!("result_{id}"),
            status: Some(ToolStatus::Success),
        };
        session.messages = vec![
            Message::user("start"),
            Message::assistant("working").with_tool_calls(vec![
                call("lost"),
                call("ok"),
                call("duplicate"),
                call("later"),
            ]),
            Message::tool("").with_tool_results(vec![
                result("ok"),
                result("unknown"),
                result("duplicate"),
                result("duplicate"),
            ]),
            Message::tool("").with_tool_results(vec![result("later")]),
            Message::user("next"),
            Message::tool("").with_tool_results(vec![result("orphan")]),
        ];
        let id = &session.meta.id;
        store.create_session(&session).unwrap();
        let path = store.file_path(id).unwrap();
        let original = std::fs::read(&path).unwrap();
        let messages = store.load(id).unwrap().messages;
        assert_eq!(messages.len(), session.messages.len());
        let calls = messages[1].tool_calls.as_ref().unwrap();
        assert_eq!(
            calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["ok", "later"]
        );
        assert!(messages[1].content.starts_with("working"));
        assert!(messages[1].content.contains("tool_lost"));
        assert!(messages[1].content.contains("Execution status unknown"));
        for (message, id) in [(&messages[2], "ok"), (&messages[3], "later")] {
            let [item] = message.tool_results.as_deref().unwrap() else {
                panic!("expected one matching result");
            };
            assert_eq!(item.tool_call_id, id);
            assert_eq!(item.content, format!("result_{id}"));
            assert_eq!(item.status, Some(ToolStatus::Success));
        }
        assert!(messages[5].tool_results.is_none());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn incomplete_tool_batch_is_safe_to_resume_without_rewriting_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let mut session = Session::new(None);
        let mut assistant = Message::assistant("processing");
        assistant.tool_calls = Some(vec![baiji_ai::ToolCall {
            id: "c1".into(),
            name: "write".into(),
            arguments: serde_json::json!({}),
        }]);
        session.messages = vec![Message::user("start"), assistant];
        store.create_session(&session).unwrap();
        let id = &session.meta.id;
        let path = store.file_path(id).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(br#"{"record":"message","message":{"role":"tool""#)
            .unwrap();
        drop(file);
        let before = std::fs::read(&path).unwrap();
        let resumed = store.load(id).unwrap();
        assert_eq!(resumed.messages.len(), 2);
        assert!(resumed.messages[1].tool_calls.is_none());
        assert!(
            resumed.messages[1]
                .content
                .contains("Execution status unknown")
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        store
            .append(
                id,
                &Record::Message {
                    message: Message::user("verify"),
                },
            )
            .unwrap();
        let again = store.load(id).unwrap();
        assert!(again.messages[1].tool_calls.is_none());
        assert_eq!(again.messages[2].content, "verify");
    }

    #[test]
    fn test_truncated_tail_line_is_skipped_and_recoverable() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = Session::new(None);
        let id = &session.meta.id;

        store
            .append(
                id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        store
            .append(
                id,
                &Record::Message {
                    message: Message::user("你好"),
                },
            )
            .unwrap();

        // 模拟崩溃：半行 JSON，且截断在多字节字符中间，无换行
        let mut partial =
            br#"{"record":"message","message":{"role":"assistant","content":""#.to_vec();
        partial.extend_from_slice(&"好".as_bytes()[..2]);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(store.file_path(id).unwrap())
            .unwrap();
        file.write_all(&partial).unwrap();
        drop(file);

        let loaded = store.load(id).unwrap();
        assert_eq!(loaded.messages.len(), 1);

        // 之后的追加不会粘在坏行上
        store
            .append(
                id,
                &Record::Message {
                    message: Message::assistant("hi"),
                },
            )
            .unwrap();
        let loaded = store.load(id).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[1].content, "hi");
    }

    #[test]
    fn test_list_reads_title_record_and_derives_for_legacy_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());

        let titled = Session::new(None);
        store
            .append(
                &titled.meta.id,
                &Record::Started {
                    meta: titled.meta.clone(),
                },
            )
            .unwrap();
        store
            .append(
                &titled.meta.id,
                &Record::Message {
                    message: Message::user("hello"),
                },
            )
            .unwrap();
        store
            .append(
                &titled.meta.id,
                &Record::Title {
                    title: "Saved title".into(),
                },
            )
            .unwrap();

        // 旧文件：没有 Title 记录
        let legacy = Session::new(None);
        store
            .append(
                &legacy.meta.id,
                &Record::Started {
                    meta: legacy.meta.clone(),
                },
            )
            .unwrap();
        store
            .append(
                &legacy.meta.id,
                &Record::Message {
                    message: Message::user("旧会话的问题"),
                },
            )
            .unwrap();

        let metas = store.list().unwrap();
        let title_of = |id: &str| {
            metas
                .iter()
                .find(|m| m.id == id)
                .unwrap()
                .title
                .clone()
                .unwrap()
        };
        assert_eq!(title_of(&titled.meta.id), "Saved title");
        assert_eq!(title_of(&legacy.meta.id), "旧会话的问题");
        assert_eq!(
            store.load(&titled.meta.id).unwrap().meta.title.as_deref(),
            Some("Saved title")
        );
    }

    #[test]
    fn test_project_roundtrips_and_legacy_defaults_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());

        // 新会话:Started 携带 project
        let mut meta = Session::new(None).meta;
        meta.project = Some("myproj-ab12cd34".into());
        store
            .append(&meta.id, &Record::Started { meta: meta.clone() })
            .unwrap();
        let loaded = store.load(&meta.id).unwrap();
        assert_eq!(loaded.meta.project.as_deref(), Some("myproj-ab12cd34"));

        // 旧文件:Started 无 project 字段 → None
        let legacy = Session::new(None);
        let raw = serde_json::json!({
            "record": "started",
            "meta": {
                "id": legacy.meta.id,
                "created_at": "2026-01-01T00:00:00+00:00"
            }
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(store.file_path(&legacy.meta.id).unwrap())
            .unwrap();
        use std::io::Write as _;
        writeln!(file, "{raw}").unwrap();
        drop(file);
        let loaded = store.load(&legacy.meta.id).unwrap();
        assert_eq!(loaded.meta.project, None);
    }

    #[test]
    fn test_todo_record_last_wins() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let session = Session::new(None);
        let id = &session.meta.id;
        store
            .append(
                id,
                &Record::Started {
                    meta: session.meta.clone(),
                },
            )
            .unwrap();
        let item = |n: usize| crate::todo::TodoItem {
            parent_id: None,
            id: n,
            content: format!("task {n}"),
            status: crate::todo::TodoStatus::Pending,
            note: None,
        };
        // 两条快照：重放取最后一条
        store
            .append(
                id,
                &Record::Todo {
                    items: vec![item(1), item(2)],
                },
            )
            .unwrap();
        store
            .append(
                id,
                &Record::Todo {
                    items: vec![item(3)],
                },
            )
            .unwrap();

        let loaded = store.load(id).unwrap();
        assert_eq!(loaded.todos.len(), 1);
        assert_eq!(loaded.todos[0].content, "task 3");
    }

    #[test]
    fn test_list_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());

        for _ in 0..3 {
            let session = Session::new(None);
            store
                .append(
                    &session.meta.id,
                    &Record::Started {
                        meta: session.meta.clone(),
                    },
                )
                .unwrap();
        }
        assert_eq!(store.list().unwrap().len(), 3);

        // 不存在的会话
        assert!(store.load("nope").is_err());
    }
}
