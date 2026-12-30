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
    pub(crate) router: Option<Arc<crate::routing::Router>>,
    pub(crate) route_choice: Option<crate::routing::Purpose>,
    pub(crate) harness: Arc<Mutex<AgentHarness>>,
    pub(crate) runtime: Arc<AgentRuntime>,
    todos: Option<Arc<TodoStore>>,
    pub(crate) active_config: Option<Arc<crate::AppConfig>>,
    pub(crate) model_revision: Arc<std::sync::Mutex<Option<ModelRevision>>>,
    workdir: Option<PathBuf>,
    lsp: Option<crate::lsp::Manager>,
    changes: Option<crate::changes::ChangeHistory>,
    access: Option<Arc<crate::project::ProjectAccess>>,
    pub(crate) budget: Arc<baiji_agent::TaskBudget>,
    pub(crate) verification: crate::verification::Settings,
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
            changes: None,
            lsp: None,
            access: None,
            budget: Default::default(),
            verification: Default::default(),
            workdir: harness.workdir().map(Path::to_owned),
            runtime: harness.runtime_handle(),
            todos: harness.todo_store(),
            harness: Arc::new(Mutex::new(harness)),
            router: None,
            route_choice: None,
            active_config: None,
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
            changes: None,
            lsp: None,
            access: None,
            budget: Default::default(),
            verification: Default::default(),
            runtime,
            todos,
            router: None,
            route_choice: None,
            active_config: None,
            model_revision: Default::default(),
        }
    }

    /// 跟踪全局配置中模型相关字段的版本，避免旧终端覆盖另一终端刚切换的厂商和密钥。
    pub fn with_model_revision(mut self, revision: ModelRevision) -> Self {
        self.model_revision = Arc::new(std::sync::Mutex::new(Some(revision)));
        self
    }

    pub fn with_task_limits(mut self, limits: baiji_agent::TaskLimits) -> Self {
        self.budget = Arc::new(baiji_agent::TaskBudget::new(limits));
        self
    }

    pub(crate) fn with_project_access(mut self, access: crate::project::ProjectAccess) -> Self {
        self.access = Some(Arc::new(access));
        self
    }
    /// CLI directories are explicitly provided by the user. Desktop extraRoots
    /// may be incidental file access grants and stay out of the system prompt.
    pub async fn expose_project_dirs(&self) {
        if let Some(access) = self.project_access() {
            self.harness
                .lock()
                .await
                .set_additional_roots(&access.extra_roots);
        }
    }

    pub fn project_access(&self) -> Option<&crate::project::ProjectAccess> {
        self.access.as_deref()
    }

    pub fn permissions(&self) -> baiji_agent::permissions::Permissions {
        self.runtime.permissions()
    }

    pub fn required_tools(&self) -> Vec<String> {
        self.runtime.required_tools()
    }

    pub fn task_limits(&self) -> baiji_agent::TaskLimits {
        self.budget.limits()
    }
    pub fn model_activity(
        &self,
    ) -> Option<(baiji_agent::runtime::ModelPhase, std::time::Duration)> {
        self.budget.model_activity()
    }

    pub fn effort(&self) -> baiji_agent::runtime::EffortUsage {
        self.budget.effort()
    }
    pub fn task_usage(&self) -> baiji_agent::TaskUsage {
        self.budget.usage()
    }

    pub(crate) fn with_lsp(mut self, manager: crate::lsp::Manager) -> Self {
        self.lsp = Some(manager);
        self
    }
    pub fn lsp(&self) -> Option<&crate::lsp::Manager> {
        self.lsp.as_ref()
    }

    pub fn with_change_history(mut self, history: crate::changes::ChangeHistory) -> Self {
        self.changes = Some(history);
        self
    }

    pub fn change_history(&self) -> Option<&crate::changes::ChangeHistory> {
        self.changes.as_ref()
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
    pub fn max_response_tokens(&self) -> u32 {
        self.runtime.max_tokens()
    }

    pub fn max_turns(&self) -> u32 {
        self.runtime.max_turns()
    }

    /// Never wait behind a run that could be waiting for a UI approval.
    pub fn context_report(&self) -> Option<baiji_harness::ContextReport> {
        self.harness.try_lock().ok().map(|h| h.context_report())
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
        let plans = self.prepare_routes(settings, None, None)?;
        *revision = Some(settings::save(path, settings, key, *revision)?);
        self.publish_routes(plans);
        h.apply_model(model.provider, model.provider_config, model.limits);
        Ok(())
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionMeta>> {
        self.harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .list_sessions()
    }

    pub fn session_library(&self) -> Result<crate::SessionLibrary> {
        Ok(self
            .harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .session_library())
    }

    pub fn edit_session(&self, id: &str, edit: crate::SessionEdit) -> Result<crate::SessionLabels> {
        self.harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .edit_session(id, edit)
    }

    pub async fn new_session(&self) -> Result<String> {
        let mut h = self.harness.lock().await;
        let id = h.start_new_session()?;
        self.permissions().reset_session();
        Ok(id)
    }

    pub async fn foreign_history(&self, id: &str) -> Result<Option<Session>> {
        self.harness.lock().await.foreign_history(id)
    }

    pub async fn resume(&self, id: &str) -> Result<Session> {
        let mut h = self.harness.lock().await;
        h.switch_session(id)?;
        self.permissions().reset_session();
        Ok(h.session().clone())
    }

    pub async fn branch(&self) -> Result<String> {
        let mut h = self.harness.lock().await;
        h.branch()?;
        self.permissions().reset_session();
        Ok(h.session().meta.id.clone())
    }

    pub async fn rewind(&self, turns_back: usize) -> Result<(Session, Option<String>)> {
        let mut h = self.harness.lock().await;
        let dropped = h.branch_rewind(turns_back)?;
        self.permissions().reset_session();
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

    /// Progress does not need the harness lock held by a running conversation.
    pub fn subagent_runs(&self) -> Option<&crate::subagent_runs::Runs> {
        self.runtime.subagent_tool().map(|t| t.runs())
    }

    pub fn set_subagent_limit(&self, limit: Option<usize>) -> Result<()> {
        let _idle = self
            .harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session busy"))?;
        anyhow::ensure!(
            limit.is_none_or(|n| (1..=8).contains(&n)),
            "invalid concurrency limit"
        );
        self.subagent_runs()
            .ok_or_else(|| anyhow::anyhow!("subagents not available"))?
            .set_limit(limit);
        Ok(())
    }

    pub fn subagent_route_fixed(&self) -> bool {
        self.router
            .as_ref()
            .is_some_and(|r| r.fixed_subagent_route())
    }

    pub fn set_subagent_model(&self, role: Option<&str>, model: Option<&str>) -> Result<()> {
        let _idle = self
            .harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session busy"))?;
        let task = self
            .runtime
            .subagent_tool()
            .ok_or_else(|| anyhow::anyhow!("subagents not available"))?;
        if let Some(name) = role {
            anyhow::ensure!(
                task.registry().and_then(|r| r.find(name)).is_some(),
                "unknown role"
            );
        }
        if let Some(id) = model {
            anyhow::ensure!(
                !self.subagent_route_fixed() && crate::vision::valid_model(id),
                "model override unavailable"
            );
        }
        task.runs().set_model(role, model);
        Ok(())
    }

    pub fn subagents(&self) -> Vec<AgentRole> {
        if let Some(registry) = self.runtime.subagent_tool().and_then(|t| t.registry()) {
            return registry.roles();
        }
        self.harness
            .try_lock()
            .map(|h| h.subagent_roles())
            .unwrap_or_default()
    }

    pub fn subagent_dirs(&self) -> Vec<PathBuf> {
        if let Some(registry) = self.runtime.subagent_tool().and_then(|t| t.registry()) {
            return registry.dirs().to_vec();
        }
        self.harness
            .try_lock()
            .map(|h| h.subagent_dirs())
            .unwrap_or_default()
    }

    pub fn reload_subagents(&self) -> Option<usize> {
        let h = self.harness.try_lock().ok()?;
        let count = h.subagents_reload();
        if let Some(runs) = self.subagent_runs() {
            runs.invalidate_changed_roles(&h.subagent_roles());
        }
        Some(count)
    }

    pub async fn set_subagents(&self, registry: Arc<SubagentRegistry>) {
        self.harness.lock().await.set_subagents(registry);
    }

    pub fn record_turn_limit(&self) -> Result<()> {
        self.harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .record_turn_limit()
    }

    pub fn workflow_snapshot(&self) -> baiji_harness::Workflow {
        self.harness
            .try_lock()
            .map(|h| h.workflow_snapshot())
            .unwrap_or_default()
    }
    pub fn intervene(&self, action: baiji_harness::Intervention, running: bool) -> Result<()> {
        self.harness
            .try_lock()
            .map_err(|_| anyhow::anyhow!("session is busy"))?
            .intervene(action, running)
    }

    pub fn requires_resume(&self) -> bool {
        self.harness.try_lock().is_ok_and(|h| h.requires_resume())
    }

    pub fn task_progress(&self) -> Option<baiji_harness::TaskProgress> {
        self.harness.try_lock().ok()?.task_progress()
    }

    pub async fn continue_task(&self) -> Result<&'static str> {
        self.harness.lock().await.continue_task()
    }

    pub async fn set_goal(&self, objective: Option<&str>) -> Result<()> {
        let mut h = self.harness.lock().await;
        match objective {
            Some(goal) => h.goal_set(goal),
            None => h.goal_end(),
        }
    }

    pub async fn set_experts(&self, enabled: bool) -> Result<()> {
        self.harness.lock().await.experts_set(enabled)
    }

    pub async fn start_spec(&self, slug: &str, description: &str) -> Result<PathBuf> {
        self.harness.lock().await.spec_start(slug, description)
    }

    pub async fn draft_stages(&self, description: &str) -> Result<String> {
        self.harness.lock().await.draft_delivery(description, true)
    }

    pub async fn draft_design(&self, description: &str) -> Result<String> {
        self.harness.lock().await.draft_design(description)
    }

    pub async fn clarify_spec(&self, answer: &str) -> Result<String> {
        self.harness.lock().await.clarify_spec(answer)
    }

    pub async fn review_spec(&self) -> Result<baiji_harness::design::Review> {
        self.harness.lock().await.review_spec()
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

    pub async fn approve_design(&self, digest: &str) -> Result<()> {
        let status = self.harness.lock().await.approve_checked(Some(digest))?;
        anyhow::ensure!(
            matches!(status, baiji_harness::SpecApproval::Approved(_)),
            "no new design available for approval"
        );
        Ok(())
    }

    pub async fn approve_spec_status(&self) -> Result<baiji_harness::SpecApproval> {
        self.harness.lock().await.spec_approval()
    }

    pub async fn spec_content(&self) -> Option<String> {
        self.harness.lock().await.preview_spec().ok()
    }

    pub async fn list_specs(&self) -> Vec<String> {
        self.harness.lock().await.spec_list()
    }
    pub async fn end_spec(&self) -> Result<()> {
        self.harness.lock().await.spec_end()
    }
}
