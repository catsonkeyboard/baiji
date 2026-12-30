use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// 句柄文件默认保留 7 天：覆盖"隔天 resume 会话后 expand 旧句柄"的场景，
/// 同时保证 ctx-store 不会只增不减。
pub const DEFAULT_CTX_STORE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

const HANDLE_LEN: usize = 16;

/// Detect a stored-output reference without mistaking e.g. Rust's
/// `fn work(ctx: &Context)` for a handle. This does not authorize a read.
pub fn contains_handle(text: &str) -> bool {
    text.split("ctx:")
        .skip(1)
        .any(|tail| tail.get(..HANDLE_LEN).is_some_and(is_valid_handle))
}

/// 合法句柄：16 位小写十六进制
fn is_valid_handle(handle: &str) -> bool {
    handle.len() == HANDLE_LEN
        && handle
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 清理过期的句柄文件：只删名字形如 16 位十六进制、mtime 超过 ttl 的文件；
/// 非句柄文件一律不动。尽力而为（IO 错误忽略），返回删除数量。
pub fn prune_ctx_store(dir: &Path, ttl: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_valid_handle(&name) {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
            .is_some_and(|age| age > ttl);
        if expired && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn handle_from_digest(digest: &[u8]) -> String {
    digest
        .iter()
        .take(HANDLE_LEN / 2)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 大输出边读边写，同一套摘要和发布规则保证分块方式不会改变句柄。
/// 只有 finish 才能发布，错误或取消时临时文件随守卫释放。
pub struct SpillWriter {
    temp: tempfile::NamedTempFile,
    hash: Sha256,
}

impl SpillWriter {
    pub fn new(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            temp: tempfile::NamedTempFile::new_in(dir)?,
            hash: Sha256::new(),
        })
    }

    pub fn push(&mut self, text: &str) -> std::io::Result<()> {
        use std::io::Write;
        self.temp.write_all(text.as_bytes())?;
        self.hash.update(text.as_bytes());
        Ok(())
    }

    pub fn finish(self) -> std::io::Result<String> {
        let handle = handle_from_digest(&self.hash.finalize());
        let dest = self.temp.path().with_file_name(&handle);
        let len = self.temp.as_file().metadata()?.len();
        if !complete(&dest, len) {
            self.temp.persist(dest).map_err(|e| e.error)?;
        }
        Ok(handle)
    }
}

fn complete(path: &Path, len: u64) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == len)
}

/// 把内容 spill 到内容寻址存储目录：句柄 = sha256 前 16 位十六进制，
/// 同内容只写一次。`ExecutionEnv::spill` 与 harness 的历史 stub 化共用
/// （句柄格式必须全局唯一实现——expand 凭它取回）。
pub fn spill_to_store(dir: &Path, content: &str) -> Option<String> {
    let digest = Sha256::digest(content.as_bytes());
    let handle = handle_from_digest(&digest);
    let file = dir.join(&handle);
    if !complete(&file, content.len() as u64) {
        use std::io::Write;
        std::fs::create_dir_all(dir).ok()?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).ok()?;
        temp.write_all(content.as_bytes()).ok()?;
        temp.persist(file).ok()?;
    }
    Some(handle)
}

/// 只接受存储层返回的裸句柄，避免把外部输入当成文件路径。
pub fn open_stored(store: &Path, handle: &str) -> Result<std::fs::File> {
    if !is_valid_handle(handle) {
        return Err(anyhow!(
            "invalid handle '{handle}' (expected 16-char hex like ctx:0123abcd…)"
        ));
    }
    let file = store.join(handle);
    anyhow::ensure!(
        file.symlink_metadata().is_ok_and(|m| m.is_file()),
        "no stored content for handle '{handle}'"
    );
    std::fs::File::open(&file).with_context(|| format!("no stored content for handle '{handle}'"))
}

pub fn retrieve(store: &Path, handle: &str) -> Result<String> {
    std::io::read_to_string(open_stored(store, handle)?)
        .with_context(|| format!("no stored content for handle '{handle}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_identifier_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let handle = spill_to_store(dir.path(), "abc").unwrap();
        assert_eq!(handle, "ba7816bf8f01cfea");
        assert!(contains_handle(&format!("ctx: &Context, [ctx:{handle}]")));
        assert!(!contains_handle(
            "fn work(ctx: &Context) {} ctx:这里没有引用"
        ));
        assert_eq!(retrieve(dir.path(), &handle).unwrap(), "abc");
        assert!(retrieve(dir.path(), "../ba7816bf8f01cfea").is_err());
    }
}
