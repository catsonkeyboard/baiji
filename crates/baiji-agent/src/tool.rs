//! AgentTool trait 与工具注册表

use anyhow::Result;
use async_trait::async_trait;
use baiji_ai::ToolDefinition;
pub use baiji_ai::ToolStatus;
use serde_json::Value;
use std::sync::Arc;

/// An edit whose exact target and input can be checked again after all
/// approvals. Dropping either future never applies an edit.
pub struct StagedEdit {
    pub target: std::path::PathBuf,
    pub change: crate::PreparedFileChange,
    pub recheck: futures::future::BoxFuture<'static, Result<(), ToolOutput>>,
}

#[async_trait]
pub trait BatchEditor: Send + Sync {
    async fn stage(&self, args: &Value) -> Result<StagedEdit, ToolOutput>;
}

/// 工具执行结果
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// Fixed category for edit metrics, independent of diagnostics and redaction.
    pub edit_issue: Option<crate::EditIssue>,
    pub status: ToolStatus,
    /// 返回给 LLM 的文本内容
    pub content: String,
    /// 是否为错误结果（用于事件与遥测标注）
    pub is_error: bool,
    /// 压缩前的原始字节数（None = 未压缩）。
    /// 工具在截断/压缩输出时填写，用于上下文节省台账。
    pub original_bytes: Option<u64>,
    /// 压缩前的原始 token 估算（启发式：ASCII ~4 字符/token，CJK ~2 字符/token）。
    /// 与 `original_bytes` 同源同条件填写，供台账以 token 口径统计。
    pub original_tokens: Option<u64>,
}

pub use baiji_context::estimate_text_tokens;

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            status: ToolStatus::Success,
            is_error: false,
            edit_issue: None,
            original_bytes: None,
            original_tokens: None,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            status: ToolStatus::Failed,
            is_error: true,
            edit_issue: None,
            original_bytes: None,
            original_tokens: None,
        }
    }

    pub fn with_issue(mut self, issue: crate::EditIssue) -> Self {
        self.edit_issue = Some(issue);
        self
    }

    pub fn with_status(mut self, status: ToolStatus) -> Self {
        self.status = status;
        self.is_error = status.is_error();
        self
    }

    pub fn policy_denied(content: impl Into<String>) -> Self {
        Self::err(content).with_status(ToolStatus::DeniedByPolicy)
    }

    pub fn timed_out(content: impl Into<String>) -> Self {
        Self::err(content).with_status(ToolStatus::TimedOut)
    }

    /// 旧扩展可能只改写 is_error。拒绝和中断原因由执行器决定，正文脱敏不能将其抹掉。
    pub(crate) fn normalized(self, original: ToolStatus) -> Self {
        let status = match original {
            ToolStatus::Success | ToolStatus::Failed => match self.status {
                ToolStatus::Success if self.is_error => ToolStatus::Failed,
                ToolStatus::Failed if !self.is_error => ToolStatus::Success,
                status => status,
            },
            _ => original,
        };
        self.with_status(status)
    }

    pub(crate) fn into_result(self, id: &str) -> baiji_ai::ToolResult {
        baiji_ai::ToolResult {
            tool_call_id: id.to_owned(),
            content: self.content,
            status: Some(self.status),
        }
    }

    /// 标注压缩信息（原始大小）
    pub fn with_original_bytes(mut self, bytes: u64) -> Self {
        self.original_bytes = Some(bytes);
        self
    }

    /// 标注压缩信息（原始 token 估算）
    pub fn with_original_tokens(mut self, tokens: u64) -> Self {
        self.original_tokens = Some(tokens);
        self
    }

    /// 本条结果节省的字节数（未压缩或原始更小时为 0）
    pub fn bytes_saved(&self) -> u64 {
        self.original_bytes
            .unwrap_or(self.content.len() as u64)
            .saturating_sub(self.content.len() as u64)
    }

    /// 本条结果节省的 token 估算（未压缩时为 0）
    pub fn tokens_saved(&self) -> u64 {
        self.original_tokens
            .unwrap_or(estimate_text_tokens(&self.content) as u64)
            .saturating_sub(estimate_text_tokens(&self.content) as u64)
    }
}

/// Agent 工具契约
///
/// 实现 `name` / `description` / `parameters`（JSON Schema）后，
/// 工具会自动暴露给 LLM；`execute` 的返回值作为工具结果回传。
#[async_trait]
pub trait AgentTool: Send + Sync {
    fn name(&self) -> &str;
    /// Whether to expose this tool in a new request. Execution must still
    /// enforce the policy because an older request may already be in flight.
    fn available(&self) -> bool {
        true
    }
    fn description(&self) -> &str;
    /// Opt in only when this summary also covers parameter semantics. The
    /// compact view retains the schema's validation keywords and all enums.
    fn concise_description(&self) -> Option<&str> {
        None
    }
    /// JSON Schema（object 类型）
    fn parameters(&self) -> Value;

    async fn execute(&self, args: Value) -> Result<ToolOutput>;

    /// Verification-only contract. Never fall back to checking formatted tool
    /// output when the tool cannot inspect the complete original stdout.
    async fn execute_json_check(&self, _args: Value, _expected: &Value) -> Result<ToolOutput> {
        Ok(ToolOutput::policy_denied(
            "Raw JSON verification is unavailable",
        ))
    }

    /// Approved specification inputs are delivered on stdin, never as shell arguments.
    async fn execute_case_check(
        &self,
        _args: Value,
        _expected: &Value,
        _input: &[u8],
    ) -> Result<ToolOutput> {
        Ok(ToolOutput::policy_denied(
            "Case verification is unavailable",
        ))
    }

    /// A known faulty runner must return a valid batch distinguishable from
    /// the approved outputs. A crashed runner never counts as a detection.
    async fn execute_mutant_check(
        &self,
        _args: Value,
        _expected: &Value,
        _input: &[u8],
    ) -> Result<ToolOutput> {
        Ok(ToolOutput::policy_denied("Mutation checks unavailable"))
    }

    /// Optional offline syntax check for staged implementations. The preview
    /// has already passed the stage's target and change policy.
    async fn review_syntax(
        &self,
        _target: &std::path::Path,
        _change: Arc<crate::FileChange>,
    ) -> Result<(), ToolOutput> {
        Ok(())
    }

    /// 成功写盘后才运行。取消复查时保留已经完成的写入结果。
    async fn after_file_change(&self, _path: &str) -> Option<String> {
        None
    }

    /// 仅由需要交互确认的文件工具实现。此时 hook 已经处理完毕，尚未获准写盘。
    async fn prepare_file_change(
        &self,
        _args: &Value,
    ) -> Result<Option<crate::PreparedFileChange>, ToolOutput> {
        Ok(None)
    }

    /// Only tools which can stage and revalidate exact replacements opt in.
    fn batch_editor(&self) -> Option<&dyn BatchEditor> {
        None
    }

    /// 只有明确注册的外部代理允许从客户端直接调用，且始终受计划模式限制。
    fn is_external_agent(&self) -> bool {
        false
    }

    /// 是否可与其他并行工具同轮并发执行（如 task 子代理——各自独立上下文，
    /// 并发无共享状态）。默认 false：串行执行（HITL 顺序/副作用确定性）。
    /// 运行时只并发执行连续的独立调用，串行工具和确认操作分隔相邻批次。
    fn parallel(&self) -> bool {
        false
    }

    /// Only the built-in task implementation participates in local job control.
    fn as_subagent(&self) -> Option<&crate::SubagentTool> {
        None
    }

    /// 可选的跨会话配额。等待配额时不占用父运行的并发名额。
    fn parallel_slots(&self, _args: &Value) -> Option<Arc<tokio::sync::Semaphore>> {
        None
    }

    /// 带调度器已取得的许可执行。工具自行实现限流时应复用该许可，避免重复申请。
    async fn execute_with_permit(
        &self,
        args: Value,
        _permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<ToolOutput> {
        self.execute(args).await
    }

    /// 转为 LLM 工具定义
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters: self.parameters(),
        }
    }
}

/// Only visit schema nodes. A property named "description" and literal data
/// inside default/enum are part of the contract and must not be removed.
pub(crate) fn concise_definition(tool: &dyn AgentTool) -> ToolDefinition {
    fn strip(schema: &mut Value) {
        let Some(node) = schema.as_object_mut() else {
            return;
        };
        node.remove("description");
        if let Some(props) = node.get_mut("properties").and_then(Value::as_object_mut) {
            for child in props.values_mut() {
                strip(child);
            }
        }
        if let Some(items) = node.get_mut("items") {
            strip(items);
        }
    }
    let mut def = tool.definition();
    if let Some(summary) = tool.concise_description() {
        def.description = summary.to_owned();
        strip(&mut def.parameters);
    }
    def
}

/// 工具注册表
#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn AgentTool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册工具（同名后注册覆盖先注册：替换旧条目）
    pub fn register(&mut self, tool: Arc<dyn AgentTool>) {
        if let Some(existing) = self.tools.iter_mut().find(|t| t.name() == tool.name()) {
            *existing = tool;
        } else {
            self.tools.push(tool);
        }
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn AgentTool>> {
        self.tools.iter().find(|t| t.name() == name)
    }

    /// 导出为 LLM 工具定义列表（按注册顺序）
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|t| t.definition()).collect()
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }

    /// 全部已注册工具（装配子集用，如子代理的只读工具集）
    pub fn tools(&self) -> &[Arc<dyn AgentTool>] {
        &self.tools
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoTool;

    #[async_trait]
    impl AgentTool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "Echo the input"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _args: Value) -> Result<ToolOutput> {
            Ok(ToolOutput::ok("echo!"))
        }
    }

    #[tokio::test]
    async fn test_registry_register_lookup_and_override() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(EchoTool));

        assert_eq!(registry.len(), 1);
        assert!(registry.get("echo").is_some());
        assert!(registry.get("missing").is_none());
        assert_eq!(registry.names(), vec!["echo"]);

        let defs = registry.definitions();
        assert_eq!(defs[0].name, "echo");
        assert_eq!(defs[0].description, "Echo the input");

        // 同名注册覆盖而非追加
        registry.register(Arc::new(EchoTool));
        assert_eq!(registry.len(), 1);

        let out = registry
            .get("echo")
            .unwrap()
            .execute(Value::Null)
            .await
            .unwrap();
        assert_eq!(out.content, "echo!");
        assert!(!out.is_error);
        assert_eq!(out.bytes_saved(), 0);
    }

    #[test]
    fn test_estimate_text_tokens_mixed() {
        // ASCII ~4 字符/token，非 ASCII ~2 字符/token，+1 常数
        assert_eq!(estimate_text_tokens("abcd"), 2);
        assert_eq!(estimate_text_tokens("你好"), 2);
        assert_eq!(estimate_text_tokens("abcd你好"), 3);
        assert_eq!(estimate_text_tokens(""), 1);
    }

    #[test]
    fn test_tokens_saved_accounting() {
        // ASCII 400 字符 ≈ 101 token；压缩后 40 字符 ≈ 11 token
        let out = ToolOutput::ok("x".repeat(40)).with_original_tokens(101);
        assert_eq!(out.original_tokens, Some(101));
        assert_eq!(out.tokens_saved(), 90);

        // 未标注 = 未压缩 → 0
        let out = ToolOutput::ok("hello");
        assert_eq!(out.original_tokens, None);
        assert_eq!(out.tokens_saved(), 0);

        // 原始更小（异常数据）不产生负数
        let out = ToolOutput::ok("x".repeat(400)).with_original_tokens(5);
        assert_eq!(out.tokens_saved(), 0);
    }

    #[test]
    fn test_bytes_saved_accounting() {
        let out = ToolOutput::ok("0123456789").with_original_bytes(100);
        assert_eq!(out.original_bytes, Some(100));
        assert_eq!(out.bytes_saved(), 90);

        // 原始更小（异常数据）不产生负数
        let out = ToolOutput::ok("0123456789").with_original_bytes(5);
        assert_eq!(out.bytes_saved(), 0);
    }
}
