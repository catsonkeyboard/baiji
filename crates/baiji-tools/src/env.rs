//! ExecutionEnv — 工具执行环境
//!
//! 所有内置工具共享的约束集合：
//! - 工作目录与路径白名单（read/write/edit/grep/find/ls 只能访问白名单内的路径）
//! - 输出截断（防止工具结果撑爆上下文）
//! - 文件大小 / 搜索深度 / 命令超时限制

use anyhow::{Result, anyhow};
pub use baiji_context::{DEFAULT_CTX_STORE_TTL, prune_ctx_store, spill_to_store};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// 执行环境
#[derive(Debug, Clone)]
pub struct ExecutionEnv {
    pub lsp: Option<crate::lsp::Manager>,
    /// 工作目录（相对路径基准；bash 的 cwd）
    pub workdir: PathBuf,
    /// 允许访问的根目录白名单（词法归一化后）
    pub allowed_roots: Vec<PathBuf>,
    // Pin canonical targets at grant time. Replacing an approved directory
    // with a link must never extend the grant to the new destination.
    resolved_roots: Vec<PathBuf>,
    /// 单次工具输出最大字节数（超出截断并追加标记）
    pub max_output_bytes: usize,
    /// 跳过大于此字节数的文件（read/grep）
    pub max_file_size: u64,
    /// 目录递归搜索最大深度（grep/find）
    pub max_search_depth: usize,
    /// bash 命令默认超时
    pub command_timeout: Duration,
    /// 内容寻址存储目录（CCR）：截断的完整输出 spill 至此，
    /// `expand` 工具凭句柄取回。None = 截断即丢弃（旧行为）。
    ctx_store: Option<PathBuf>,
    /// spill 文件保留时长；初始化存储时清理过期句柄（防无限增长）
    ctx_store_ttl: Duration,
    /// 预算降级：read 输出将超限时自动按信息熵 density 选行，
    /// 而不是硬截断（true 默认；false 恢复纯截断行为）
    pub density_fallback: bool,
    /// 内容感知域压缩（JSON/表格/构建日志）开关。
    /// 关闭即 A/B 对照臂：只保留通用 shell 规则与截断。
    pub compression_enabled: bool,
    /// 是否允许 bash 在后台运行（run_in_background）与注册 jobs 工具。
    /// 默认 true；给程序调用的常驻模式会关掉
    pub background_jobs: bool,
    /// One journal per assembled runtime. Dormant until the TUI starts a task.
    /// Optional user cache location. Only an explicitly built index is maintained.
    pub(crate) index_dir: Option<PathBuf>,
    pub(crate) journal: std::sync::Arc<std::sync::Mutex<crate::changes::Journal>>,
}

/// Avoid re-scanning a store at every session start while still visiting
/// other projects in a long-running client.
static PRUNED: std::sync::Mutex<std::collections::VecDeque<PathBuf>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

impl ExecutionEnv {
    pub fn new(workdir: impl AsRef<Path>) -> Self {
        Self {
            workdir: workdir.as_ref().to_path_buf(),
            allowed_roots: vec![workdir.as_ref().to_path_buf()],
            resolved_roots: real_path(workdir.as_ref()).into_iter().collect(),
            max_output_bytes: 32 * 1024,
            lsp: None,
            max_file_size: 1024 * 1024,
            max_search_depth: 10,
            command_timeout: Duration::from_secs(30),
            ctx_store: None,
            ctx_store_ttl: DEFAULT_CTX_STORE_TTL,
            density_fallback: true,
            compression_enabled: true,
            background_jobs: true,
            index_dir: None,
            journal: Default::default(),
        }
    }

    pub fn with_index_dir(mut self, dir: PathBuf) -> Self {
        self.index_dir = Some(dir);
        self
    }

    /// 关闭预算降级（read 超限回到硬截断行为）
    pub fn without_density_fallback(mut self) -> Self {
        self.density_fallback = false;
        self
    }

    /// 关闭内容感知域压缩（A/B 对照用；通用 shell 规则与截断不受影响）
    pub fn without_compression(mut self) -> Self {
        self.compression_enabled = false;
        self
    }

    /// 关闭后台运行：给程序调用的常驻模式用，任务结束后后台进程没人管
    pub fn without_background_jobs(mut self) -> Self {
        self.background_jobs = false;
        self
    }

    /// 启用内容寻址存储（截断可逆）。目录自动创建，并做一次过期清理。
    pub fn with_ctx_store(mut self, dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir).ok();
        self.ctx_store = Some(dir.clone());
        let mut visited = PRUNED.lock().unwrap();
        if !visited.contains(&dir) {
            if visited.len() >= 64 {
                visited.pop_front();
            }
            visited.push_back(dir.clone());
            drop(visited);
            prune_ctx_store(&dir, self.ctx_store_ttl);
        }
        self
    }

    /// 自定义句柄保留时长（测试用短 TTL 验证清理）
    pub fn with_ctx_store_ttl(mut self, ttl: Duration) -> Self {
        self.ctx_store_ttl = ttl;
        self
    }

    /// 存储目录（expand 工具使用）
    pub fn ctx_store(&self) -> Option<&Path> {
        self.ctx_store.as_deref()
    }

    /// 把完整内容 spill 到存储，返回短句柄（sha256 前 16 位十六进制）。
    /// 同内容只写一次（内容寻址天然去重）。
    pub fn spill(&self, content: &str) -> Option<String> {
        self.ctx_store
            .as_deref()
            .and_then(|dir| spill_to_store(dir, content))
    }

    /// 按句柄取回 spill 的内容
    pub fn retrieve(&self, handle: &str) -> Result<String> {
        let store = self
            .ctx_store
            .as_deref()
            .ok_or_else(|| anyhow!("ctx store not configured"))?;
        baiji_context::retrieve(store, handle)
    }

    /// 追加路径白名单（相对路径基于 workdir 解析）
    pub fn with_allowed_root(mut self, root: impl AsRef<Path>) -> Self {
        let root = if root.as_ref().is_absolute() {
            root.as_ref().to_path_buf()
        } else {
            self.workdir.join(root)
        };
        let root = lexical_normalize(&root);
        if let Ok(target) = real_path(&root) {
            self.resolved_roots.push(target);
        }
        self.allowed_roots.push(root);
        self
    }

    pub fn with_max_output_bytes(mut self, bytes: usize) -> Self {
        self.max_output_bytes = bytes;
        self
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// 解析并校验工具访问的路径：
    /// 相对路径基于 workdir；结果必须在白名单内，否则拒绝。
    pub fn resolve_path(&self, input: &str) -> Result<PathBuf> {
        self.resolve_paths(input).map(|(path, _)| path)
    }

    /// 同时返回逻辑路径和已通过白名单检查的目标，预览时无需再次解析链接。
    pub(crate) fn resolve_paths(&self, input: &str) -> Result<(PathBuf, PathBuf)> {
        let expanded = expand_tilde(input);
        let raw = Path::new(&expanded);
        let joined = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.workdir.join(raw)
        };
        let normalized = lexical_normalize(&joined);

        let allowed = self.allowed_roots.iter().any(|root| {
            normalized.starts_with(root) && (normalized == *root || is_child_of(&normalized, root))
        });
        if !allowed {
            return Err(anyhow!(
                "path '{}' is outside allowed roots",
                normalized.display()
            ));
        }
        // 词法检查挡不住符号链接：再按真实路径校验一次
        let real = real_path(&normalized)?;
        if !self.real_path_allowed(&real) {
            return Err(anyhow!(
                "path '{}' resolves via symlink to '{}', which is outside allowed roots",
                normalized.display(),
                real.display()
            ));
        }
        Ok((normalized, real))
    }

    /// 目录遍历（grep/find/index/map）用：条目是指向白名单外的符号链接时返回 false
    pub fn allows_entry(&self, path: &Path) -> bool {
        let is_symlink = std::fs::symlink_metadata(path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        !is_symlink || real_path(path).is_ok_and(|real| self.real_path_allowed(&real))
    }

    fn real_path_allowed(&self, real: &Path) -> bool {
        self.resolved_roots
            .iter()
            .any(|root| real.starts_with(root))
    }

    /// 输出截断：按字节上限在字符边界截断。
    /// 启用 ctx store 时完整内容先 spill（可经 expand 取回），标记携带句柄。
    pub fn truncate_output(&self, output: &str) -> String {
        if output.len() <= self.max_output_bytes {
            return output.to_string();
        }
        let mut cut = self.max_output_bytes;
        while cut > 0 && !output.is_char_boundary(cut) {
            cut -= 1;
        }
        let marker = truncation_marker(cut, output.len(), self.spill(output).as_deref());
        format!("{}{}", &output[..cut], marker)
    }

    /// 截断并返回压缩元信息：(交付文本, 原始字节数, 原始 token 估算)。
    /// 发生截断时返回 Some，供台账按字节与 token 双口径统计。
    pub fn truncate_with_meta(&self, output: &str) -> (String, Option<u64>, Option<u64>) {
        if output.len() <= self.max_output_bytes {
            return (output.to_string(), None, None);
        }
        (
            self.truncate_output(output),
            Some(output.len() as u64),
            Some(baiji_agent::estimate_text_tokens(output) as u64),
        )
    }
}

/// 流式输出与内存输出使用相同的截断标记。
pub(crate) fn truncation_marker(cut: usize, bytes: usize, handle: Option<&str>) -> String {
    match handle {
        Some(handle) => format!(
            "\n[truncated at {bytes} bytes; full content handle: ctx:{handle} — call the expand tool with this handle to retrieve it]"
        ),
        None => format!("\n[truncated at {cut} bytes of {bytes}]"),
    }
}

/// 原子写：同目录临时文件 → fsync → rename。崩溃/磁盘满时原文件保持完整，
/// 不会留下被截断的半截文件。保留原文件权限；目标是符号链接时写入其指向的文件。
pub async fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    // 符号链接：替换链接指向的真实文件，而不是把链接本身换成普通文件
    let target = tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf());
    stage_write(&target, content)
        .await?
        .persist(target)
        .map_err(|e| e.error)
}

// The checked publication step is shared by built-in changes and manual undo.
pub(crate) static PUBLISH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 每次写入独享临时路径。被取消或校验失败时由 TempPath 回收。
pub(crate) async fn stage_write(
    target: &Path,
    content: &[u8],
) -> std::io::Result<tempfile::TempPath> {
    use tokio::io::AsyncWriteExt;
    let permissions = match tokio::fs::metadata(target).await {
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".baiji-tmp-");
    #[cfg(unix)]
    if permissions.is_none() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let (file, tmp) = builder
        .tempfile_in(target.parent().unwrap_or(Path::new(".")))?
        .into_parts();
    let mut file = tokio::fs::File::from_std(file);
    file.write_all(content).await?;
    file.flush().await?;
    if let Some(mode) = permissions {
        file.set_permissions(mode).await?;
    }
    file.sync_all().await?;
    Ok(tmp)
}

/// 词法归一化：消除 `.` 与 `..`，不触碰文件系统
/// （`..` 越过根时按根截断，行为等价于 canonicalize 的路径部分）
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut parts: Vec<Component> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                match parts.last() {
                    Some(Component::Normal(_)) => {
                        parts.pop();
                    }
                    // 根目录或空前遇到 .. ：绝对路径截断在根，相对路径保留 ..
                    Some(Component::RootDir) | None => {
                        if !matches!(parts.last(), Some(Component::RootDir)) {
                            parts.push(comp);
                        }
                    }
                    _ => parts.push(comp),
                }
            }
            other => parts.push(other),
        }
    }
    parts.iter().collect()
}

/// 真实路径：canonicalize 最深的已存在祖先（解析其中的符号链接），
/// 再拼回尚不存在的尾部（write 新建文件时目标本身不存在）。
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let mut ancestor = path;
    let mut tail = Vec::new();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                // 悬空或成环的链接无法确认去向，不能当作待创建的普通文件。
                let mut real = ancestor.canonicalize()?;
                real.extend(tail.into_iter().rev());
                return Ok(real);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some((name, parent)) = ancestor.file_name().zip(ancestor.parent()) else {
                    return Err(err);
                };
                tail.push(name);
                ancestor = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_child_of(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok()
}

/// `~` / `~/x` 展开为 HOME
fn expand_tilde(input: &str) -> String {
    if (input == "~" || input.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return input.replacen("~", &home.to_string_lossy(), 1);
    }
    input.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn extra_root_replacement_does_not_transfer_access() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let extra = tmp.path().join("extra");
        let foreign = tmp.path().join("foreign");
        for path in [&project, &extra, &foreign] {
            std::fs::create_dir(path).unwrap();
        }
        let env = ExecutionEnv::new(&project).with_allowed_root(&extra);
        let file = extra.join("file");
        assert!(env.resolve_path(file.to_str().unwrap()).is_ok());
        std::fs::rename(&extra, tmp.path().join("old")).unwrap();
        std::os::unix::fs::symlink(&foreign, &extra).unwrap();
        assert!(env.resolve_path(file.to_str().unwrap()).is_err());
    }

    #[test]
    fn test_resolve_path_within_workdir() {
        let dir = tempfile::tempdir().unwrap();
        let env = ExecutionEnv::new(dir.path());

        // 相对路径 → 基于 workdir
        let p = env.resolve_path("src/main.rs").unwrap();
        assert_eq!(p, dir.path().join("src/main.rs"));

        // ./ 前缀与 .. 回溯仍落在白名单内
        assert!(env.resolve_path("./x/../y").is_ok());

        // 绝对路径 = workdir 本身 OK
        assert!(env.resolve_path(dir.path().to_str().unwrap()).is_ok());
    }

    #[test]
    fn test_resolve_path_denies_escape() {
        let dir = tempfile::tempdir().unwrap();
        let env = ExecutionEnv::new(dir.path());

        // 逃逸出 workdir
        assert!(env.resolve_path("../../etc/passwd").is_err());
        // 绝对路径指向白名单外
        assert!(env.resolve_path("/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_path_denies_symlink_escape() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
        let env = ExecutionEnv::new(dir.path());

        // 指向白名单外的目录链接 / 文件链接 / 悬空链接
        std::os::unix::fs::symlink(outside.path(), dir.path().join("out")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), dir.path().join("f"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path().join("new.txt"), dir.path().join("dangling"))
            .unwrap();
        assert!(env.resolve_path("out/secret.txt").is_err());
        assert!(env.resolve_path("out/not-yet-created.txt").is_err());
        assert!(env.resolve_path("f").is_err());
        assert!(env.resolve_path("dangling").is_err());
        assert!(!env.allows_entry(&dir.path().join("out")));

        // 白名单内部的链接仍可用
        std::fs::create_dir(dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias")).unwrap();
        assert!(env.resolve_path("alias/x.txt").is_ok());
        assert!(env.allows_entry(&dir.path().join("alias")));
        assert!(env.allows_entry(&dir.path().join("real")));
    }

    #[test]
    fn test_extra_allowed_root() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let env = ExecutionEnv::new(dir.path()).with_allowed_root(other.path());

        assert!(
            env.resolve_path(other.path().join("a.txt").to_str().unwrap())
                .is_ok()
        );
        assert!(env.resolve_path("/etc/hosts").is_err());
    }

    #[test]
    fn test_truncate_output() {
        let env = ExecutionEnv::new(".").with_max_output_bytes(10);
        assert_eq!(env.truncate_output("short"), "short");

        let truncated = env.truncate_output("a very long output line");
        assert!(truncated.starts_with("a very lon"));
        assert!(truncated.contains("[truncated at"));

        // 中文按字符边界截断，不 panic
        let cjk = env.truncate_output("你好世界你好世界");
        assert!(cjk.contains("[truncated"));
    }

    #[test]
    fn test_spill_heals_truncated_handle_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let content = "spilled content ".repeat(100);
        let handle = spill_to_store(dir.path(), &content).unwrap();
        // 模拟上次写入中途崩溃：句柄文件只剩一半
        std::fs::write(dir.path().join(&handle), &content[..content.len() / 2]).unwrap();
        assert_eq!(
            spill_to_store(dir.path(), &content).as_deref(),
            Some(handle.as_str())
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&handle)).unwrap(),
            content
        );
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec![handle], "no temp files left behind");
    }

    #[test]
    fn test_spill_and_retrieve_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let env = ExecutionEnv::new(".").with_ctx_store(dir.path());
        assert!(env.ctx_store().is_some());

        let content = "full content that would be truncated\n".repeat(10);
        let handle = env.spill(&content).expect("spill works");
        assert_eq!(handle.len(), 16);
        // 内容寻址去重：同内容同句柄
        assert_eq!(env.spill(&content).as_deref(), Some(handle.as_str()));
        // 文件存在
        assert!(dir.path().join(&handle).exists());

        assert_eq!(env.retrieve(&handle).unwrap(), content);

        // 截断标记携带句柄
        let small = ExecutionEnv::new(".")
            .with_ctx_store(dir.path())
            .with_max_output_bytes(10);
        let truncated = small.truncate_output(&content);
        assert!(truncated.contains(&format!("ctx:{handle}")));

        // 截断 + 元信息（字节与 token 双口径）
        let (delivered, original, original_tokens) = small.truncate_with_meta(&content);
        assert!(delivered.contains("ctx:"));
        assert_eq!(original, Some(content.len() as u64));
        assert!(original_tokens.unwrap() > 0);
        // 未超限时无元信息
        let (delivered, original, original_tokens) = small.truncate_with_meta("tiny");
        assert_eq!(delivered, "tiny");
        assert_eq!(original, None);
        assert_eq!(original_tokens, None);
    }

    #[test]
    fn test_truncate_without_store_falls_back() {
        let env = ExecutionEnv::new(".").with_max_output_bytes(10);
        let truncated = env.truncate_output("a very long output line");
        // 无存储：丢弃式截断（不含句柄）
        assert!(!truncated.contains("ctx:"));
        assert!(truncated.contains("[truncated"));

        assert!(env.ctx_store().is_none());
        assert!(env.retrieve("0123456789abcdef").is_err());
    }

    #[test]
    fn test_retrieve_rejects_bad_handles() {
        let dir = tempfile::tempdir().unwrap();
        let env = ExecutionEnv::new(".").with_ctx_store(dir.path());

        assert!(env.retrieve("../etc/passwd").is_err());
        assert!(env.retrieve("short").is_err());
        assert!(env.retrieve("GGGGGGGGGGGGGGGG").is_err()); // 非十六进制
        assert!(env.retrieve("0123456789ABCDEF").is_err()); // 大写
        assert!(env.retrieve("0123456789abcdef").is_err()); // 合法但不存在
    }

    #[test]
    fn test_prune_ctx_store_removes_expired_handles_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("0123456789abcdef"), "old").unwrap();
        std::fs::write(store.join("fedcba9876543210"), "fresh").unwrap();
        std::fs::write(store.join("not-a-handle.txt"), "keep").unwrap();

        // TTL 5ms：等 10ms 后两个句柄都过期 → 删除；非句柄文件不动
        std::thread::sleep(Duration::from_millis(10));
        let removed = prune_ctx_store(&store, Duration::from_millis(5));
        assert_eq!(removed, 2);
        assert!(!store.join("0123456789abcdef").exists());
        assert!(!store.join("fedcba9876543210").exists());
        assert!(
            store.join("not-a-handle.txt").exists(),
            "non-handle files must stay"
        );

        // 长 TTL：新句柄保留
        std::fs::write(store.join("0011223344556677"), "fresh").unwrap();
        assert_eq!(prune_ctx_store(&store, DEFAULT_CTX_STORE_TTL), 0);
        assert!(store.join("0011223344556677").exists());
    }

    #[test]
    fn test_lexical_normalize() {
        assert_eq!(
            lexical_normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(lexical_normalize(Path::new("a/./b")), PathBuf::from("a/b"));
        // 根之上的 .. 被截断
        assert_eq!(lexical_normalize(Path::new("/..")), PathBuf::from("/"));
    }
}
