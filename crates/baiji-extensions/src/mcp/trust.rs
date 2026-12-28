//! 项目 MCP 在工具审批之前就会启动进程。信任绑定真实项目目录和配置原始字节，
//! 校验和注册共同使用同一份快照，避免校验后再次打开已经变化的文件。
use super::{ManagedServer, McpConfig, parse_servers, register_servers};
use anyhow::{Context, Result, ensure};
use baiji_agent::ToolRegistry;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_CONFIG: u64 = 4 * 1024 * 1024;

/// A registered service can only run against the original approved bytes.
#[derive(Clone)]
pub(super) struct Binding {
    pub workdir: PathBuf,
    home: PathBuf,
    digest: String,
}
impl Binding {
    pub fn valid(&self) -> bool {
        ProjectMcp::read(&self.workdir).is_ok_and(|snapshot| {
            snapshot.is_some_and(|p| {
                p.workdir == self.workdir
                    && p.digest() == self.digest
                    && p.trusted(&self.home).unwrap_or(false)
            })
        })
    }
}

fn record(home: &Path, workdir: &Path) -> PathBuf {
    let key = Sha256::digest(workdir.as_os_str().as_encoded_bytes());
    home.join("mcp-trust").join(format!("{key:x}.sha256"))
}

pub struct ProjectMcp {
    workdir: PathBuf,
    content: String,
}

impl ProjectMcp {
    pub fn read(workdir: &Path) -> Result<Option<Self>> {
        let workdir = workdir.canonicalize()?;
        let path = workdir.join("mcporter.json");
        match std::fs::metadata(&path) {
            Ok(m) => ensure!(
                m.is_file() && m.len() <= MAX_CONFIG,
                "expected regular mcporter.json up to 4 MiB"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let mut content = String::new();
        let file = std::fs::File::open(&path)
            .with_context(|| format!("Cannot open {}", path.display()))?;
        let size = file.take(MAX_CONFIG + 1).read_to_string(&mut content)?;
        ensure!(size as u64 <= MAX_CONFIG, "mcporter.json exceeds 4 MiB");
        Ok(Some(Self { workdir, content }))
    }

    pub fn directory(&self) -> &Path {
        &self.workdir
    }

    pub fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.content.as_bytes()))
    }

    pub fn names(&self) -> Result<Vec<String>> {
        let config: McpConfig =
            serde_json::from_str(&self.content).context("Invalid mcporter.json")?;
        let mut names: Vec<_> = config.mcp_servers.into_keys().collect();
        names.sort();
        Ok(names)
    }

    pub fn recorded(home: &Path, workdir: &Path) -> Result<bool> {
        Ok(record(home, &workdir.canonicalize()?).try_exists()?)
    }

    /// Revoke by directory even when the configuration is invalid or missing.
    pub fn revoke(home: &Path, workdir: &Path) -> Result<bool> {
        match std::fs::remove_file(record(home, &workdir.canonicalize()?)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Only an explicit CLI action or a confirmed local review may write trust.
    pub fn trust(&self, baiji_dir: &Path) -> Result<()> {
        use std::io::Write;
        self.names()?;
        ensure!(
            Self::read(&self.workdir)?
                .is_some_and(|p| p.content == self.content && p.workdir == self.workdir),
            "mcporter.json changed during approval"
        );
        let dir = baiji_dir.join("mcp-trust");
        std::fs::create_dir_all(&dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(self.digest().as_bytes())?;
        file.persist(record(baiji_dir, &self.workdir))?;
        Ok(())
    }

    /// 验证配置结构与本地授权摘要，不展开命令环境，也不启动任何进程。
    pub fn check_trust(&self, baiji_dir: &Path) -> Result<bool> {
        let _: McpConfig = serde_json::from_str(&self.content).context("Invalid mcporter.json")?;
        self.trusted(baiji_dir)
    }

    fn trusted(&self, baiji_dir: &Path) -> Result<bool> {
        match std::fs::read_to_string(record(baiji_dir, &self.workdir)) {
            Ok(digest) => Ok(digest == self.digest()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    pub async fn register(&self, tools: &mut ToolRegistry, baiji_dir: &Path) -> Result<usize> {
        Ok(self
            .register_managed(tools, baiji_dir)
            .await?
            .iter()
            .map(|s| s.tools)
            .sum())
    }

    pub async fn register_managed(
        &self,
        tools: &mut ToolRegistry,
        baiji_dir: &Path,
    ) -> Result<Vec<ManagedServer>> {
        ensure!(
            self.trusted(baiji_dir)?,
            "MCP disabled for {}. Review mcporter.json and run baiji --trust-mcp in that directory to authorize it.",
            self.workdir.display()
        );
        let binding = Binding {
            workdir: self.workdir.clone(),
            home: baiji_dir.to_owned(),
            digest: self.digest(),
        };
        register_servers(tools, parse_servers(&self.content)?, Some(&binding)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn trust_is_scoped_to_directory_and_exact_config() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let config = r#"{"mcpServers":{}}"#;
        for dir in [&work, &other] {
            std::fs::write(dir.path().join("mcporter.json"), config).unwrap();
        }
        let project = ProjectMcp::read(work.path()).unwrap().unwrap();
        let mut tools = ToolRegistry::new();
        assert!(project.register(&mut tools, home.path()).await.is_err());
        project.trust(home.path()).unwrap();
        assert_eq!(project.register(&mut tools, home.path()).await.unwrap(), 0);
        assert!(
            !ProjectMcp::read(other.path())
                .unwrap()
                .unwrap()
                .trusted(home.path())
                .unwrap()
        );

        std::fs::write(work.path().join("mcporter.json"), format!("{config}\n")).unwrap();
        let changed = ProjectMcp::read(work.path()).unwrap().unwrap();
        assert!(changed.register(&mut tools, home.path()).await.is_err());
        changed.trust(home.path()).unwrap();
        assert!(!project.trusted(home.path()).unwrap());
        assert!(changed.trusted(home.path()).unwrap());
    }
}
