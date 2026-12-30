//! 终端、一次性命令和常驻客户端共用的应用层。客户端负责输入、显示和审批交互。
mod assemble;
pub mod config;
mod config_file;
pub mod evaluation;
pub mod git;
pub mod knowledge;
pub mod memory;
pub mod models;
pub mod preferences;
pub mod profiles;
pub mod project;
pub mod projects;
pub mod redact;
pub mod references;
mod registry;
pub mod routing;
mod run;
mod session;
pub mod settings;
pub mod setup;
pub mod side_question;
pub mod skills;
pub mod usage;
pub mod verification;
pub mod vision;

pub use assemble::{AssembleOptions, SessionNotFound};
pub use baiji_agent::subagent::runs as subagent_runs;
pub use baiji_harness::design;
pub use baiji_harness::persist::SessionConflict;
pub use baiji_harness::{
    Intervention, SessionCatalog, SessionEdit, SessionLabels, SessionLibrary, SessionSummary,
    TaskBlock, TaskProgress, TaskStatus, VerificationSummary,
};
pub use baiji_tools::tools::{JobRegistry, jobs::JobState};
pub use baiji_tools::{changes, lsp};
pub use config::AppConfig;
pub use config_file::{ConfigConflict, ModelRevision};
pub use models::ModelManager;
pub use project::SessionGroup;
pub use registry::{RunLease, RunManager, StartError};
pub use run::{Continuation, RunControl, RunRequest, RunSummary, SessionAction};
pub use session::{SessionInfo, SessionManager};
pub use settings::{AutoContinueConfig, RuntimeSettings};

use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;

pub struct AgentService {
    home: PathBuf,
    models: ModelManager,
    health: routing::Health,
    shared: SharedResources,
}

pub(crate) struct SharedResources {
    subagent_slots: Arc<tokio::sync::Semaphore>,
    search: Arc<baiji_tools::SearchCache>,
}

impl Default for SharedResources {
    fn default() -> Self {
        Self {
            subagent_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            search: Arc::default(),
        }
    }
}

pub struct PreparedSession {
    pub session: SessionManager,
    pub settings: RuntimeSettings,
    pub jobs: Arc<JobRegistry>,
}

impl AgentService {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            models: ModelManager::default(),
            health: Default::default(),
            shared: SharedResources::default(),
        }
    }

    pub fn with_subagent_limit(mut self, limit: usize) -> Self {
        self.shared.subagent_slots = Arc::new(tokio::sync::Semaphore::new(
            limit.clamp(1, tokio::sync::Semaphore::MAX_PERMITS),
        ));
        self
    }

    pub fn models(&self) -> &ModelManager {
        &self.models
    }

    pub fn list_sessions(&self) -> Result<Vec<baiji_harness::SessionMeta>> {
        baiji_harness::JsonlStore::list_in(&self.home.join("sessions"))
    }

    /// 取消时不再发现模型、创建工具或启动项目进程。
    pub fn cancelled_session(&self, workdir: &std::path::Path, id: Option<&str>) -> Result<String> {
        let store = baiji_harness::JsonlStore::new(self.home.join("sessions"));
        let project = baiji_harness::project_key(workdir);
        if let Some(id) = id {
            if !store.exists(id) {
                return Err(SessionNotFound(id.to_owned()).into());
            }
            store.check_project(id, &project)?;
            return Ok(id.to_owned());
        }
        store.empty_session(project)
    }

    /// 先校验会话，再选模型并装配工具。每次按调用方传入的有效配置创建独立会话环境。
    pub async fn prepare(
        &self,
        config: &AppConfig,
        approver: Arc<dyn baiji_agent::Approver>,
        options: AssembleOptions,
        has_images: bool,
    ) -> Result<PreparedSession> {
        self.prepare_cancellable(
            config,
            approver,
            options,
            has_images,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
    }

    /// 常驻客户端的准备也接受取消信号，避免等待模型发现或启动后续工具。
    pub async fn prepare_cancellable(
        &self,
        config: &AppConfig,
        approver: Arc<dyn baiji_agent::Approver>,
        options: AssembleOptions,
        has_images: bool,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<PreparedSession> {
        anyhow::ensure!(!cancel.is_cancelled(), "preparation cancelled");
        assemble::check_session(&self.home.join("sessions"), &options)?;
        let cfg = models::config_for_run(config, has_images).map_err(anyhow::Error::msg)?;
        let model = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("preparation cancelled"),
            result = self.models.resolve(&cfg) => result?,
        };
        let settings = RuntimeSettings {
            vendor: model.vendor.id.to_owned(),
            endpoint: cfg.endpoint.clone(),
            base_url: cfg.base_url.clone(),
            protocol: cfg.protocol.clone(),
            model: Some(model.provider_config.model.clone()),
            api_key: model.provider_config.api_key.clone(),
            thinking: cfg
                .thinking
                .as_deref()
                .and_then(baiji_ai::ThinkingLevel::parse),
            external_agents: cfg.external_agents.clone().unwrap_or_default(),
        };
        let router = routing::Router::create(&cfg, &model, &settings, self.health.clone())?;
        let built = assemble::assemble(
            &cfg,
            &model,
            &self.home,
            approver,
            &self.shared,
            cancel,
            options,
        )
        .await?;
        Ok(PreparedSession {
            session: SessionManager::from(built.harness)
                .with_router(router)
                .with_lsp(built.lsp)
                .with_change_history(built.changes)
                .with_project_access(built.access)
                .with_task_limits(baiji_agent::TaskLimits {
                    tokens: cfg.policy.max_task_tokens,
                    repeated_batches: cfg.policy.repeated_tool_limit,
                    stagnant_turns: cfg.policy.no_progress_limit,
                }),
            settings,
            jobs: built.job_registry,
        })
    }
}
