use super::*;
use crate::{RuntimeSettings, SessionManager};
use std::sync::Arc;

impl SessionManager {
    /// Capture the assembly-time policy so a new file on disk never poses as
    /// a running runtime. Credentials already live in RuntimeSettings.
    pub fn with_active_config(mut self, config: &AppConfig) -> Self {
        let mut active = config.clone();
        active.api_key = None;
        self.active_config = Some(Arc::new(active));
        self
    }

    /// Validate, build a replacement locally if necessary, then publish under
    /// the existing session / model lock order. No requests, hooks or discovery.
    pub fn save_preference(
        &mut self,
        center: &mut Center,
        key: &str,
        scope: Scope,
        edit: Edit<'_>,
        current: &mut RuntimeSettings,
    ) -> Result<()> {
        let candidate = center.proposal(key, scope, edit)?;
        let cfg = &candidate.cfg;
        let mut h = self.harness.try_lock().map_err(|_| Error::Busy)?;
        let mut revision = self.model_revision.lock().unwrap();
        let route = matches!(key, "api_key" | "model");
        if route && revision.is_some_and(|r| r != center.revision) {
            return Err(Error::Conflict);
        }
        let overridden = scope == Scope::Global
            && candidate.layers.source(field(key).ok_or(Error::Invalid)?) == Origin::Project;
        let replacement =
            if route && !overridden && (key == "api_key" || cfg.configured_model().is_some()) {
                let mut settings = current.clone();
                let resolved = cfg.resolve().map_err(|_| Error::Provider)?;
                if resolved.vendor.id != current.vendor {
                    return Err(Error::Conflict);
                }
                if key == "model" {
                    settings.model = Some(resolved.config.model);
                } else {
                    settings.api_key = resolved.config.api_key;
                }
                let provider =
                    crate::settings::provider_config(&settings).map_err(|_| Error::Provider)?;
                let client = baiji_ai::build_named_provider(provider.clone(), &settings.vendor)
                    .map_err(|_| Error::Provider)?;
                Some((settings, client, provider))
            } else {
                None
            };
        let plans = if let Some((settings, _, _)) = &replacement {
            self.prepare_routes(settings, None, None)
                .map_err(|_| Error::Provider)?
        } else {
            None
        };
        center.persist(candidate, scope)?;
        self.publish_routes(plans);
        if route {
            *revision = Some(center.revision);
        }
        if let Some((settings, client, provider)) = replacement {
            if key == "api_key" {
                self.runtime
                    .model_handle()
                    .refresh_credentials(client, provider);
            } else {
                let limits = baiji_ai::model_limits(&provider.model, None);
                h.apply_model(client, provider, limits);
            }
            *current = settings;
        }
        let cfg = &center.resolved;
        if !overridden {
            match key {
                "thinking" => {
                    current.thinking = cfg
                        .thinking
                        .as_deref()
                        .and_then(baiji_ai::ThinkingLevel::parse);
                    self.runtime.set_thinking(current.thinking);
                }
                "policy.verify_repair_attempts" => {
                    self.verification.repairs = cfg.policy.verify_repair_attempts.min(2)
                }
                "policy.verify_repair_turns" => {
                    self.verification.repair_turns = cfg.policy.verify_repair_turns
                }
                "policy.verify_full_workspace" => {
                    self.verification.full_workspace = cfg.policy.verify_full_workspace
                }
                "policy.auto_verify" => self.verification.automatic = cfg.policy.auto_verify,
                _ => {}
            }
        }
        Ok(())
    }

    pub fn startup_settings_summary(&self, auto: crate::AutoContinueConfig) -> Option<String> {
        let mut cfg = self.active_config.as_deref()?.clone();
        self.refresh_skill_settings(&mut cfg.skills);
        cfg.policy.auto_continue = auto.enabled;
        cfg.policy.auto_continue_max_turns = auto.max_turns;
        Some(cfg.startup_summary())
    }
}

impl Center {
    /// Application code reads just the selected field after a successful save.
    pub fn ui(&self) -> config::UiConfig {
        self.resolved.ui.clone().unwrap_or_default()
    }
    pub fn auto(&self) -> crate::AutoContinueConfig {
        crate::AutoContinueConfig {
            enabled: self.resolved.policy.auto_continue,
            max_turns: self.resolved.policy.auto_continue_max_turns,
        }
    }
}
