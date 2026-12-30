//! write 工具：写入文件（自动创建父目录）

use anyhow::Result;
use async_trait::async_trait;
use baiji_agent::{AgentTool, ToolOutput};
use serde_json::Value;
use std::sync::Arc;
use tokio::fs;

use crate::env::ExecutionEnv;

pub struct WriteTool {
    env: Arc<ExecutionEnv>,
}

impl WriteTool {
    pub fn new(env: Arc<ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[async_trait]
impl AgentTool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn concise_description(&self) -> Option<&str> {
        Some(
            "Create or overwrite a whole file, including parents. Set expected_revision from versioned read or 'absent' for create-only.",
        )
    }

    fn description(&self) -> &str {
        "Write content to a file, creating it (and parent directories) if needed. \
         Overwrites existing content."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "expected_revision": {"type":"string","description":"Only modify the exact file version returned by read mode=versioned, or use absent for create-only."},
                "path": {"type": "string", "description": "File path to write"},
                "content": {"type": "string", "description": "Full content to write"}
            },
            "required": ["path", "content"]
        })
    }

    async fn review_syntax(
        &self,
        target: &std::path::Path,
        change: Arc<baiji_agent::FileChange>,
    ) -> Result<(), ToolOutput> {
        super::change::review_syntax(target, change).await
    }

    async fn after_file_change(&self, path: &str) -> Option<String> {
        let feedback = self.env.lsp.as_ref()?.after_edit(path).await?;
        Some(self.env.truncate_output(&feedback))
    }

    async fn prepare_file_change(
        &self,
        args: &Value,
    ) -> Result<Option<baiji_agent::PreparedFileChange>, ToolOutput> {
        let content = args["content"]
            .as_str()
            .ok_or_else(|| ToolOutput::err("[Error] missing required argument 'content'"))?;
        let snapshot = super::change::Snapshot::read(&self.env, args).await?;
        let message = format!(
            "Wrote {} bytes to {}",
            content.len(),
            snapshot.target.display()
        );
        snapshot.prepare(content.to_owned(), None, message)
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        // Auto-approved calls also need an exact before-image when tracking.
        if self.env.tracking_changes() || args.get("expected_revision").is_some() {
            match self.prepare_file_change(&args).await {
                Ok(Some(prepared)) => return Ok(prepared.apply.await),
                Err(error) => return Ok(error),
                Ok(None) => unreachable!("built-in file change always prepares a snapshot"),
            }
        }
        let Some(path) = args["path"].as_str() else {
            return Ok(ToolOutput::err("[Error] missing required argument 'path'"));
        };
        let Some(content) = args["content"].as_str() else {
            return Ok(ToolOutput::err(
                "[Error] missing required argument 'content'",
            ));
        };

        let resolved = match self.env.resolve_path(path) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::policy_denied(format!("[Policy denied] {e}"))),
        };

        if let Some(parent) = resolved.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = fs::create_dir_all(parent).await
        {
            return Ok(ToolOutput::err(format!(
                "[Error] creating directories for '{}': {e}",
                resolved.display()
            )));
        }

        let bytes = content.len();
        match crate::env::atomic_write(&resolved, content.as_bytes()).await {
            Ok(()) => Ok(ToolOutput::ok(format!(
                "Wrote {} bytes to {}",
                bytes,
                resolved.display()
            ))),
            Err(e) => Ok(ToolOutput::err(format!(
                "[Error] writing '{}': {e}",
                resolved.display()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_write_creates_nested_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let tool = WriteTool::new(Arc::new(ExecutionEnv::new(dir.path())));

        let out = tool
            .execute(serde_json::json!({"path": "src/deep/mod.rs", "content": "fn a() {}"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(
            fs::read_to_string(dir.path().join("src/deep/mod.rs"))
                .await
                .unwrap(),
            "fn a() {}"
        );

        // 覆盖
        tool.execute(serde_json::json!({"path": "src/deep/mod.rs", "content": "fn b() {}"}))
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("src/deep/mod.rs"))
                .await
                .unwrap(),
            "fn b() {}"
        );
    }

    #[tokio::test]
    async fn test_write_policy_denied() {
        let dir = tempfile::tempdir().unwrap();
        let tool = WriteTool::new(Arc::new(ExecutionEnv::new(dir.path())));

        let out = tool
            .execute(serde_json::json!({"path": "/etc/cron.d/evil", "content": "x"}))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("[Policy denied]"));
    }
}
