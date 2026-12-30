//! 项目级操作。命令行、诊断和运行时装配从同一入口读取 MCP 快照。
use anyhow::{Context, Result};
use baiji_extensions::mcp::ProjectMcp;
pub use baiji_extensions::mcp::{ManagedServer, ServerStatus};
use baiji_harness::{SessionMeta, SessionTree, group_by_project, project_key};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum McpStatus {
    Absent,
    Untrusted,
    Trusted,
}

/// 只读取配置和本地授权记录，不启动插件。
pub fn mcp_status(home: &Path, workdir: &Path) -> Result<McpStatus> {
    Ok(match ProjectMcp::read(workdir)? {
        None => McpStatus::Absent,
        Some(config) if config.check_trust(home)? => McpStatus::Trusted,
        Some(_) => McpStatus::Untrusted,
    })
}

/// 仅供用户显式调用授权命令时使用。
pub fn trust_mcp(home: &Path, workdir: &Path) -> Result<()> {
    ProjectMcp::read(workdir)?
        .context("当前目录没有 mcporter.json")?
        .trust(home)
}

/// Revoke the directory's MCP record even if the configuration is gone.
pub fn untrust_mcp(home: &Path, workdir: &Path) -> Result<bool> {
    ProjectMcp::revoke(home, workdir)
}

/// Live state for one assembly. Never serialize a service command, environment
/// or trust token into session history.
pub struct ProjectAccess {
    pub(crate) usage: std::sync::Arc<crate::usage::Ledger>,
    pub(crate) skills: baiji_harness::skills::Registry,
    pub(crate) plugins: Vec<baiji_extensions::PluginInfo>,
    pub(crate) hooks: usize,
    pub(crate) home: std::path::PathBuf,
    pub(crate) workdir: std::path::PathBuf,
    pub readonly: bool,
    pub prefixes: usize,
    pub roots: usize,
    pub extra_roots: Vec<std::path::PathBuf>,
    pub allowed_roots: Vec<std::path::PathBuf>,
    pub skipped_for_plan: bool,
    pub servers: Vec<ManagedServer>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TrustReview {
    pub directory: std::path::PathBuf,
    pub recorded: bool,
    pub trusted: bool,
    pub names: Vec<String>,
    pub fingerprint: Option<String>,
}

impl ProjectAccess {
    pub fn inspect(&self) -> Result<TrustReview> {
        let record = ProjectMcp::recorded(&self.home, &self.workdir)?;
        let current = ProjectMcp::read(&self.workdir)?;
        Ok(TrustReview {
            directory: self.workdir.canonicalize()?,
            recorded: record,
            trusted: current
                .as_ref()
                .map(|c| c.check_trust(&self.home))
                .transpose()?
                .unwrap_or(false),
            names: current
                .as_ref()
                .map(ProjectMcp::names)
                .transpose()?
                .unwrap_or_default(),
            fingerprint: current.map(|c| c.digest()),
        })
    }

    pub fn trust_reviewed(&self, review: &TrustReview) -> Result<()> {
        let config = ProjectMcp::read(&self.workdir)?.context("missing mcporter.json")?;
        anyhow::ensure!(
            review.directory == config.directory()
                && review.fingerprint.as_ref() == Some(&config.digest()),
            "MCP configuration changed"
        );
        config.trust(&self.home)
    }

    pub fn revoke(&self) -> Result<()> {
        untrust_mcp(&self.home, &self.workdir)?;
        for server in &self.servers {
            if server.status() != ServerStatus::Failed {
                server.set_enabled(false)?;
            }
        }
        Ok(())
    }

    pub fn service(&self, name: &str, enabled: bool) -> Result<()> {
        self.servers
            .iter()
            .find(|s| s.name == name)
            .context("unknown MCP server")?
            .set_enabled(enabled)
    }
}

pub(crate) async fn register_mcp(
    home: &Path,
    workdir: &Path,
    tools: &mut baiji_agent::ToolRegistry,
) -> Result<Vec<ManagedServer>> {
    match ProjectMcp::read(workdir)? {
        Some(config) => config.register_managed(tools, home).await,
        None => Ok(Vec::new()),
    }
}

pub struct SessionGroup {
    pub project: Option<String>,
    pub current: bool,
    pub entries: Vec<(usize, SessionMeta)>,
}

impl SessionGroup {
    /// 当前项目在前，未记录归属的旧会话在后。组内按分支树顺序展示。
    pub fn from_sessions(sessions: Vec<SessionMeta>, current: Option<&str>) -> Vec<Self> {
        Self::with_pins(sessions, current, |_| false)
    }

    pub fn with_pins(
        sessions: Vec<SessionMeta>,
        current: Option<&str>,
        pinned: impl Fn(&str) -> bool,
    ) -> Vec<Self> {
        let mut groups = group_by_project(sessions);
        if let Some(current) = current {
            groups.sort_by_key(|(key, _)| key.as_deref() != Some(current));
        }
        groups
            .into_iter()
            .map(|(project, items)| Self {
                current: project.is_some() && project.as_deref() == current,
                project,
                entries: SessionTree::with_pins(items, &pinned).into_flattened(),
            })
            .collect()
    }
}

impl crate::AgentService {
    pub fn session_library(&self, workdir: &Path) -> crate::SessionLibrary {
        crate::SessionLibrary::new(self.home.join("sessions"), Some(project_key(workdir)))
            .with_workspace(workdir)
    }

    pub fn session_groups(&self, workdir: Option<&Path>) -> Result<Vec<SessionGroup>> {
        let current = workdir.map(project_key);
        Ok(SessionGroup::from_sessions(
            self.list_sessions()?,
            current.as_deref(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_status_only_observes_explicit_trust_and_changes() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let status = || mcp_status(home.path(), work.path()).unwrap();
        assert_eq!(status(), McpStatus::Absent);
        assert!(trust_mcp(home.path(), work.path()).is_err());
        let path = work.path().join("mcporter.json");
        std::fs::write(&path, r#"{"mcpServers":{}}"#).unwrap();
        assert_eq!(status(), McpStatus::Untrusted);
        assert!(!home.path().join("mcp-trust").exists());
        trust_mcp(home.path(), work.path()).unwrap();
        assert_eq!(status(), McpStatus::Trusted);
        std::fs::write(&path, r#"{"mcpServers":{}} "#).unwrap();
        assert_eq!(status(), McpStatus::Untrusted);
    }
}
