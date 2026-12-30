//! expand 工具：凭句柄取回被截断的完整工具输出（CCR 可逆压缩）
//!
//! 配合 ExecutionEnv 的内容寻址存储：read/grep/bash 等输出超限截断时，
//! 完整内容 spill 到 `~/.baiji/ctx-store/<project>/<sha256-16>`，标记携带
//! `ctx:<handle>`；LLM 调用本工具即可按需取回（支持 offset/limit 分页）。

use anyhow::Result;
use async_trait::async_trait;
use baiji_agent::{AgentTool, ToolOutput};
use serde_json::Value;
use std::sync::Arc;

use super::text_io;
use crate::env::ExecutionEnv;

pub struct ExpandTool {
    env: Arc<ExecutionEnv>,
}

impl ExpandTool {
    pub fn new(env: Arc<ExecutionEnv>) -> Self {
        Self { env }
    }

    /// 规范化句柄：接受 `ctx:xxxx` 或裸 16 位十六进制
    fn normalize_handle(raw: &str) -> String {
        raw.trim()
            .strip_prefix("ctx:")
            .unwrap_or(raw.trim())
            .to_string()
    }
}

#[async_trait]
impl AgentTool for ExpandTool {
    fn name(&self) -> &str {
        "expand"
    }

    /// 只读取内容寻址存储（写入方是 spill，同句柄内容恒定）：可同轮并发
    fn parallel(&self) -> bool {
        true
    }

    fn concise_description(&self) -> Option<&str> {
        Some("Retrieve stored output by ctx: handle. Offset starts at 1. Limit counts lines.")
    }

    fn description(&self) -> &str {
        "Retrieve the FULL content of a previously truncated tool output by its handle \
         (the `ctx:...` value from a [truncated] marker). Supports offset/limit paging."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": "Handle from a truncation marker, e.g. 'ctx:0123abcdef012345'"},
                "offset": {"type": "integer", "description": "Starting line number (1-based, optional)"},
                "limit": {"type": "integer", "description": "Maximum number of lines to return (optional)"}
            },
            "required": ["handle"]
        })
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        let Some(raw) = args["handle"].as_str() else {
            return Ok(ToolOutput::err(
                "[Error] missing required argument 'handle'",
            ));
        };
        let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
        let limit = args["limit"].as_u64().map(|l| l as usize);

        let handle = Self::normalize_handle(raw);
        let env = self.env.clone();
        let result = text_io::blocking(move |cancel| {
            let store = env
                .ctx_store()
                .ok_or_else(|| anyhow::anyhow!("ctx store not configured"))?;
            let file = baiji_context::open_stored(store, &handle)?;
            let mut preview = text_io::Preview::new(env.max_output_bytes);
            let mut previous = None;
            let mut pending_cr = false;
            text_io::page(file, offset, limit, cancel, |number, part| {
                if previous != Some(number) {
                    if previous.is_some() {
                        preview.push("\n");
                    }
                    preview.push(&format!("{number}\t"));
                    previous = Some(number);
                }
                // CRLF 可能正好跨块。独立的 CR 与 str::lines 一样保留。
                if pending_cr && !part.starts_with('\n') {
                    preview.push("\r");
                }
                pending_cr = part.ends_with('\r');
                let text = part
                    .strip_suffix("\r\n")
                    .or_else(|| part.strip_suffix(['\r', '\n']))
                    .unwrap_or(part);
                preview.push(text);
            })?;
            if pending_cr {
                preview.push("\r");
            }
            // 源句柄已经包含全文，不把带行号的结果再次写成另一份文件。
            Ok(preview.finish(Some(&handle)))
        })
        .await;
        Ok(result.unwrap_or_else(|e| ToolOutput::err(format!("[Error] {e}"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_expand_roundtrip_with_paging() {
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(ExecutionEnv::new(".").with_ctx_store(dir.path()));
        let content = (1..=20).map(|i| format!("line-{i}\n")).collect::<String>();
        let handle = env.spill(&content).unwrap();

        let tool = ExpandTool::new(env);

        // ctx: 前缀或裸句柄均可
        let out = tool
            .execute(serde_json::json!({"handle": format!("ctx:{handle}")}))
            .await
            .unwrap();
        assert!(out.content.contains("1\tline-1"));
        assert!(out.content.contains("20\tline-20"));

        let out = tool
            .execute(serde_json::json!({"handle": handle, "offset": 5, "limit": 2}))
            .await
            .unwrap();
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(lines[0], "5\tline-5");
        assert_eq!(lines[1], "6\tline-6");
    }

    #[tokio::test]
    async fn repeated_large_expansion_keeps_original_handle_and_exact_line_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{}\r\n\n猫\r\nlast\r", "x".repeat(65535));
        let env = Arc::new(
            ExecutionEnv::new(".")
                .with_max_output_bytes(64)
                .with_ctx_store(dir.path()),
        );
        let id = env.spill(&text).unwrap();
        let tool = ExpandTool::new(env);
        for _ in 0..2 {
            let out = tool
                .execute(serde_json::json!({"handle":id}))
                .await
                .unwrap();
            assert!(out.content.contains(&format!("ctx:{id}")));
            let expected = text
                .lines()
                .enumerate()
                .map(|(i, line)| format!("{}\t{line}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(out.original_bytes, Some(expected.len() as u64));
            assert_eq!(
                out.original_tokens,
                Some(baiji_agent::estimate_text_tokens(&expected) as u64)
            );
        }
        let out = tool
            .execute(serde_json::json!({"handle":id,"offset":2}))
            .await
            .unwrap();
        assert_eq!(out.content, "2\t\n3\t猫\n4\tlast\r");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn test_expand_bad_handle() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ExpandTool::new(Arc::new(ExecutionEnv::new(".").with_ctx_store(dir.path())));

        let out = tool
            .execute(serde_json::json!({"handle": "../etc/passwd"}))
            .await
            .unwrap();
        assert!(out.is_error);

        let out = tool
            .execute(serde_json::json!({"handle": "ffffffffffffffff"}))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no stored content"));

        let out = tool.execute(serde_json::json!({})).await.unwrap();
        assert!(out.is_error);
    }

    #[tokio::test]
    async fn test_expand_without_store() {
        let tool = ExpandTool::new(Arc::new(ExecutionEnv::new(".")));
        let out = tool
            .execute(serde_json::json!({"handle": "0123456789abcdef"}))
            .await
            .unwrap();
        assert!(out.is_error);
    }
}
