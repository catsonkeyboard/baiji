//! 项目级操作。命令行、诊断和运行时装配从同一入口读取 MCP 快照。
use anyhow::{Context, Result};
use baiji_extensions::mcp::ProjectMcp;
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

pub(crate) async fn register_mcp(
    home: &Path,
    workdir: &Path,
    tools: &mut baiji_agent::ToolRegistry,
) -> Result<usize> {
    match ProjectMcp::read(workdir)? {
        Some(config) => config.register(tools, home).await,
        None => Ok(0),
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
        let mut groups = group_by_project(sessions);
        if let Some(current) = current {
            groups.sort_by_key(|(key, _)| key.as_deref() != Some(current));
        }
        groups
            .into_iter()
            .map(|(project, items)| Self {
                current: project.is_some() && project.as_deref() == current,
                project,
                entries: SessionTree::from_metas(items).into_flattened(),
            })
            .collect()
    }
}

impl crate::AgentService {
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
