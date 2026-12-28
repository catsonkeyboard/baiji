//! 配置文件的读写边界。保存时只修改原始 JSON，环境变量展开仅发生在读取视图。
use anyhow::{Context, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

pub(crate) fn read(path: &Path) -> Result<Value> {
    let bytes = std::fs::read(path).with_context(|| format!("读取配置 {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("解析配置失败，请检查 JSON 格式: {}", path.display()))
}

/// 先解析 JSON 再替换字符串值，变量内容不会改变字段名、字段数量或 JSON 结构。
pub(crate) fn expand_values(value: &mut Value) {
    match value {
        Value::String(text) if text.contains('$') => *text = baiji_ai::expand_env_vars(text),
        Value::Array(items) => items.iter_mut().for_each(expand_values),
        Value::Object(fields) => fields.values_mut().for_each(expand_values),
        _ => {}
    }
}

/// 只比较全局模型配置的原文。项目覆盖、自动发现的模型和独立的思考级别不参与比较。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ModelRevision([u8; 32]);

impl ModelRevision {
    pub(crate) fn of(map: &Map<String, Value>) -> Self {
        let mut digest = Sha256::new();
        for field in [
            "vendor", "endpoint", "base_url", "protocol", "model", "api_key",
        ] {
            let value = map.get(field).unwrap_or(&Value::Null);
            serde_json::to_writer(&mut digest, value).expect("JSON values can be serialized");
            digest.update([0]);
        }
        Self(digest.finalize().into())
    }
}

#[derive(Debug)]
pub enum ConfigConflict {
    Busy,
    Changed,
}

impl std::fmt::Display for ConfigConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "another client is saving the configuration, try again",
            Self::Changed => "model settings changed in another client, restart before switching",
        })
    }
}
impl std::error::Error for ConfigConflict {}

fn staged_file(target: &Path, data: &[u8]) -> Result<NamedTempFile> {
    let dir = target.parent().context("配置文件没有父目录")?;
    let mut temp = NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

/// 两个进程首次启动时只有一个能发布完整模板，另一个读取已发布的文件。
pub(crate) fn create_if_absent(path: &Path, template: impl FnOnce() -> String) -> Result<bool> {
    if path.try_exists()? {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match staged_file(path, template().as_bytes())?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error).with_context(|| format!("写入默认配置 {}", path.display())),
    }
}

// Git inspection can spawn a child while settings are being published.
// A duplicate descriptor must not extend the critical section past this guard.
struct ConfigLock(std::fs::File);
impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 锁定真实目标旁边的独立文件，原子替换或通过符号链接访问时仍使用同一把锁。
/// 不在终端事件循环等待其他进程释放锁。
fn try_lock(target: &Path) -> Result<ConfigLock> {
    let mut lock_path = target.as_os_str().to_owned();
    lock_path.push(".lock");
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path) {
        anyhow::ensure!(meta.is_file(), "invalid configuration lock");
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(ConfigLock(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(ConfigConflict::Busy.into()),
        Err(std::fs::TryLockError::Error(error)) => Err(error).context("锁定配置文件"),
    }
}

pub(crate) fn update(
    path: &Path,
    expected: Option<ModelRevision>,
    edit: impl FnOnce(&mut Map<String, Value>),
) -> Result<ModelRevision> {
    update_checked(path, |map| {
        if expected.is_some_and(|previous| previous != ModelRevision::of(map)) {
            return Err(ConfigConflict::Changed.into());
        }
        edit(map);
        Ok(())
    })
}

/// 在同一把锁内校验读取版本和应用变更。失败时不替换原文件。
pub(crate) fn update_checked(
    path: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<ModelRevision> {
    let target = path
        .canonicalize()
        .with_context(|| format!("读取配置 {}", path.display()))?;
    update_target(path, &target, edit)
}

/// An editor that has reviewed an existing file may pin its canonical target.
pub(crate) fn update_target(
    path: &Path,
    target: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<ModelRevision> {
    let _lock = try_lock(target)?;
    if path.canonicalize()? != target {
        return Err(ConfigConflict::Changed.into());
    }
    let mut value = read(target)?;
    let map = value.as_object_mut().context("配置根必须是 JSON 对象")?;
    edit(map)?;
    let revision = ModelRevision::of(map);
    let mut bytes = serde_json::to_vec_pretty(&value)?;
    bytes.push(b'\n');
    staged_file(target, &bytes)?
        .persist(target)
        .with_context(|| format!("写入配置 {}", path.display()))?;
    Ok(revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppConfig, settings};
    use std::sync::Barrier;

    #[test]
    fn concurrent_initialization_publishes_exactly_one_complete_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("home/config.json");
        let barrier = Barrier::new(8);
        let results = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|n| {
                    let (barrier, path) = (&barrier, &path);
                    scope.spawn(move || {
                        let template =
                            serde_json::json!({"vendor":"glm", "model":format!("test-{n}")});
                        barrier.wait();
                        let won = create_if_absent(path, || template.to_string()).unwrap();
                        (won, read(path).unwrap(), template)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        let winners: Vec<_> = results.iter().filter(|r| r.0).collect();
        assert_eq!(winners.len(), 1);
        assert!(results.iter().all(|r| r.1 == winners[0].2));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn publishing_config_unlocks_even_with_a_duplicate_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let held = try_lock(&path).unwrap();
        let duplicate = held.0.try_clone().unwrap();
        assert!(try_lock(&path).is_err());
        drop(held);
        assert!(try_lock(&path).is_ok());
        drop(duplicate);
    }

    #[test]
    fn competing_writer_reports_busy_across_processes() {
        const CHILD: &str = "BAIJI_TEST_CONFIG_LOCK_CHILD";
        if let Some(path) = std::env::var_os(CHILD) {
            let error =
                settings::save_thinking(Path::new(&path), Some(baiji_ai::ThinkingLevel::High))
                    .unwrap_err();
            assert!(matches!(error.downcast_ref(), Some(ConfigConflict::Busy)));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, AppConfig::template()).unwrap();
        let lock = try_lock(&path).unwrap();
        #[cfg(unix)]
        let alias = {
            let alias = dir.path().join("alias.json");
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            alias
        };
        #[cfg(not(unix))]
        let alias = path.clone();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config_file::tests::competing_writer_reports_busy_across_processes",
            ])
            .env(CHILD, &alias)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed")
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            AppConfig::template()
        );
        drop(lock);
        settings::save_thinking(&alias, Some(baiji_ai::ThinkingLevel::High)).unwrap();
        assert_eq!(read(&path).unwrap()["thinking"], "high");
    }

    #[test]
    fn model_revision_detects_each_routing_field_and_ignores_other_edits() {
        let original = serde_json::json!({"vendor":"glm", "model":"first", "api_key":"$TEST_KEY"});
        let revision = ModelRevision::of(original.as_object().unwrap());
        for field in [
            "vendor", "model", "api_key", "endpoint", "base_url", "protocol", "thinking", "policy",
            "ui",
        ] {
            let mut next = original.clone();
            next[field] = Value::String("new".into());
            let independent = matches!(field, "thinking" | "policy" | "ui");
            assert_eq!(
                revision == ModelRevision::of(next.as_object().unwrap()),
                independent,
                "{field}"
            );
        }
    }
}
