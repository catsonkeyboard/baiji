//! Global-only, explicit task routing. Profiles remain raw until a rule
//! actually references one. No destination is inferred from a user prompt.
mod chain;
mod plan;
#[cfg(test)]
mod tests;
use crate::{RuntimeSettings, SessionManager, models::ModelSetup, profiles::Profiles};
use anyhow::{Context, Result, ensure};
use baiji_ai::Provider;
pub(crate) use chain::Health;
use chain::{Chain, Meter};
use plan::Plans;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

#[derive(Clone, Copy, Default, Eq, PartialEq, Ord, PartialOrd, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Chat,
    #[default]
    Coding,
    Architecture,
    Vision,
    Summary,
    Subagent,
    Review,
}
impl Purpose {
    pub const ALL: [Self; 7] = [
        Self::Chat,
        Self::Coding,
        Self::Architecture,
        Self::Vision,
        Self::Summary,
        Self::Subagent,
        Self::Review,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Coding => "coding",
            Self::Architecture => "architecture",
            Self::Vision => "vision",
            Self::Summary => "summary",
            Self::Subagent => "subagent",
            Self::Review => "review",
        }
    }
    pub fn parse_task(s: &str) -> Option<Self> {
        [Self::Chat, Self::Coding, Self::Architecture]
            .into_iter()
            .find(|p| p.name() == s)
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Target {
    profile: Option<String>,
    model: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Rule {
    primary: Option<Target>,
    fallbacks: Vec<Target>,
    max_output_tokens: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    default_task: Purpose,
    allow_cross_provider: bool,
    cooldown_secs: u64,
    first_response_timeout_secs: u64,
    max_requests_per_task: u32,
    max_output_tokens: Option<u32>,
    routes: BTreeMap<Purpose, Rule>,
    #[serde(skip)]
    profiles: Option<Arc<Profiles>>,
    #[serde(skip)]
    pub pin_model: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            default_task: Purpose::Coding,
            allow_cross_provider: false,
            cooldown_secs: 60,
            first_response_timeout_secs: 0,
            max_requests_per_task: 0,
            max_output_tokens: None,
            routes: Default::default(),
            profiles: None,
            pin_model: false,
        }
    }
}
impl Settings {
    pub(crate) fn parse(raw: Option<Value>, profiles: Option<Value>) -> Result<Self> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        ensure!(raw.is_object(), "routing must be a global JSON object");
        if let Some(routes) = raw.get("routes") {
            for rule in routes
                .as_object()
                .context("routing.routes must be an object")?
                .values()
            {
                ensure!(
                    rule.is_object()
                        && rule
                            .get("primary")
                            .is_none_or(|x| x.is_null() || x.is_object())
                        && rule.get("fallbacks").is_none_or(|x| x
                            .as_array()
                            .is_some_and(|list| list.iter().all(Value::is_object))),
                    "expected named routing fields"
                );
            }
        }
        let mut cfg: Self = serde_json::from_value(raw)
            .ok()
            .context("invalid routing settings or task name")?;
        ensure!(
            Purpose::parse_task(cfg.default_task.name()).is_some(),
            "invalid routing.default_task"
        );
        ensure!(
            cfg.cooldown_secs <= 3600
                && cfg.first_response_timeout_secs <= 600
                && cfg.max_output_tokens != Some(0),
            "invalid routing limits"
        );
        for rule in cfg.routes.values() {
            ensure!(
                rule.fallbacks.len() <= 3 && rule.max_output_tokens != Some(0),
                "invalid route limits"
            );
            let mut seen = std::collections::HashSet::new();
            for t in rule.primary.iter().chain(&rule.fallbacks) {
                ensure!(
                    seen.insert((&t.profile, &t.model)),
                    "duplicate routing destination"
                );
                ensure!(
                    t.model.is_some() || t.profile.is_some(),
                    "route target requires a profile or model"
                );
                ensure!(
                    t.model.as_deref().is_none_or(crate::vision::valid_model)
                        && t.profile.as_deref().is_none_or(|n| !n.is_empty()
                            && n.len() <= 48
                            && n.chars()
                                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))),
                    "invalid route target"
                );
            }
        }
        if cfg.enabled()
            && let Some(profiles) = profiles
        {
            cfg.profiles = Some(Arc::new(
                serde_json::from_value(profiles)
                    .ok()
                    .context("invalid model profiles")?,
            ));
        }
        let current = cfg.profiles.as_ref().map_or("main", |p| p.active.as_str());
        for rule in cfg.routes.values() {
            for target in rule.primary.iter().chain(&rule.fallbacks) {
                if let Some(name) = target
                    .profile
                    .as_ref()
                    .filter(|name| name.as_str() != current)
                {
                    ensure!(
                        cfg.allow_cross_provider,
                        "routing to another profile requires global routing.allow_cross_provider"
                    );
                    cfg.profiles
                        .as_ref()
                        .context("missing routing profile")?
                        .target(name, target.model.as_deref())
                        .ok()
                        .context("invalid routing profile, model or credential")?;
                }
            }
        }
        Ok(cfg)
    }
    pub fn vision_primary(&self) -> bool {
        !self.pin_model
            && self
                .routes
                .get(&Purpose::Vision)
                .is_some_and(|r| r.primary.is_some())
    }
    fn enabled(&self) -> bool {
        !self.routes.is_empty()
            || self.max_requests_per_task > 0
            || self.max_output_tokens.is_some()
            || self.first_response_timeout_secs > 0
            || self.default_task != Purpose::Coding
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Destination {
    pub vendor: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}
#[derive(Debug, Clone, Serialize, Default)]
pub struct Report {
    pub purpose: Purpose,
    pub requests: u32,
    pub limit: u32,
    pub fallbacks: u32,
    pub last_failure: Option<&'static str>,
    pub selected: Option<Destination>,
    pub by_purpose: BTreeMap<Purpose, u32>,
}
pub struct RouteInfo {
    pub purpose: Purpose,
    pub targets: Vec<(Destination, u64)>,
    pub output_limit: Option<u32>,
}
pub struct Status {
    pub default_task: Purpose,
    pub cross_provider: bool,
    pub limit: u32,
    pub routes: Vec<RouteInfo>,
    pub report: Report,
    pub side: Option<Report>,
}

pub(crate) struct Router {
    plans: RwLock<Plans>,
    health: Health,
    task: RwLock<(Meter, Option<ModelSetup>)>,
    last_side: RwLock<Option<Meter>>,
}

impl Router {
    pub(crate) fn create(
        config: &crate::AppConfig,
        base: &ModelSetup,
        settings: &RuntimeSettings,
        health: Health,
    ) -> Result<Option<Arc<Self>>> {
        if !config.routing.enabled() {
            return Ok(None);
        }
        let plans = Plans::build(
            config.routing.clone(),
            settings.clone(),
            base.clone(),
            config.vision_model().map(str::to_owned),
            config.max_tokens.unwrap_or(8192).max(1),
        )?;
        Ok(Some(Arc::new(Self {
            plans: RwLock::new(plans),
            health,
            task: RwLock::new((
                Meter::new(
                    config.routing.default_task,
                    config.routing.max_requests_per_task,
                ),
                None,
            )),
            last_side: Default::default(),
        })))
    }
    pub(crate) fn fixed_subagent_route(&self) -> bool {
        self.plans
            .read()
            .unwrap()
            .cfg
            .routes
            .contains_key(&Purpose::Subagent)
    }
    fn meter(&self) -> Meter {
        self.task.read().unwrap().0.clone()
    }
    fn chain(&self, p: Purpose, meter: Meter) -> Chain {
        self.plans
            .read()
            .unwrap()
            .chain(p, self.health.clone(), meter)
    }
    fn side(&self, p: Purpose) -> Arc<dyn Provider> {
        let meter = Meter::new(p, self.plans.read().unwrap().cfg.max_requests_per_task);

        *self.last_side.write().unwrap() = Some(meter.clone());
        Arc::new(self.chain(p, meter))
    }
    pub(crate) fn begin(
        &self,
        p: Purpose,
        followup: bool,
        manual: Option<ModelSetup>,
    ) -> Result<ModelSetup> {
        let plans = self.plans.read().unwrap();
        if !followup {
            // An old stream can still hold a meter while it is being cancelled.
            // Never reset the old meter in place.
            *self.task.write().unwrap() = (Meter::new(p, plans.cfg.max_requests_per_task), manual);
        }
        let (meter, manual) = self.task.read().unwrap().clone();
        let task = meter.snapshot().purpose;
        let chain = if let Some(model) = manual {
            plans.pinned(task, model, self.health.clone(), meter)
        } else {
            ensure!(
                task != Purpose::Vision || plans.has_vision,
                "no vision route"
            );
            plans.chain(task, self.health.clone(), meter)
        };
        Ok(chain.setup())
    }
}

impl baiji_agent::AuxiliaryRouting for Router {
    fn summary(&self) -> Arc<dyn Provider> {
        Arc::new(self.chain(Purpose::Summary, self.meter()))
    }
    fn subagent(&self, role: Option<&str>) -> baiji_agent::RoleModel {
        let plans = self.plans.read().unwrap();
        let mut chain = plans.chain(Purpose::Subagent, self.health.clone(), self.meter());
        // Preserve ordinary same-route role overrides unless a global
        // subagent route has been explicitly chosen.
        if !plans.cfg.routes.contains_key(&Purpose::Subagent)
            && let Some(id) = role.filter(|m| crate::vision::valid_model(m))
            && let Ok(model) = plans.role_model(id)
        {
            chain = plans.pinned(Purpose::Subagent, model, self.health.clone(), self.meter());
        }
        let setup = chain.setup();
        baiji_agent::RoleModel {
            provider: setup.provider,
            max_tokens: setup
                .limits
                .max_output_tokens
                .unwrap_or(u32::MAX as u64)
                .min(plans.requested as u64) as u32,
            context_length: setup.limits.context_length,
        }
    }
}

impl SessionManager {
    pub(crate) fn with_router(mut self, router: Option<Arc<Router>>) -> Self {
        if let Some(r) = &router {
            self.runtime.model_handle().set_routing(r.clone());
        }
        self.router = router;
        self
    }

    pub fn set_route(&mut self, choice: Option<Purpose>) -> Result<()> {
        ensure!(
            choice.is_none_or(|p| Purpose::parse_task(p.name()).is_some()),
            "invalid conversation route"
        );
        self.route_choice = choice;
        Ok(())
    }

    pub fn route_purpose(&self, images: bool) -> Purpose {
        if images {
            return Purpose::Vision;
        }
        self.route_choice.unwrap_or_else(|| {
            if self.plan_mode() {
                Purpose::Architecture
            } else {
                self.router.as_ref().map_or(Purpose::Coding, |r| {
                    r.plans.read().unwrap().cfg.default_task
                })
            }
        })
    }
    pub fn routing_report(&self) -> Option<Report> {
        self.router.as_ref().map(|r| r.meter().snapshot())
    }
    pub fn routing_status(&self) -> Option<Status> {
        let r = self.router.as_ref()?;
        let plans = r.plans.read().unwrap();
        Some(Status {
            default_task: plans.cfg.default_task,
            cross_provider: plans.cfg.allow_cross_provider,
            routes: plans.info(&r.health),
            limit: plans.cfg.max_requests_per_task,
            report: r.meter().snapshot(),
            side: r.last_side.read().unwrap().as_ref().map(Meter::snapshot),
        })
    }
    pub fn route_destination(&self, p: Purpose) -> Option<Destination> {
        let router = self.router.as_ref()?;
        let plans = router.plans.read().unwrap();
        if p == Purpose::Vision && !plans.has_vision {
            return None;
        }
        Some(plans.primary(p))
    }
    pub(crate) fn auxiliary_provider(&self, p: Purpose) -> Arc<dyn Provider> {
        self.router
            .as_ref()
            .map_or_else(|| self.provider(), |r| r.side(p))
    }
}
