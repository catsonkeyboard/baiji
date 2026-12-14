//! 项目 MCP 在工具审批之前就会启动进程。信任绑定真实项目目录和配置原始字节，
//! 校验和注册共同使用同一份快照，避免校验后再次打开已经变化的文件。
use super::{McpConfig, parse_servers, register_servers};
use anyhow::{Context, Result, ensure};
use baiji_agent::ToolRegistry;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub struct ProjectMcp {
    workdir: PathBuf,
    content: String,
}

impl ProjectMcp {
    pub fn read(workdir: &Path) -> Result<Option<Self>> {
        let workdir = workdir.canonicalize()?;
        let path = workdir.join("mcporter.json");
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("Cannot read {}", path.display())),
        };
        Ok(Some(Self { workdir, content }))
    }

    fn record(&self, baiji_dir: &Path) -> PathBuf {
        let key = Sha256::digest(self.workdir.as_os_str().as_encoded_bytes());
        baiji_dir.join("mcp-trust").join(format!("{key:x}.sha256"))
    }

    fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.content.as_bytes()))
    }

    /// 只由显式的 CLI 授权命令调用。仅存摘要，不写配置内容或展开后的环境变量。
    pub fn trust(&self, baiji_dir: &Path) -> Result<()> {
        let _: McpConfig = serde_json::from_str(&self.content).context("Invalid mcporter.json")?;
        let path = self.record(baiji_dir);
        std::fs::create_dir_all(baiji_dir.join("mcp-trust"))?;
        std::fs::write(path, self.digest())?;
        Ok(())
    }

    /// 验证配置结构与本地授权摘要，不展开命令环境，也不启动任何进程。
    pub fn check_trust(&self, baiji_dir: &Path) -> Result<bool> {
        let _: McpConfig = serde_json::from_str(&self.content).context("Invalid mcporter.json")?;
        self.trusted(baiji_dir)
    }

    fn trusted(&self, baiji_dir: &Path) -> Result<bool> {
        match std::fs::read_to_string(self.record(baiji_dir)) {
            Ok(digest) => Ok(digest == self.digest()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    pub async fn register(&self, tools: &mut ToolRegistry, baiji_dir: &Path) -> Result<usize> {
        ensure!(
            self.trusted(baiji_dir)?,
            "MCP disabled for {}. Review mcporter.json and run baiji --trust-mcp in that directory to authorize it.",
            self.workdir.display()
        );
        register_servers(tools, parse_servers(&self.content)?, Some(&self.workdir)).await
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
