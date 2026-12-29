//! Read-only extension inventory and local session actions. Browsing never
//! registers plugins, starts servers, runs hooks, or changes project trust.
use crate::{
    SessionManager,
    config::{self, SkillsConfig},
    config_file,
    project::{ProjectAccess, ServerStatus},
};
use baiji_extensions::mcp::{ProjectMcp, display};
pub use baiji_extensions::{PluginInfo, mcp::ToolInfo};
use baiji_harness::skills::{Catalog, Registry};
pub use baiji_harness::skills::{ChangeError, Listing, Outcome, Problem, Source, Status, Summary};
use serde::Serialize;
use std::path::Path;

pub(crate) fn discover(home: &Path, root: &Path) -> Catalog {
    Catalog::discover(&[home.join("skills"), root.join(".baiji/skills")])
}

fn policy(home: &Path, root: &Path) -> anyhow::Result<SkillsConfig> {
    // Read only skill settings, even if no provider has been configured yet.
    let mut raw = serde_json::json!({});
    for path in [home.join("config.json"), root.join(".baiji/config.json")] {
        if !path.try_exists()? {
            continue;
        }
        let value = config_file::read(&path)?;
        anyhow::ensure!(value.is_object(), "invalid settings");
        if let Some(mut layer) = value.get("skills").cloned() {
            config_file::expand_values(&mut layer);
            raw = config::deep_merge(raw, layer);
        }
    }
    let mut cfg: SkillsConfig = serde_json::from_value(raw)?;
    if let Some(on) = config::switch_override("BAIJI_SKILLS") {
        cfg.enabled = on;
    }
    Ok(cfg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Trusted,
    Untrusted,
    Absent,
    Invalid,
}

#[derive(Debug, Serialize)]
pub struct McpReview {
    pub state: ServiceState,
    pub servers: Vec<String>,
}

fn review(home: &Path, root: &Path) -> McpReview {
    let read = || -> anyhow::Result<McpReview> {
        let Some(mcp) = ProjectMcp::read(root)? else {
            return Ok(McpReview {
                state: ServiceState::Absent,
                servers: vec![],
            });
        };
        let state = if mcp.check_trust(home)? {
            ServiceState::Trusted
        } else {
            ServiceState::Untrusted
        };
        let servers = mcp.names()?.iter().map(|s| display(s, 128)).collect();
        Ok(McpReview { state, servers })
    };
    read().unwrap_or(McpReview {
        state: ServiceState::Invalid,
        servers: vec![],
    })
}

#[derive(Debug, Serialize)]
pub struct Inspection {
    #[serde(flatten)]
    pub skills: Listing,
    pub mcp: McpReview,
}
pub fn inspect(home: &Path, root: &Path) -> anyhow::Result<Inspection> {
    let cfg = policy(home, root).map_err(|_| {
        anyhow::anyhow!("Invalid skill settings. Check global and project configuration.")
    })?;
    let skills = Registry::new(discover(home, root), cfg.enabled, &cfg.disabled).listing();
    Ok(Inspection {
        skills,
        mcp: review(home, root),
    })
}

pub struct Service {
    pub name: String,
    pub status: ServerStatus,
    pub tools: Vec<ToolInfo>,
    pub skipped: usize,
}
pub struct Extensions {
    pub skills: Listing,
    pub plugins: Vec<PluginInfo>,
    pub hooks: usize,
    pub mcp: McpReview,
    pub servers: Vec<Service>,
    pub plan: bool,
    pub skipped_for_plan: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Busy,
    Unavailable,
    Config,
    Missing,
    ConfiguredOff,
}
impl ProjectAccess {
    fn snapshot(&self, plan: bool) -> Extensions {
        let mcp = review(&self.home, &self.workdir);
        let servers = self
            .servers
            .iter()
            .map(|s| Service {
                name: display(&s.name, 128),
                status: s.status(),
                tools: s.catalog.clone(),
                skipped: s.skipped,
            })
            .collect();
        Extensions {
            skills: self.skills.listing(),
            plugins: self.plugins.clone(),
            hooks: self.hooks,
            mcp,
            servers,
            plan,
            skipped_for_plan: self.skipped_for_plan,
        }
    }
}

impl SessionManager {
    pub(crate) fn refresh_skill_settings(&self, cfg: &mut SkillsConfig) {
        if let Some(access) = self.project_access() {
            (cfg.enabled, cfg.disabled) = access.skills.effective_policy();
        }
    }

    pub fn extensions(&self) -> Result<Extensions, Error> {
        let access = self.project_access().ok_or(Error::Unavailable)?;
        Ok(access.snapshot(self.plan_mode()))
    }
    pub fn set_skill_enabled(&self, name: &str, enabled: bool) -> Result<Listing, Error> {
        let _idle = self.harness.try_lock().map_err(|_| Error::Busy)?;
        let access = self.project_access().ok_or(Error::Unavailable)?;
        access
            .skills
            .set_enabled(name, enabled)
            .map_err(|e| match e {
                ChangeError::Missing => Error::Missing,
                ChangeError::ConfiguredOff => Error::ConfiguredOff,
            })?;
        Ok(access.skills.listing())
    }

    pub async fn reload_skills(&self) -> Result<Listing, Error> {
        // A cancelled worker only builds a candidate. Publishing happens here
        // with the same idle session lock that excludes a running prompt.
        let _idle = self.harness.try_lock().map_err(|_| Error::Busy)?;
        let access = self.project_access().ok_or(Error::Unavailable)?;
        let (home, root) = (access.home.clone(), access.workdir.clone());
        let (catalog, policy) = tokio::task::spawn_blocking(move || {
            let cfg = policy(&home, &root).map_err(|_| Error::Config)?;
            Ok::<_, Error>((discover(&home, &root), cfg))
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        access
            .skills
            .replace(catalog, policy.enabled, &policy.disabled);
        Ok(access.skills.listing())
    }
}
