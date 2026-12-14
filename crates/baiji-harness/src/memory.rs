//! 跨会话项目记忆（知识时间窗）
//!
//! 每个项目（按工作目录哈希）一个 JSONL 文件，存放 LLM 在工作中
//! 学到的持久事实/决策（lean-ctx session memory 的简化版）：
//! - 条目带 `valid_until` 有效期窗口，过期自动淘汰（不用显式清理）
//! - 有效条目注入系统提示（`## Project memory` 段）
//! - LLM 通过 `memory` 工具读写（add/list/forget）
//!
//! 存储：`~/.baiji/memory/<project-key>.jsonl`

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio_util::sync::CancellationToken;

/// 注入系统提示的最大条目数
const MAX_PROMPT_ENTRIES: usize = 20;
/// 单条事实在提示中的最大字符数
const MAX_FACT_CHARS: usize = 200;

/// 记忆类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    /// 事实（"这个项目用 pnpm 不用 npm"）
    Fact,
    /// 决策（"选择了 JSONL 而非 SQLite 做持久化"）
    Decision,
    /// 用户偏好（"回答用中文"）
    Preference,
    /// 踩坑记录（"测试前必须先 cargo fmt，否则 CI 挂"）
    Gotcha,
}

impl MemoryKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "fact" => Some(Self::Fact),
            "decision" => Some(Self::Decision),
            "preference" => Some(Self::Preference),
            "gotcha" => Some(Self::Gotcha),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::Preference => "preference",
            Self::Gotcha => "gotcha",
        }
    }
}

/// 一条记忆（JSONL 记录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub fact: String,
    pub kind: MemoryKind,
    /// 学到时间（RFC 3339）
    pub learned_at: String,
    /// 有效期至（None = 永久）；过期条目不再注入，更新时淘汰
    pub valid_until: Option<String>,
    /// 来源（`agent` / `session:<id>`）
    pub source: String,
}

impl MemoryEntry {
    fn is_active(&self, now: OffsetDateTime) -> Result<bool> {
        let Some(expiry) = self.valid_until.as_deref() else {
            return Ok(true);
        };
        let expiry =
            OffsetDateTime::parse(expiry, &Rfc3339).context("invalid memory expiration date")?;
        Ok(expiry > now)
    }
}

/// 项目记忆存储
#[derive(Debug, Clone)]
pub struct MemoryStore {
    dir: PathBuf,
}

impl MemoryStore {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).ok();
        Self { dir }
    }

    fn file(&self, project: &str) -> PathBuf {
        let safe: String = project
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.dir.join(format!("{safe}.jsonl"))
    }

    // 锁文件不随 JSONL 原子替换而改变，独立进程也能串行执行读、改、写。
    fn writer<'a>(
        &'a self,
        project: &'a str,
        cancel: Option<&'a CancellationToken>,
    ) -> Result<MemoryWriter<'a>> {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.file(project).with_extension("lock"))?;
        if let Some(cancel) = cancel {
            // spawn_blocking 不会随工具 future 一起停止。等待文件锁时也要响应取消。
            loop {
                anyhow::ensure!(!cancel.is_cancelled(), "memory update cancelled");
                match lock.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock) => {
                        std::thread::sleep(std::time::Duration::from_millis(10))
                    }
                    Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
                }
            }
        } else {
            lock.lock()?;
        }
        Ok(MemoryWriter {
            _lock: lock,
            store: self,
            project,
            cancel,
        })
    }

    fn load_raw(&self, project: &str) -> Result<Vec<MemoryEntry>> {
        let content = match std::fs::read_to_string(self.file(project)) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        content
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(n, line)| {
                serde_json::from_str(line)
                    .with_context(|| format!("invalid memory record at line {}", n + 1))
            })
            .collect()
    }

    fn read_active(&self, project: &str) -> Result<Vec<MemoryEntry>> {
        let now = OffsetDateTime::now_utc();
        let mut active = Vec::new();
        for entry in self.load_raw(project)? {
            if entry.is_active(now)? {
                active.push(entry);
            }
        }
        Ok(active)
    }

    /// 追加一条记忆，未设置 ttl_days 时永久有效。
    pub fn add(
        &self,
        project: &str,
        fact: impl Into<String>,
        kind: MemoryKind,
        ttl_days: Option<u64>,
        source: impl Into<String>,
    ) -> Result<MemoryEntry> {
        self.writer(project, None)?
            .add(fact, kind, ttl_days, source)
    }

    /// 读者只读原子快照，过期项不会注入，下一次写操作时回收。
    pub fn active(&self, project: &str) -> Vec<MemoryEntry> {
        self.read_active(project).unwrap_or_else(|error| {
            tracing::warn!("project memory unavailable: {error}");
            Vec::new()
        })
    }

    /// 删除匹配子串的记忆，返回删除数。
    pub fn forget(&self, project: &str, pattern: &str) -> Result<usize> {
        self.writer(project, None)?.forget(pattern)
    }
}

/// 写操作持有同一把项目锁，直到读取、更新和替换快照全部完成。
struct MemoryWriter<'a> {
    _lock: std::fs::File,
    store: &'a MemoryStore,
    project: &'a str,
    cancel: Option<&'a CancellationToken>,
}

impl MemoryWriter<'_> {
    fn write_all(&self, entries: &[MemoryEntry]) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(&self.store.dir)?;
        {
            let mut writer = std::io::BufWriter::new(&mut tmp);
            for entry in entries {
                serde_json::to_writer(&mut writer, entry)?;
                writer.write_all(b"\n")?;
            }
            writer.flush()?;
        }
        tmp.as_file().sync_all()?;
        // 临时文件仍可放弃，只有原子替换成功后修改才对读者可见。
        anyhow::ensure!(
            !self.cancel.is_some_and(CancellationToken::is_cancelled),
            "memory update cancelled"
        );
        tmp.persist(self.store.file(self.project))?;
        Ok(())
    }

    fn add(
        &self,
        fact: impl Into<String>,
        kind: MemoryKind,
        ttl_days: Option<u64>,
        source: impl Into<String>,
    ) -> Result<MemoryEntry> {
        let now = OffsetDateTime::now_utc();
        let entry = MemoryEntry {
            fact: fact.into(),
            kind,
            learned_at: crate::utc_timestamp(now),
            valid_until: ttl_days
                .map(|days| {
                    i32::try_from(days)
                        .ok()
                        .map(|days| time::Duration::days(i64::from(days)))
                        .and_then(|ttl| now.checked_add(ttl))
                        // RFC 3339 只接受四位年份，避免写出无法再读回的到期时间。
                        .filter(|until| until.year() <= 9999)
                        .map(crate::utc_timestamp)
                        .context("ttl_days out of range")
                })
                .transpose()?,
            source: source.into(),
        };
        // 去重：同文本事实不重复堆积（刷新时间窗）
        let mut entries = self.store.read_active(self.project)?;
        entries.retain(|e| e.fact != entry.fact);
        entries.push(entry.clone());
        // 简单容量上限：最多保留 200 条（新在前裁掉旧的）
        if entries.len() > 200 {
            let split = entries.len() - 200;
            entries.drain(..split);
        }
        self.write_all(&entries)?;
        Ok(entry)
    }

    fn forget(&self, pattern: &str) -> Result<usize> {
        let mut entries = self.store.read_active(self.project)?;
        let before = entries.len();
        entries.retain(|entry| !entry.fact.contains(pattern));
        let removed = before - entries.len();
        if removed > 0 {
            self.write_all(&entries)?;
        }
        Ok(removed)
    }
}

/// 项目键：目录名 + 规范路径哈希前 8 位（可读且唯一）
pub fn project_key(workdir: &Path) -> String {
    let canonical = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    let hash: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    let name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());
    format!("{name}-{hash}")
}

/// `memory` 工具：LLM 读写跨会话项目记忆
#[derive(Clone)]
pub struct MemoryTool {
    store: std::sync::Arc<MemoryStore>,
    project: String,
}

impl MemoryTool {
    pub fn new(store: std::sync::Arc<MemoryStore>, project: impl Into<String>) -> Self {
        Self {
            store,
            project: project.into(),
        }
    }
}

#[async_trait::async_trait]
impl baiji_agent::AgentTool for MemoryTool {
    fn name(&self) -> &str {
        "memory"
    }

    fn description(&self) -> &str {
        "Persist and recall durable project knowledge across sessions. \
         Actions: 'add' (fact + optional kind: fact/decision/preference/gotcha, \
         optional ttl_days for time-bounded facts), 'list' (active entries), \
         'forget' (remove entries matching a substring pattern). \
         Use for: build commands, conventions, decisions, pitfalls — not transient state."
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["add", "list", "forget"]},
                "fact": {"type": "string", "description": "The knowledge to persist (action=add)"},
                "kind": {"type": "string", "enum": ["fact", "decision", "preference", "gotcha"]},
                "ttl_days": {"type": "integer", "description": "Validity window in days (optional; omit = permanent)"},
                "pattern": {"type": "string", "description": "Substring to match for removal (action=forget)"}
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<baiji_agent::ToolOutput> {
        let tool = self.clone();
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        match tokio::task::spawn_blocking(move || tool.execute_sync(args, &cancel)).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => Ok(baiji_agent::ToolOutput::err(format!(
                "[Error] memory: {error}"
            ))),
            Err(_) => Ok(baiji_agent::ToolOutput::err("[Error] memory task failed")),
        }
    }
}

impl MemoryTool {
    fn execute_sync(
        &self,
        args: serde_json::Value,
        cancel: &CancellationToken,
    ) -> Result<baiji_agent::ToolOutput> {
        use baiji_agent::ToolOutput;
        let action = args["action"].as_str().unwrap_or_default();
        match action {
            "add" => {
                let Some(fact) = args["fact"]
                    .as_str()
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                else {
                    return Ok(ToolOutput::err(
                        "[Error] action=add requires a non-empty 'fact'",
                    ));
                };
                let kind = args["kind"]
                    .as_str()
                    .and_then(MemoryKind::parse)
                    .unwrap_or(MemoryKind::Fact);
                let ttl = if args["ttl_days"].is_null() {
                    None
                } else {
                    Some(
                        args["ttl_days"]
                            .as_u64()
                            .context("ttl_days must be non-negative")?,
                    )
                };
                let entry = self
                    .store
                    .writer(&self.project, Some(cancel))?
                    .add(fact, kind, ttl, "agent")?;
                Ok(ToolOutput::ok(format!(
                    "Remembered [{}] {}{}",
                    entry.kind.as_str(),
                    entry.fact,
                    ttl.map(|d| format!(" (valid {d}d")).unwrap_or_default()
                )))
            }
            "list" => {
                let active = self.store.read_active(&self.project)?;
                if active.is_empty() {
                    return Ok(ToolOutput::ok("(no active memories for this project)"));
                }
                let lines: Vec<String> = active
                    .iter()
                    .map(|e| {
                        format!(
                            "[{}] {} (learned {})",
                            e.kind.as_str(),
                            e.fact,
                            e.learned_at
                        )
                    })
                    .collect();
                Ok(ToolOutput::ok(lines.join("\n")))
            }
            "forget" => {
                let Some(pattern) = args["pattern"]
                    .as_str()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                else {
                    return Ok(ToolOutput::err(
                        "[Error] action=forget requires a non-empty 'pattern'",
                    ));
                };
                match self
                    .store
                    .writer(&self.project, Some(cancel))?
                    .forget(pattern)?
                {
                    0 => Ok(ToolOutput::ok(format!("No memories matched '{pattern}'"))),
                    n => {
                        let plural = if n == 1 { "entry" } else { "entries" };
                        Ok(ToolOutput::ok(format!(
                            "Forgot {n} memory {plural} matching '{pattern}'"
                        )))
                    }
                }
            }
            other => Ok(ToolOutput::err(format!(
                "[Error] unknown action '{other}' (expected add/list/forget)"
            ))),
        }
    }
}

/// 生成注入系统提示的记忆段
pub fn memory_section(entries: &[MemoryEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let now = OffsetDateTime::now_utc();
    let lines: Vec<String> = entries
        .iter()
        .take(MAX_PROMPT_ENTRIES)
        .map(|e| {
            let age = OffsetDateTime::parse(&e.learned_at, &Rfc3339)
                .map(|t| {
                    let days = (now - t).whole_days();
                    if days == 0 {
                        "today".to_string()
                    } else {
                        format!("{days}d ago")
                    }
                })
                .unwrap_or_else(|_| "?".to_string());
            let fact: String = e.fact.chars().take(MAX_FACT_CHARS).collect::<String>()
                + if e.fact.chars().count() > MAX_FACT_CHARS {
                    "…"
                } else {
                    ""
                };
            format!("- [{} {}] {fact}", e.kind.as_str(), age)
        })
        .collect();
    Some(format!(
        "## Project memory\nDurable facts learned in previous sessions (use the memory tool to add/forget):\n{}",
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_agent::AgentTool as _;
    use std::sync::Arc;

    #[test]
    fn legacy_timestamps_keep_precision_and_expire_at_the_same_instant() {
        for fraction in ["", ".001", ".000101", ".123456789"] {
            let stamp = format!("2026-01-01T00:00:00{fraction}+00:00");
            let parsed = OffsetDateTime::parse(&stamp, &Rfc3339).unwrap();
            assert_eq!(crate::utc_timestamp(parsed), stamp);
        }
        let entry = MemoryEntry {
            fact: "timezone test".into(),
            kind: MemoryKind::Fact,
            learned_at: "2025-12-31T23:59:58Z".into(),
            valid_until: Some("2026-01-01T08:00:00+08:00".into()),
            source: "legacy".into(),
        };
        let expiry = OffsetDateTime::parse("2026-01-01T00:00:00Z", &Rfc3339).unwrap();
        assert!(
            entry
                .is_active(expiry - time::Duration::NANOSECOND)
                .unwrap()
        );
        assert!(!entry.is_active(expiry).unwrap());
    }

    #[test]
    fn concurrent_memory_updates_retain_every_fact() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|scope| {
            for i in 0..8 {
                let store = MemoryStore::open(dir.path());
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    for j in 0..4 {
                        store
                            .add(
                                "project",
                                format!("fact-{i}-{j}"),
                                MemoryKind::Fact,
                                None,
                                "test",
                            )
                            .unwrap();
                        let _ = store.active("project");
                    }
                });
            }
        });
        let facts = MemoryStore::open(dir.path()).active("project");
        assert_eq!(facts.len(), 32);
    }

    #[test]
    fn separate_processes_update_one_memory_file_without_losing_records() {
        const CHILD_DIR: &str = "BAIJI_MEMORY_WRITER_TEST_DIR";
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let store = MemoryStore::open(dir);
            for i in 0..8 {
                store
                    .add(
                        "same",
                        format!("{}-{i}", std::process::id()),
                        MemoryKind::Fact,
                        None,
                        "test",
                    )
                    .unwrap();
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut children: Vec<_> = (0..3).map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "memory::tests::separate_processes_update_one_memory_file_without_losing_records"])
                .env(CHILD_DIR, dir.path())
                .stdout(std::process::Stdio::null()).spawn().unwrap()
        }).collect();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let store = MemoryStore::open(dir.path());
        assert_eq!(store.active("same").len(), 24);
        assert!(
            store
                .add("same", "invalid", MemoryKind::Fact, Some(u64::MAX), "test")
                .is_err()
        );
        assert_eq!(store.active("same").len(), 24);
    }

    #[test]
    fn invalid_memory_is_never_overwritten_by_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path());
        let file = store.file("project");
        std::fs::write(&file, "incomplete record\n").unwrap();
        assert!(
            store
                .add("project", "new", MemoryKind::Fact, None, "test")
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "incomplete record\n"
        );
    }

    #[tokio::test]
    async fn invalid_expiry_does_not_become_permanent() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open(dir.path()));
        let tool = MemoryTool::new(store.clone(), "proj");
        let result = tool
            .execute(serde_json::json!({
                "action": "add", "fact": "temporary", "ttl_days": 4_000_000
            }))
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(store.active("proj").is_empty());

        let file = store.file("proj");
        let invalid = r#"{"fact":"temporary","kind":"fact","learned_at":"2026-01-01T00:00:00Z","valid_until":"bad","source":"test"}"#;
        std::fs::write(&file, invalid).unwrap();
        assert!(store.active("proj").is_empty());
        assert!(store.forget("proj", "temporary").is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), invalid);
    }

    #[test]
    fn cancelling_waiting_memory_updates_leaves_the_snapshot_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open(dir.path()));
        store
            .add("proj", "keep", MemoryKind::Fact, None, "test")
            .unwrap();
        let before = std::fs::read(store.file("proj")).unwrap();
        let tool = MemoryTool::new(store.clone(), "proj");
        let lock = store.writer("proj", None).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            for args in [
                serde_json::json!({"action": "add", "fact": "late"}),
                serde_json::json!({"action": "forget", "pattern": "keep"}),
            ] {
                let mut waiting = tool.execute(args);
                assert!(futures::poll!(&mut waiting).is_pending());
                drop(waiting);
            }
        });
        drop(lock);
        drop(runtime); // 等所有已排队的阻塞任务结束后再检查文件。
        assert_eq!(std::fs::read(store.file("proj")).unwrap(), before);
    }

    #[tokio::test]
    async fn test_memory_tool_actions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open(dir.path().join("mem")));
        let tool = MemoryTool::new(store.clone(), "proj");

        // add（默认 fact）
        let out = tool
            .execute(serde_json::json!({"action": "add", "fact": "uses pnpm", "kind": "gotcha"}))
            .await
            .unwrap();
        assert!(out.content.contains("uses pnpm"));
        assert!(out.content.contains("gotcha"));

        // add 带 TTL
        let out = tool
            .execute(serde_json::json!({"action": "add", "fact": "on branch foo", "ttl_days": 0}))
            .await
            .unwrap();
        assert!(out.content.contains("valid 0d"));

        // list（过期条目不出现）
        let out = tool
            .execute(serde_json::json!({"action": "list"}))
            .await
            .unwrap();
        assert!(out.content.contains("uses pnpm"));
        assert!(!out.content.contains("branch foo"));

        // forget
        let out = tool
            .execute(serde_json::json!({"action": "forget", "pattern": "pnpm"}))
            .await
            .unwrap();
        assert_eq!(out.content, "Forgot 1 memory entry matching 'pnpm'");
        let out = tool
            .execute(serde_json::json!({"action": "list"}))
            .await
            .unwrap();
        assert_eq!(out.content, "(no active memories for this project)");

        // 参数错误
        let out = tool
            .execute(serde_json::json!({"action": "add"}))
            .await
            .unwrap();
        assert!(out.is_error);
        let out = tool
            .execute(serde_json::json!({"action": "bogus"}))
            .await
            .unwrap();
        assert!(out.is_error);
    }

    #[test]
    fn test_project_key_stable_and_readable() {
        let dir = tempfile::tempdir().unwrap();
        let a = project_key(dir.path());
        let b = project_key(dir.path());
        assert_eq!(a, b, "same dir → same key");
        assert!(a.starts_with(dir.path().file_name().unwrap().to_string_lossy().as_ref()));
        assert!(a.contains('-'));

        let other = tempfile::tempdir().unwrap();
        assert_ne!(a, project_key(other.path()));
    }

    #[test]
    fn test_add_active_forget_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("mem"));

        store
            .add("proj", "uses pnpm not npm", MemoryKind::Fact, None, "agent")
            .unwrap();
        store
            .add(
                "proj",
                "answers in Chinese",
                MemoryKind::Preference,
                None,
                "agent",
            )
            .unwrap();
        // TTL 0 天：立即过期
        store
            .add(
                "proj",
                "branch foo is checked out",
                MemoryKind::Fact,
                Some(0),
                "agent",
            )
            .unwrap();

        let active = store.active("proj");
        assert_eq!(active.len(), 2, "expired entry dropped");
        assert!(active.iter().any(|e| e.fact.contains("pnpm")));

        // 项目隔离
        assert!(store.active("other").is_empty());

        // 同文本去重（刷新）
        store
            .add("proj", "uses pnpm not npm", MemoryKind::Fact, None, "agent")
            .unwrap();
        assert_eq!(store.active("proj").len(), 2);

        // forget 子串匹配
        assert_eq!(store.forget("proj", "pnpm").unwrap(), 1);
        assert_eq!(store.active("proj").len(), 1);
        assert_eq!(store.forget("proj", "nothing-matches").unwrap(), 0);
    }

    #[test]
    fn test_memory_section_rendering() {
        assert!(memory_section(&[]).is_none());

        let entries = vec![MemoryEntry {
            fact: "构建用 cargo build --release".to_string(),
            kind: MemoryKind::Gotcha,
            learned_at: crate::utc_timestamp(OffsetDateTime::now_utc()),
            valid_until: None,
            source: "agent".to_string(),
        }];
        let section = memory_section(&entries).unwrap();
        assert!(section.contains("## Project memory"));
        assert!(section.contains("构建用 cargo build --release"));
        assert!(section.contains("today"));

        // 超长事实截断
        let long = MemoryEntry {
            fact: "x".repeat(500),
            kind: MemoryKind::Fact,
            learned_at: crate::utc_timestamp(OffsetDateTime::now_utc()),
            valid_until: None,
            source: "agent".to_string(),
        };
        let section = memory_section(&[long]).unwrap();
        assert!(section.contains('…'));
        assert!(section.chars().count() < 400);
    }
}
