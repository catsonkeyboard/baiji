//! 模型路由和发现。只缓存已解析的模型，配置每次由入口提供。
use crate::config::AppConfig;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;
use tracing::{info, warn};

/// 带图片的运行却没配 `vision_model` 时的原因。写给用户看，serve 原样放进 `-32000`
pub const NO_VISION_MODEL: &str =
    "baiji 没有配置看图模型：在 ~/.baiji/config.json 里写上 vision_model";

/// 模型缓存最多放几个模型：文字运行、看图运行再加换过模型的余量。放不下就整表清空
const MODEL_CACHE_CAP: usize = 4;

/// 决定模型发现结果能否复用的那几项配置。密钥只存哈希，不存原文
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModelKey {
    vendor: String,
    endpoint: Option<String>,
    base_url: Option<String>,
    protocol: Option<String>,
    model: Option<String>,
    api_key_hash: [u8; 32],
}

/// 从配置取缓存键
fn model_key(cfg: &AppConfig, effective_key: &str) -> ModelKey {
    ModelKey {
        vendor: cfg.vendor.clone(),
        endpoint: cfg.endpoint.clone(),
        base_url: cfg.base_url.clone(),
        protocol: cfg.protocol.clone(),
        model: cfg.model.clone(),
        api_key_hash: Sha256::digest(effective_key.as_bytes()).into(),
    }
}

/// 这次运行用的配置：带图片时把 `model` 换成 `vision_model`（整轮都用它，包括工具循环），
/// 带图片却没配（或只有空白）时返回 [`NO_VISION_MODEL`]；不带图片原样返回。
/// 追问不带图片，所以会自动回到平时的 `model`
pub fn config_for_run(cfg: &AppConfig, has_images: bool) -> Result<AppConfig, String> {
    let mut run = cfg.clone();
    if has_images && !cfg.routing.vision_primary() {
        let vision = cfg
            .vision_model()
            .ok_or_else(|| NO_VISION_MODEL.to_string())?;
        run.model = Some(vision.to_string());
    }
    Ok(run)
}

/// 每个模型独立初始化。同键并发请求等待同一份结果，不持有全表锁访问网络。
#[derive(Default)]
pub struct ModelManager {
    cache: Mutex<ModelCache>,
}

#[derive(Default)]
struct ModelCache {
    ready: HashMap<ModelKey, ModelSetup>,
    pending: HashMap<ModelKey, std::sync::Weak<OnceCell<ModelSetup>>>,
}

impl ModelManager {
    /// 首次配置完成后复用已选模型。只有后续生效的厂商、密钥、网关、协议、端点和
    /// 模型都相同时才命中；项目覆盖的其他模型仍走正常解析。
    pub async fn prime_setup(
        &self,
        config: &AppConfig,
        info: Option<&baiji_ai::ModelInfo>,
    ) -> Result<()> {
        let resolved = config.resolve()?;
        let key = model_key(config, &resolved.config.api_key);
        let info = info.filter(|m| m.id == resolved.config.model);
        self.get_or_resolve(key, || async {
            build_model(resolved.vendor, resolved.config, info)
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn resolve(&self, config: &AppConfig) -> Result<ModelSetup> {
        let resolved = config.resolve()?;
        let key = model_key(config, &resolved.config.api_key);
        self.get_or_resolve(key, || resolve_model(config, resolved))
            .await
    }

    async fn get_or_resolve<F, Fut>(&self, key: ModelKey, resolve: F) -> Result<ModelSetup>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ModelSetup>>,
    {
        let cell = {
            let mut cache = self.cache.lock().unwrap();
            if let Some(model) = cache.ready.get(&key) {
                return Ok(model.clone());
            }
            // 初始化任务被取消或失败后，下次请求可以重试。
            cache.pending.retain(|_, entry| entry.strong_count() > 0);
            let pending = cache.pending.entry(key.clone()).or_default();
            pending.upgrade().unwrap_or_else(|| {
                let cell = Arc::new(OnceCell::new());
                *pending = Arc::downgrade(&cell);
                cell
            })
        };
        let model = cell
            .get_or_try_init(|| async {
                let model = resolve().await?;
                let mut cache = self.cache.lock().unwrap();
                cache.pending.remove(&key);
                if cache.ready.len() >= MODEL_CACHE_CAP {
                    cache.ready.clear();
                }
                cache.ready.insert(key, model.clone());
                Ok::<_, anyhow::Error>(model)
            })
            .await?;
        Ok(model.clone())
    }

    /// 仅提供已就绪的模型名称，不对外暴露缓存键和凭证。
    pub fn cached_models(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .cache
            .lock()
            .unwrap()
            .ready
            .values()
            .map(|s| s.provider.model().to_owned())
            .collect();
        names.sort();
        names
    }
}

/// 模型解析的结果：厂商、最终的 Provider 构建配置、已构建的 Provider 与上限
#[derive(Clone)]
pub(crate) struct ModelSetup {
    pub vendor: &'static baiji_ai::VendorPreset,
    pub provider_config: baiji_ai::ProviderConfig,
    pub provider: Arc<dyn baiji_ai::Provider>,
    pub limits: baiji_ai::ModelLimits,
}

/// 配置与 Provider：resolve → 显式模型 / 端点默认模型 / 自动发现 →
/// 聚合厂商按模型路由 → 上限 → build_provider
async fn resolve_model(
    app_config: &AppConfig,
    resolved: crate::config::ResolvedProvider,
) -> Result<ModelSetup> {
    info!(
        "vendor: {} ({}) · endpoint: {} · protocol: {} · key from: {}",
        resolved.vendor.display_name,
        resolved.vendor.id,
        app_config.endpoint.as_deref().unwrap_or("api"),
        resolved.config.protocol.as_str(),
        resolved.key_source
    );

    let mut provider_config = resolved.config;
    let discovered = if provider_config.model.is_empty() {
        let picked = pick_model(
            resolved.vendor,
            &provider_config,
            app_config.base_url.as_deref(),
        )
        .await?;
        // 发现后实际模型可能需要另一种协议，必须按模型重新解析一次。
        let mut route = app_config.model_route(resolved.vendor, &picked.id)?;
        route.api_key = provider_config.api_key;
        provider_config = route;
        Some(picked)
    } else if app_config
        .model
        .as_deref()
        .is_some_and(|m| !m.trim().is_empty())
    {
        lookup_model_info(
            resolved.vendor,
            &provider_config,
            app_config.base_url.as_deref(),
        )
        .await
    } else {
        // 订阅制端点使用端点默认模型，不发起不必要的发现请求。
        None
    };
    build_model(resolved.vendor, provider_config, discovered.as_ref())
}

/// 启动、桌宠与交互式切换共用相同的窗口和输出限制解析规则。
pub(crate) fn build_model(
    vendor: &'static baiji_ai::VendorPreset,
    provider_config: baiji_ai::ProviderConfig,
    discovered: Option<&baiji_ai::ModelInfo>,
) -> Result<ModelSetup> {
    let limits = baiji_ai::model_limits(&provider_config.model, discovered);
    info!(
        "model limits: context={} max_output={:?} ({})",
        limits.context_length,
        limits.max_output_tokens,
        if limits.discovered {
            "from vendor API"
        } else {
            "built-in fallback"
        }
    );
    // clone 留底：子代理角色的 model 字段按此原料构建独立 provider
    let provider = baiji_ai::build_named_provider(provider_config.clone(), vendor.id)?;
    info!("model: {}", provider_config.model);

    Ok(ModelSetup {
        vendor,
        provider_config,
        provider,
        limits,
    })
}

/// 显式配置网关时只向该地址查询。只有直接使用厂商预设时才允许预设的回退顺序。
pub(crate) async fn discover_models(
    vendor: &baiji_ai::VendorPreset,
    config: &baiji_ai::ProviderConfig,
    base_url: Option<&str>,
) -> Result<Vec<baiji_ai::ModelInfo>> {
    if base_url.is_some_and(|url| !url.trim().is_empty()) {
        baiji_ai::list_models(config).await
    } else {
        baiji_ai::discover_models(vendor, config).await
    }
}

/// 模型自动发现：按厂商偏好从模型列表里挑一个对话模型；厂商不支持发现或
/// 发现失败时报错并引导用户显式配置。
async fn pick_model(
    vendor: &baiji_ai::VendorPreset,
    provider_config: &baiji_ai::ProviderConfig,
    base_url: Option<&str>,
) -> Result<baiji_ai::ModelInfo> {
    let vendor_hint = "请在配置中显式设置 model 字段";
    if !vendor.model_discovery {
        warn!(
            "model not configured; vendor '{}' does not expose a models API, {vendor_hint}",
            vendor.id
        );
        anyhow::bail!("无法自动发现模型（{vendor_hint}）");
    }

    match discover_models(vendor, provider_config, base_url).await {
        Ok(models) => match baiji_ai::pick_default_model(vendor, &models) {
            Some(picked) => {
                info!(
                    "discovered {} models via API, using '{}'",
                    models.len(),
                    picked.id
                );
                eprintln!(
                    "未配置 model，已自动选择 '{}'（共 {} 个可用；可用 /model 或配置文件更改）",
                    picked.id,
                    models.len()
                );
                Ok(picked.clone())
            }
            None => {
                warn!(
                    "no chat-capable model in list of {}, {vendor_hint}",
                    models.len()
                );
                anyhow::bail!("模型列表中没有可用的对话模型（{vendor_hint}）")
            }
        },
        Err(e) => {
            warn!("model discovery failed: {e}");
            anyhow::bail!("模型自动发现失败: {e}（{vendor_hint}）")
        }
    }
}

/// 已显式配置 model 时，尽力查询其元数据（上下文窗口/输出上限）。
/// 限时 4 秒、失败静默：拿不到就用内置兜底表，不拖慢也不阻断启动。
async fn lookup_model_info(
    vendor: &baiji_ai::VendorPreset,
    provider_config: &baiji_ai::ProviderConfig,
    base_url: Option<&str>,
) -> Option<baiji_ai::ModelInfo> {
    if !vendor.model_discovery {
        return None;
    }
    let lookup = discover_models(vendor, provider_config, base_url);
    match tokio::time::timeout(std::time::Duration::from_secs(4), lookup).await {
        Ok(Ok(models)) => models.into_iter().find(|m| m.id == provider_config.model),
        Ok(Err(e)) => {
            warn!("model metadata lookup failed: {e}");
            None
        }
        Err(_) => {
            warn!("model metadata lookup timed out");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(model: &str) -> ModelKey {
        let cfg: AppConfig = serde_json::from_value(serde_json::json!({
            "vendor": "glm", "model": model,
        }))
        .unwrap();
        model_key(&cfg, "test")
    }

    fn mock_model(name: &str) -> ModelSetup {
        let config = baiji_ai::ProviderConfig::new(
            baiji_ai::Protocol::OpenAIChat,
            "https://example.invalid",
            "test",
            name,
        );
        ModelSetup {
            vendor: baiji_ai::find_vendor("glm").unwrap(),
            provider: baiji_ai::build_provider(config.clone()).unwrap(),
            provider_config: config,
            limits: baiji_ai::model_limits(name, None),
        }
    }

    #[tokio::test]
    async fn independent_discovery_and_single_flight_for_same_key() {
        let cache = ModelManager::default();
        let barrier = tokio::sync::Barrier::new(2);
        let primary = cache.get_or_resolve(key("text"), || async {
            barrier.wait().await;
            Ok(mock_model("text"))
        });
        let duplicate = cache.get_or_resolve(key("text"), || async {
            panic!("duplicate request started a second discovery")
        });
        let vision = cache.get_or_resolve(key("vision"), || async {
            barrier.wait().await;
            Ok(mock_model("vision"))
        });
        let (a, b, c) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(biased; primary, duplicate, vision)
        })
        .await
        .expect("different model keys should not block each other");
        assert!(Arc::ptr_eq(&a.unwrap().provider, &b.unwrap().provider));
        assert_eq!(c.unwrap().provider.model(), "vision");
        assert_eq!(cache.cached_models(), ["text", "vision"]);
    }

    #[tokio::test]
    async fn cancelled_and_failed_discoveries_are_retried_without_evicting_ready_models() {
        let cache = ModelManager::default();
        for name in ["a", "b", "c", "d"] {
            cache
                .get_or_resolve(key(name), || async { Ok(mock_model(name)) })
                .await
                .unwrap();
        }
        {
            let interrupted = cache.get_or_resolve(key("e"), std::future::pending);
            tokio::pin!(interrupted);
            assert!(futures::poll!(&mut interrupted).is_pending());
        }
        assert!(
            cache
                .get_or_resolve(key("e"), || async { anyhow::bail!("offline") })
                .await
                .is_err()
        );
        assert_eq!(cache.cached_models(), ["a", "b", "c", "d"]);
        cache
            .get_or_resolve(key("e"), || async { Ok(mock_model("e")) })
            .await
            .unwrap();
        assert_eq!(cache.cached_models(), ["e"]);
    }

    #[test]
    fn test_model_key_tracks_model_endpoint_and_key() {
        let model_key =
            |cfg: &AppConfig| super::model_key(cfg, cfg.api_key.as_deref().unwrap_or_default());
        let base: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"a","model":"m1"}"#).unwrap();
        let mut other = base.clone();
        assert_eq!(model_key(&base), model_key(&other));
        other.model = Some("m2".into());
        assert_ne!(model_key(&base), model_key(&other));
        let mut key = base.clone();
        key.api_key = Some("b".into());
        assert_ne!(model_key(&base), model_key(&key));
        let mut ep = base.clone();
        ep.endpoint = Some("coding".into());
        assert_ne!(model_key(&base), model_key(&ep));
    }

    #[test]
    fn test_config_for_run_swaps_in_the_vision_model() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"vendor":"glm","api_key":"k","model":"glm-5.3-flash","vision_model":"glm-4.6v"}"#,
        )
        .unwrap();
        assert_eq!(
            config_for_run(&cfg, false).unwrap().model.as_deref(),
            Some("glm-5.3-flash")
        );
        assert_eq!(
            config_for_run(&cfg, true).unwrap().model.as_deref(),
            Some("glm-4.6v")
        );
        let plain: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"k","model":"glm-5.3-flash"}"#)
                .unwrap();
        assert_eq!(config_for_run(&plain, true).unwrap_err(), NO_VISION_MODEL);
        let blank: AppConfig =
            serde_json::from_str(r#"{"vendor":"glm","api_key":"k","vision_model":"  "}"#).unwrap();
        assert_eq!(config_for_run(&blank, true).unwrap_err(), NO_VISION_MODEL);
        // 不带图片的运行不要求配看图模型，配置原样不动
        assert_eq!(
            config_for_run(&plain, false).unwrap().model.as_deref(),
            Some("glm-5.3-flash")
        );
        assert_eq!(config_for_run(&blank, false).unwrap().model, None);
    }

    #[test]
    fn test_no_vision_model_text_is_the_agreed_wording() {
        assert_eq!(
            NO_VISION_MODEL,
            "baiji 没有配置看图模型：在 ~/.baiji/config.json 里写上 vision_model"
        );
    }

    #[test]
    fn test_config_for_run_trims_the_vision_model_and_keeps_the_rest() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"vendor":"glm","api_key":"k","base_url":"http://127.0.0.1:9","max_turns":7,"vision_model":" glm-4.6v "}"#,
        )
        .unwrap();
        let run = config_for_run(&cfg, true).unwrap();
        assert_eq!(run.model.as_deref(), Some("glm-4.6v"));
        assert_eq!(run.vendor, "glm");
        assert_eq!(run.api_key.as_deref(), Some("k"));
        assert_eq!(run.base_url.as_deref(), Some("http://127.0.0.1:9"));
        assert_eq!(run.max_turns, 7);
        // 原配置不被改动
        assert_eq!(cfg.model, None);
    }
}
