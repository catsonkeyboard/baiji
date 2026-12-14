//! 活动会话的操作边界。历史和工作流由 Harness 独占，计划和思考开关可以在运行中更新。
use crate::{ModelRevision, RuntimeSettings, settings};
use anyhow::Result;
use baiji_agent::{AgentRole, AgentRuntime, SubagentRegistry};
use baiji_ai::{Message, ModelInfo, Provider, ThinkingLevel};
use baiji_harness::{AgentHarness, Session, SessionMeta, TodoStore};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct SessionManager {
    pub(crate) harness: Arc<Mutex<AgentHarness>>,
    runtime: Arc<AgentRuntime>,
    todos: Option<Arc<TodoStore>>,
    model_revision: Arc<std::sync::Mutex<Option<ModelRevision>>>,
    workdir: Option<PathBuf>,
}

pub struct SessionInfo {
    pub meta: SessionMeta,
    pub message_count: usize,
    pub todo_count: usize,
    pub workflow: String,
    pub goal: Option<String>,
    pub experts: bool,
    pub has_spec: bool,
}

impl From<AgentHarness> for SessionManager {
    fn from(harness: AgentHarness) -> Self {
        Self {
            workdir: harness.workdir().map(Path::to_owned),
            runtime: harness.runtime_handle(),
            todos: harness.todo_store(),
            harness: Arc::new(Mutex::new(harness)),
            model_revision: Default::default(),
        }
    }
}

impl SessionManager {
    /// 兼容已有的共享 Harness 调用方。新客户端直接使用 AgentService::prepare。
    pub async fn from_shared(harness: Arc<Mutex<AgentHarness>>) -> Self {
        let state = harness.lock().await;
        let workdir = state.workdir().map(Path::to_owned);
        let runtime = state.runtime_handle();
        let todos = state.todo_store();
        drop(state);
        Self {
            harness,
            workdir,
            runtime,
            todos,
            model_revision: Default::default(),
        }
    }

    /// 跟踪全局配置中模型相关字段的版本，避免旧终端覆盖另一终端刚切换的厂商和密钥。
    pub fn with_model_revision(mut self, revision: ModelRevision) -> Self {
        self.model_revision = Arc::new(std::sync::Mutex::new(Some(revision)));
        self
    }

    pub fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }

    pub fn external_agent_names(&self) -> Vec<String> {
        self.runtime
            .tools()
            .tools()
            .iter()
            .filter(|tool| tool.is_external_agent())
            .map(|tool| tool.name().to_owned())
            .collect()
    }

    pub fn info(&self) -> Option<SessionInfo> {
        let h = self.harness.try_lock().ok()?;
        Some(SessionInfo {
            meta: h.session().meta.clone(),
            message_count: h.session().messages.len(),
            todo_count: h.todos_snapshot().len(),
            workflow: h.workflow_summary(),
            goal: h.goal_objective().map(str::to_owned),
            experts: h.experts_active(),
            has_spec: h.spec_active().is_some(),
        })
    }

    pub async fn id(&self) -> String {
        self.harness.lock().await.session().meta.id.clone()
    }

    pub fn todo_store(&self) -> Option<Arc<TodoStore>> {
        self.todos.clone()
    }

    pub fn template_list(&self) -> Vec<(String, String)> {
        self.harness
            .try_lock()
            .map(|h| h.template_list())
            .unwrap_or_default()
    }

    pub fn plan_mode(&self) -> bool {
        self.runtime.plan_mode()
    }
    pub fn set_plan_mode(&self, on: bool) {
        self.runtime.set_plan_mode(on);
    }
    pub fn thinking(&self) -> Option<ThinkingLevel> {
        self.runtime.thinking()
    }
    pub fn update_thinking(&self, path: &Path, level: Option<ThinkingLevel>) -> Result<()> {
        settings::save_thinking(path, level)?;
        self.runtime.set_thinking(level);
        Ok(())
    }
    pub fn context_budget(&self) -> usize {
        self.runtime.context_budget()
    }
    pub fn provider(&self) -> Arc<dyn Provider> {
        self.runtime.provider()
    }

    /// 先验证候选配置，再保存并切换。模型更新不会与当前请求交错。
    pub fn switch_model(
        &self,
        path: &Path,
        settings: &RuntimeSettings,
        key: settings::KeyUpdate<'_>,
        discovered: &[ModelInfo],
    ) -> Result<()> {
        let config = settings::provider_config(settings)?;
        let vendor = baiji_ai::find_vendor(&settings.vendor)
            .ok_or_else(|| anyhow::anyhow!("unknown vendor"))?;
        let metadata = discovered.iter().find(|m| m.id == config.model);
        let model = crate::models::build_model(vendor, config, metadata)?;
        let mut h = self
            .harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?;
        let mut revision = self.model_revision.lock().unwrap();
        *revision = Some(settings::save(path, settings, key, *revision)?);
        h.apply_model(model.provider, model.provider_config, model.limits);
        Ok(())
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionMeta>> {
        self.harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .list_sessions()
    }

    pub async fn new_session(&self) -> Result<String> {
        self.harness.lock().await.start_new_session()
    }

    pub async fn foreign_history(&self, id: &str) -> Result<Option<Session>> {
        self.harness.lock().await.foreign_history(id)
    }

    pub async fn resume(&self, id: &str) -> Result<Session> {
        let mut h = self.harness.lock().await;
        h.switch_session(id)?;
        Ok(h.session().clone())
    }

    pub async fn branch(&self) -> Result<String> {
        let mut h = self.harness.lock().await;
        h.branch()?;
        Ok(h.session().meta.id.clone())
    }

    pub async fn rewind(&self, turns_back: usize) -> Result<(Session, Option<String>)> {
        let mut h = self.harness.lock().await;
        let dropped = h.branch_rewind(turns_back)?;
        Ok((h.session().clone(), dropped))
    }

    pub async fn compact(&self) -> Result<(usize, Option<String>, Vec<Message>)> {
        let mut h = self.harness.lock().await;
        let (stubbed, summary) = h.try_compact_now().await?;
        Ok((stubbed, summary, h.session().messages.clone()))
    }

    pub async fn history(&self) -> Vec<Message> {
        self.harness.lock().await.session().messages.clone()
    }

    pub fn subagents(&self) -> Vec<AgentRole> {
        self.harness
            .try_lock()
            .map(|h| h.subagent_roles())
            .unwrap_or_default()
    }

    pub fn subagent_dirs(&self) -> Vec<PathBuf> {
        self.harness
            .try_lock()
            .map(|h| h.subagent_dirs())
            .unwrap_or_default()
    }

    pub fn reload_subagents(&self) -> Option<usize> {
        self.harness.try_lock().ok().map(|h| h.subagents_reload())
    }

    pub async fn set_subagents(&self, registry: Arc<SubagentRegistry>) {
        self.harness.lock().await.set_subagents(registry);
    }

    pub async fn set_goal(&self, objective: Option<&str>) {
        let mut h = self.harness.lock().await;
        match objective {
            Some(goal) => h.goal_set(goal),
            None => h.goal_end(),
        }
    }

    pub async fn set_experts(&self, enabled: bool) {
        self.harness.lock().await.experts_set(enabled);
    }

    pub async fn start_spec(&self, slug: &str, description: &str) -> Result<PathBuf> {
        self.harness.lock().await.spec_start(slug, description)
    }

    pub async fn draft_spec(&self, description: &str) -> Result<String> {
        self.harness.lock().await.draft_spec(description)
    }

    pub async fn approve_spec(&self) -> Result<Option<String>> {
        match self.approve_spec_status().await? {
            baiji_harness::SpecApproval::Approved(slug) => Ok(Some(slug)),
            _ => Ok(None),
        }
    }

    pub async fn approve_spec_status(&self) -> Result<baiji_harness::SpecApproval> {
        self.harness.lock().await.spec_approval()
    }

    pub async fn spec_content(&self) -> Option<String> {
        let path = self.harness.lock().await.spec_active()?.path.clone();
        tokio::fs::read_to_string(path).await.ok()
    }

    pub async fn list_specs(&self) -> Vec<String> {
        self.harness.lock().await.spec_list()
    }
    pub async fn end_spec(&self) {
        self.harness.lock().await.spec_end();
    }
}
