//! 主代理和 task 工具共享同一份模型快照。切换后新任务使用新配置，
//! 已开始的子任务持有旧 Provider 到本次执行结束。
use baiji_ai::{ModelLimits, Provider, ProviderConfig};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

#[derive(Clone)]
pub struct ModelHandle(
    Arc<Mutex<ActiveModel>>,
    Arc<std::sync::OnceLock<Arc<dyn AuxiliaryRouting>>>,
);

/// An application may choose dedicated providers without exposing profile
/// data or credentials to hooks, tools, role definitions or the harness.
pub trait AuxiliaryRouting: Send + Sync {
    fn summary(&self) -> Arc<dyn Provider>;
    fn subagent(&self, role: Option<&str>) -> RoleModel;
}

/// 每次模型切换创建新缓存。已有任务持有旧快照，旧的构建结果无法写回新缓存。
const ROLE_CACHE_CAP: usize = 16;
type RoleProvider = Arc<OnceCell<Arc<dyn Provider>>>;

pub struct RoleModel {
    pub provider: Arc<dyn Provider>,
    pub max_tokens: u32,
    pub context_length: u64,
}

struct ActiveModel {
    provider: Arc<dyn Provider>,
    config: Option<ProviderConfig>,
    requested_tokens: u32,
    output_cap: Option<u32>,
    context_length: u64,
    roles: VecDeque<(String, RoleProvider)>,
}

impl ActiveModel {
    fn role_entry(&mut self, model: &str) -> RoleProvider {
        let entry = self
            .roles
            .iter()
            .position(|(key, _)| key == model)
            .and_then(|i| self.roles.remove(i))
            .unwrap_or_else(|| (model.to_owned(), Arc::new(OnceCell::new())));
        let cell = entry.1.clone();
        self.roles.push_back(entry);
        if self.roles.len() > ROLE_CACHE_CAP {
            self.roles.pop_front();
        }
        cell
    }

    fn max_tokens(&self) -> u32 {
        self.requested_tokens
            .min(self.output_cap.unwrap_or(u32::MAX))
    }
}

/// A single, session-locked run may borrow a different model. Retain the
/// original provider, credentials, discovered limits and role cache together.
#[must_use]
pub struct ModelOverride {
    handle: ModelHandle,
    previous: ActiveModel,
}

impl Drop for ModelOverride {
    fn drop(&mut self) {
        std::mem::swap(&mut *self.handle.0.lock().unwrap(), &mut self.previous);
    }
}

impl ModelHandle {
    pub(crate) fn new(provider: Arc<dyn Provider>) -> Self {
        Self(
            Arc::new(Mutex::new(ActiveModel {
                context_length: baiji_ai::model_limits(provider.model(), None).context_length,
                provider,
                config: None,
                requested_tokens: 8192,
                output_cap: None,
                roles: VecDeque::new(),
            })),
            Default::default(),
        )
    }

    pub fn set_routing(&self, routes: Arc<dyn AuxiliaryRouting>) {
        let _ = self.1.set(routes);
    }

    pub fn summary_provider(&self) -> Arc<dyn Provider> {
        self.1
            .get()
            .map_or_else(|| self.provider(), |routes| routes.summary())
    }

    pub(crate) fn replace(
        &self,
        provider: Arc<dyn Provider>,
        config: Option<ProviderConfig>,
        limits: ModelLimits,
    ) {
        self.install(provider, config, limits);
    }

    pub fn temporary(
        &self,
        provider: Arc<dyn Provider>,
        config: ProviderConfig,
        limits: ModelLimits,
    ) -> ModelOverride {
        ModelOverride {
            handle: self.clone(),
            previous: self.install(provider, Some(config), limits),
        }
    }

    fn install(
        &self,
        provider: Arc<dyn Provider>,
        config: Option<ProviderConfig>,
        limits: ModelLimits,
    ) -> ActiveModel {
        let mut active = self.0.lock().unwrap();
        let next = ActiveModel {
            requested_tokens: active.requested_tokens,
            provider,
            config,
            context_length: limits.context_length,
            output_cap: limits
                .max_output_tokens
                .and_then(|n| u32::try_from(n).ok())
                .map(|n| n.max(1)),
            roles: VecDeque::new(),
        };
        std::mem::replace(&mut *active, next)
    }

    /// Refresh the provider for the same model and route after key rotation.
    /// Keep discovered limits and drop any role clients carrying the old key.
    pub fn refresh_credentials(&self, provider: Arc<dyn Provider>, config: ProviderConfig) {
        let mut active = self.0.lock().unwrap();
        active.provider = provider;
        active.config = Some(config);
        active.roles.clear();
    }

    pub(crate) fn provider(&self) -> Arc<dyn Provider> {
        self.0.lock().unwrap().provider.clone()
    }

    pub(crate) fn set_requested_tokens(&self, requested: u32) {
        self.0.lock().unwrap().requested_tokens = requested.max(1);
    }

    pub(crate) fn max_tokens(&self) -> u32 {
        self.0.lock().unwrap().max_tokens()
    }

    /// 锁内只取快照和初始化单元。同一角色模型的并发请求共用一次构建。
    pub(crate) async fn for_role(&self, model: Option<&str>) -> RoleModel {
        if let Some(routes) = self.1.get() {
            return routes.subagent(model);
        }
        let (parent, cell, config, requested) = {
            let mut active = self.0.lock().unwrap();
            let parent = RoleModel {
                provider: active.provider.clone(),
                max_tokens: active.max_tokens(),
                context_length: active.context_length,
            };
            let Some(model) = model
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != active.provider.model())
            else {
                return parent;
            };
            let Some(mut config) = active.config.clone() else {
                return parent;
            };
            config.model = model.to_owned();
            (
                parent,
                active.role_entry(model),
                config,
                active.requested_tokens,
            )
        };
        let name = config.model.clone();
        let vendor = parent.provider.serving_model().0.to_owned();
        let provider = cell
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || baiji_ai::build_named_provider(config, &vendor))
                    .await?
            })
            .await;
        let Ok(provider) = provider else {
            tracing::warn!("subagent model '{name}' unavailable, falling back to parent");
            return parent;
        };
        let limits = baiji_ai::model_limits(&name, None);
        RoleModel {
            provider: provider.clone(),
            max_tokens: requested.min(
                limits
                    .max_output_tokens
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(u32::MAX)
                    .max(1),
            ),
            context_length: limits.context_length,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_ai::Protocol;

    #[tokio::test]
    async fn concurrent_role_requests_share_a_provider_and_keep_parent_limits() {
        let cfg = ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "dummy",
            "base",
        );
        let provider = baiji_ai::build_provider(cfg.clone()).unwrap();
        let mut limits = baiji_ai::model_limits("base", None);
        limits.context_length = 32_000;
        limits.max_output_tokens = Some(256);
        let handle = ModelHandle::new(provider.clone());
        handle.replace(provider, Some(cfg), limits);
        let roles =
            futures::future::join_all((0..8).map(|_| handle.for_role(Some("special")))).await;
        assert!(
            roles
                .iter()
                .all(|r| Arc::ptr_eq(&r.provider, &roles[0].provider))
        );
        let parent = handle.for_role(None).await;
        assert_eq!((parent.context_length, parent.max_tokens), (32_000, 256));
        assert_eq!(roles[0].max_tokens, 8192);
    }

    #[tokio::test]
    async fn key_rotation_keeps_discovered_limits_and_invalidates_role_clients() {
        let mut cfg = ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "old",
            "base",
        );
        let provider = baiji_ai::build_provider(cfg.clone()).unwrap();
        let handle = ModelHandle::new(provider.clone());
        let mut limits = baiji_ai::model_limits("base", None);
        limits.context_length = 24_000;
        limits.max_output_tokens = Some(111);
        handle.replace(provider, Some(cfg.clone()), limits);
        let before = handle.for_role(Some("special")).await;
        cfg.api_key = "replacement".to_owned();
        handle.refresh_credentials(baiji_ai::build_provider(cfg.clone()).unwrap(), cfg);
        let parent = handle.for_role(None).await;
        assert_eq!((parent.context_length, parent.max_tokens), (24_000, 111));
        let after = handle.for_role(Some("special")).await;
        assert!(!Arc::ptr_eq(&before.provider, &after.provider));
        assert_eq!(
            handle.0.lock().unwrap().config.as_ref().unwrap().api_key,
            "replacement"
        );
    }

    #[test]
    fn role_cache_evicts_idle_entries_in_order_of_last_use() {
        let cfg = ProviderConfig::new(
            Protocol::OpenAIChat,
            "https://example.invalid",
            "dummy",
            "base",
        );
        let handle = ModelHandle::new(baiji_ai::build_provider(cfg).unwrap());
        let mut model = handle.0.lock().unwrap();
        let hot = model.role_entry("hot");
        let old = model.role_entry("old");
        for n in 2..ROLE_CACHE_CAP {
            model.role_entry(&n.to_string());
        }
        assert!(Arc::ptr_eq(&hot, &model.role_entry("hot")));
        model.role_entry("late");
        assert_eq!(model.roles.len(), ROLE_CACHE_CAP);
        assert!(!Arc::ptr_eq(&old, &model.role_entry("old")));
    }
}
