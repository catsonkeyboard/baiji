use super::chain::Candidate;
use super::*;
use crate::{models, settings};

// Compiled from one reviewed global snapshot. No file I/O or discovery during failover.
pub(crate) struct Plans {
    pub(super) cfg: Settings,
    active: RuntimeSettings,
    base: ModelSetup,
    vision: Option<String>,
    pub(super) requested: u32,
    pub(super) has_vision: bool,
    routes: BTreeMap<Purpose, Vec<Candidate>>,
}
impl Plans {
    pub(super) fn build(
        cfg: Settings,
        active: RuntimeSettings,
        base: ModelSetup,
        vision: Option<String>,
        requested: u32,
    ) -> Result<Self> {
        let mut plans = Self {
            cfg,
            active,
            base,
            vision,
            requested,
            has_vision: false,
            routes: BTreeMap::new(),
        };
        for p in Purpose::ALL {
            let rule = plans.cfg.routes.get(&p).cloned().unwrap_or_default();
            let pinned = plans.cfg.pin_model
                && !matches!(p, Purpose::Summary | Purpose::Subagent | Purpose::Review);
            let primary = if pinned {
                plans.base.clone()
            } else if let Some(t) = &rule.primary {
                plans.target(t)?
            } else if p == Purpose::Vision
                && let Some(id) = &plans.vision
            {
                plans.active_model(id)?
            } else {
                plans.base.clone()
            };
            if p == Purpose::Vision {
                plans.has_vision = plans.vision.is_some() || rule.primary.is_some();
            }
            let mut first = Candidate::new(primary);
            if !pinned {
                first.profile = rule.primary.and_then(|t| t.profile);
            }
            let mut list = vec![first];
            if !pinned {
                for t in &rule.fallbacks {
                    let mut next = Candidate::new(plans.target(t)?);
                    next.profile = t.profile.clone();
                    // A newly selected base model may already be a configured
                    // fallback. Treat equivalent routes as one physical attempt.
                    if !list.iter().any(|entry| entry.key == next.key) {
                        list.push(next);
                    }
                }
            }
            plans.routes.insert(p, list);
        }
        Ok(plans)
    }
    fn target(&self, t: &Target) -> Result<ModelSetup> {
        let current = self.cfg.profiles.as_ref().map_or("main", |p| &p.active);
        if let Some(profile) = t.profile.as_ref().filter(|s| s.as_str() != current) {
            ensure!(
                self.cfg.allow_cross_provider,
                "routing to another profile requires global routing.allow_cross_provider"
            );
            let (card, provider) = self
                .cfg
                .profiles
                .as_ref()
                .context("missing saved profile")?
                .target(profile, t.model.as_deref())
                .ok()
                .context("invalid saved routing profile or missing key")?;
            let vendor = baiji_ai::find_vendor(card.vendor).context("invalid route vendor")?;
            return models::build_model(vendor, provider, None);
        }
        match t.model.as_deref() {
            Some(id) => self.active_model(id),
            None => Ok(self.base.clone()),
        }
    }
    fn active_model(&self, id: &str) -> Result<ModelSetup> {
        ensure!(
            crate::vision::valid_model(id) && id != self.active.api_key,
            "invalid routing model"
        );
        if self.base.provider_config.model == id {
            return Ok(self.base.clone());
        }
        let mut settings = self.active.clone();
        settings.model = Some(id.into());
        let config = settings::provider_config(&settings)?;
        ensure!(
            self.cfg.allow_cross_provider
                || baiji_ai::provider::gateway_origin(&config.base_url)
                    == baiji_ai::provider::gateway_origin(&self.base.provider_config.base_url),
            "routing to another origin requires global routing.allow_cross_provider"
        );
        models::build_model(self.base.vendor, config, None)
    }
    pub(super) fn role_model(&self, id: &str) -> Result<ModelSetup> {
        // A workspace role may choose an ID, never another gateway.
        ensure!(id != self.active.api_key, "invalid role model");
        let mut cfg = self.base.provider_config.clone();
        cfg.model = id.into();
        models::build_model(self.base.vendor, cfg, None)
    }
    fn cap(&self, p: Purpose) -> Option<u32> {
        self.cfg
            .max_output_tokens
            .into_iter()
            .chain(self.cfg.routes.get(&p).and_then(|r| r.max_output_tokens))
            .min()
    }
    pub(super) fn primary(&self, p: Purpose) -> Destination {
        self.routes[&p][0].destination()
    }
    pub(super) fn chain(&self, p: Purpose, health: Health, meter: Meter) -> Chain {
        Chain::new(
            p,
            self.routes[&p].clone(),
            health,
            meter,
            &self.cfg,
            self.cap(p),
        )
    }
    pub(super) fn pinned(
        &self,
        p: Purpose,
        model: ModelSetup,
        health: Health,
        meter: Meter,
    ) -> Chain {
        Chain::new(
            p,
            vec![Candidate::new(model)],
            health,
            meter,
            &self.cfg,
            self.cap(p),
        )
    }
    pub(super) fn info(&self, health: &Health) -> Vec<RouteInfo> {
        self.routes
            .iter()
            .filter(|(p, _)| **p != Purpose::Vision || self.has_vision)
            .map(|(&purpose, entries)| RouteInfo {
                purpose,
                targets: entries
                    .iter()
                    .map(|c| (c.destination(), health.remaining(c)))
                    .collect(),
                output_limit: self.cap(purpose),
            })
            .collect()
    }
}

impl SessionManager {
    /// Rebuild credential-bound clients before publishing any hot change.
    /// Validation failures leave the old file and provider untouched.
    pub(crate) fn prepare_routes(
        &self,
        settings: &RuntimeSettings,
        profiles: Option<&Profiles>,
        vision: Option<Option<String>>,
    ) -> Result<Option<Plans>> {
        let Some(router) = &self.router else {
            return Ok(None);
        };
        let plans = router.plans.read().unwrap();
        let mut cfg = plans.cfg.clone();
        if let Some(profiles) = profiles {
            cfg.profiles = Some(Arc::new(profiles.clone()));
        }
        let vendor = baiji_ai::find_vendor(&settings.vendor).context("unknown route vendor")?;
        let mut base = models::build_model(vendor, settings::provider_config(settings)?, None)?;
        if settings.vendor == plans.active.vendor
            && settings.model == plans.active.model
            && settings.base_url == plans.active.base_url
            && settings.endpoint == plans.active.endpoint
            && settings.protocol == plans.active.protocol
        {
            base.limits = plans.base.limits;
        }
        let vision = vision.unwrap_or_else(|| {
            if settings.vendor == plans.active.vendor {
                plans.vision.clone()
            } else {
                None
            }
        });
        Plans::build(cfg, settings.clone(), base, vision, plans.requested).map(Some)
    }
    pub(crate) fn publish_routes(&self, plans: Option<Plans>) {
        if let (Some(router), Some(plans)) = (&self.router, plans) {
            *router.plans.write().unwrap() = plans;
        }
    }
}
