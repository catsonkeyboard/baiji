//! 真实后端：每次都现读 baiji 的配置，再按请求装配出一次运行。
//!
//! - `status`：不联网，只重新读全局配置（见 [`status_of`]）；
//! - `prepare`：读「全局 + 工作目录下 `.baiji/config.json`」，通过检查后装配 harness。
//!
//! 配置从不缓存，所以在终端里改了模型、删了密钥，下一次运行就按新配置来。
//! 缓存的只有模型发现的结果（要联网拉厂商的模型列表）：按 [`ModelKey`] 缓存，
//! 厂商、端点、地址、协议、模型或密钥有一项变了，下一次运行就重新发现。
//! 带图片的运行改用 `vision_model`（见 [`config_for_run`]），和平时的 `model` 各占缓存里一格，
//! 所以文字提问和看图提问来回切换，不会互相挤掉、每次都重新发现模型。
//! 这里不调用 `AppConfig::load()`——它在配置不存在时会生成模板文件，serve 不碰用户的文件。

use super::Backend;
use super::status::{StatusInfo, load_checked, status_of};
use super::wire::RunStart;
use crate::assemble::{self, AssembleOptions, ModelSetup};
use crate::config::AppConfig;
use baiji_harness::AgentHarness;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

/// 带图片的运行却没配 `vision_model` 时的原因。写给用户看，serve 原样放进 `-32000`
pub const NO_VISION_MODEL: &str =
    "baiji 没有配置看图模型：在 ~/.baiji/config.json 里写上 vision_model";

/// 模型缓存最多放几个模型：文字运行、看图运行再加换过模型的余量。放不下就整表清空
const MODEL_CACHE_CAP: usize = 4;

/// 决定模型发现结果能否复用的那几项配置。密钥只存哈希，不存原文
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelKey {
    pub vendor: String,
    pub endpoint: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub model: Option<String>,
    pub api_key_hash: u64,
}

/// 从配置取缓存键
pub fn model_key(cfg: &AppConfig) -> ModelKey {
    let mut hasher = DefaultHasher::new();
    cfg.api_key.hash(&mut hasher);
    ModelKey {
        vendor: cfg.vendor.clone(),
        endpoint: cfg.endpoint.clone(),
        base_url: cfg.base_url.clone(),
        protocol: cfg.protocol.clone(),
        model: cfg.model.clone(),
        api_key_hash: hasher.finish(),
    }
}

/// 这次运行用的配置：带图片时把 `model` 换成 `vision_model`（整轮都用它，包括工具循环），
/// 带图片却没配（或只有空白）时返回 [`NO_VISION_MODEL`]；不带图片原样返回。
/// 追问不带图片，所以会自动回到平时的 `model`
pub fn config_for_run(cfg: &AppConfig, has_images: bool) -> Result<AppConfig, String> {
    let mut run = cfg.clone();
    if has_images {
        let vision = cfg
            .vision_model()
            .ok_or_else(|| NO_VISION_MODEL.to_string())?;
        run.model = Some(vision.to_string());
    }
    Ok(run)
}

/// 读真实配置的后端
pub struct ConfigBackend {
    /// `~/.baiji`：会话、记忆、技能等都在它下面
    baiji_dir: PathBuf,
    /// 全局配置文件（`~/.baiji/config.json`）
    global: PathBuf,
    /// 模型发现的结果，最多 [`MODEL_CACHE_CAP`] 个。锁一直持有到发现结束：
    /// 两次同时开始的运行不会各自重复联网，后到的直接复用先到的结果
    cache: tokio::sync::Mutex<HashMap<ModelKey, ModelSetup>>,
}

impl ConfigBackend {
    pub fn new(baiji_dir: PathBuf, global: PathBuf) -> Self {
        Self {
            baiji_dir,
            global,
            cache: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    /// 配置没变就复用缓存里的模型，否则重新发现并写入缓存（失败不缓存）。
    /// 表里已有 [`MODEL_CACHE_CAP`] 个时，新的放进来之前先整表清空
    async fn model_for(&self, cfg: &AppConfig) -> anyhow::Result<ModelSetup> {
        let key = model_key(cfg);
        let mut cache = self.cache.lock().await;
        if let Some(model) = cache.get(&key) {
            return Ok(model.clone());
        }
        let model = assemble::resolve_model(cfg).await?;
        if cache.len() >= MODEL_CACHE_CAP {
            cache.clear();
        }
        cache.insert(key, model.clone());
        Ok(model)
    }
}

/// 真实的环境变量查询
fn real_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[async_trait::async_trait]
impl Backend for ConfigBackend {
    fn status(&self) -> StatusInfo {
        status_of(&self.global, None, &real_env)
    }

    async fn prepare(
        &self,
        start: &RunStart,
        approver: Arc<dyn baiji_agent::Approver>,
    ) -> anyhow::Result<AgentHarness> {
        // 每次现读：全局配置 + 工作目录下的项目配置。原因已经是写给用户看的中文，原样带出去
        let project = start.cwd.join(".baiji").join("config.json");
        let cfg =
            load_checked(&self.global, Some(&project), &real_env).map_err(anyhow::Error::msg)?;
        // 续会话先确认会话文件在：缺了就立刻失败，不去联网发现模型、也不动模型缓存
        // （assemble 里还有一道同样的检查，那是 TUI 之外的兜底）
        if let Some(session_id) = &start.session_id
            && !baiji_harness::JsonlStore::new(self.baiji_dir.join("sessions")).exists(session_id)
        {
            return Err(assemble::SessionNotFound(session_id.clone()).into());
        }
        // 带图片的运行换成 vision_model、没配就直接报错；原因已经是写给用户看的中文，原样带出去。
        // 放在会话检查之后：续一个不存在的会话仍然先报「会话不存在」
        let cfg = config_for_run(&cfg, !start.images.is_empty()).map_err(anyhow::Error::msg)?;
        let model = self.model_for(&cfg).await?;
        let assembled = assemble::assemble(
            &cfg,
            &model,
            &self.baiji_dir,
            approver,
            AssembleOptions {
                workdir: start.cwd.clone(),
                extra_roots: start.extra_roots.clone(),
                session: start.session_id.clone(),
                // serve 不接力、没有计划模式、不开后台命令（桌宠里没有地方看后台任务）
                plan: false,
                background_jobs: false,
            },
        )
        .await?;
        Ok(assembled.harness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::wire::ImageRef;

    #[test]
    fn test_model_key_tracks_model_endpoint_and_key() {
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
    fn test_status_rereads_the_config_on_every_call() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        std::fs::write(&global, r#"{"vendor":"glm","api_key":"sk","model":"m1"}"#).unwrap();
        let backend = ConfigBackend::new(dir.path().into(), global.clone());
        assert_eq!(backend.status().model.as_deref(), Some("m1"));
        std::fs::write(&global, r#"{"vendor":"glm","api_key":"sk","model":"m2"}"#).unwrap();
        assert_eq!(backend.status().model.as_deref(), Some("m2"));
        std::fs::remove_file(&global).unwrap();
        assert!(!backend.status().ready);
    }

    #[tokio::test]
    async fn test_prepare_reports_config_problems_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let backend = ConfigBackend::new(dir.path().into(), dir.path().join("config.json"));
        let start = RunStart {
            run_id: "r1".into(),
            cwd: dir.path().into(),
            prompt: "hi".into(),
            session_id: None,
            extra_roots: vec![],
            images: vec![],
        };
        let err = backend
            .prepare(&start, Arc::new(baiji_agent::AutoApprover))
            .await
            // AgentHarness 没有 Debug，不能用 unwrap_err
            .err()
            .expect("a missing config must be an error");
        assert_eq!(
            err.to_string(),
            "没有找到 baiji 的配置（~/.baiji/config.json）：在终端运行 baiji 完成配置"
        );
    }

    /// 缓存里某个模型现在的 Provider（用指针区分「复用」和「重新发现」）
    fn cached_provider(backend: &ConfigBackend, model: &str) -> Arc<dyn baiji_ai::Provider> {
        let cache = backend.cache.try_lock().unwrap();
        cache
            .iter()
            .find(|(key, _)| key.model.as_deref() == Some(model))
            .unwrap_or_else(|| panic!("model {model} must be cached"))
            .1
            .provider
            .clone()
    }

    /// 缓存里现在有哪些模型（排好序）
    fn cached_models(backend: &ConfigBackend) -> Vec<String> {
        let cache = backend.cache.try_lock().unwrap();
        let mut models: Vec<String> = cache.keys().filter_map(|key| key.model.clone()).collect();
        models.sort();
        models
    }

    /// 一次不带图片的提问
    fn text_start(cwd: &std::path::Path) -> RunStart {
        RunStart {
            run_id: "r1".into(),
            cwd: cwd.into(),
            prompt: "hi".into(),
            session_id: None,
            extra_roots: vec![],
            images: vec![],
        }
    }

    /// 一次带一张图片的提问（A4 不读文件，路径不必真的存在）
    fn image_start(cwd: &std::path::Path) -> RunStart {
        RunStart {
            images: vec![ImageRef {
                path: "/no/such/shot.png".into(),
                mime_type: "image/png".into(),
            }],
            ..text_start(cwd)
        }
    }

    #[tokio::test]
    async fn test_prepare_reuses_the_model_until_the_config_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join(".baiji")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        // 地址指向本机的空端口：查询模型信息立刻失败，不会真的联网
        let global = home.join("config.json");
        let write_global = |model: &str| {
            let config = format!(
                r#"{{"vendor":"glm","api_key":"sk","model":"{model}","base_url":"http://127.0.0.1:9"}}"#
            );
            std::fs::write(&global, config).unwrap();
        };
        write_global("m1");
        let backend = ConfigBackend::new(home.clone(), global.clone());
        let start = RunStart {
            run_id: "r1".into(),
            cwd: work.clone(),
            prompt: "hi".into(),
            session_id: None,
            extra_roots: vec![],
            images: vec![],
        };
        let prepare = || backend.prepare(&start, Arc::new(baiji_agent::AutoApprover));

        // 第一次：装配成功，会话落在这个 home 下，模型进缓存
        let harness = prepare().await.ok().expect("a valid config must assemble");
        let id = harness.session().meta.id.clone();
        assert!(baiji_harness::JsonlStore::new(home.join("sessions")).exists(&id));
        assert_eq!(cached_models(&backend), ["m1"]);
        let first = cached_provider(&backend, "m1");

        // 配置没变：复用同一个 Provider
        prepare().await.ok().expect("assembles again");
        assert!(Arc::ptr_eq(&first, &cached_provider(&backend, "m1")));

        // 全局配置改了模型：下一次运行就按新配置重新发现（旧的那份还留在小表里）
        write_global("m2");
        prepare().await.ok().expect("assembles with the new model");
        assert_eq!(cached_models(&backend), ["m1", "m2"]);
        assert!(!Arc::ptr_eq(&first, &cached_provider(&backend, "m2")));
        assert!(Arc::ptr_eq(&first, &cached_provider(&backend, "m1")));

        // 工作目录里的项目配置也每次现读，并参与缓存键
        std::fs::write(work.join(".baiji/config.json"), r#"{"model":"m3"}"#).unwrap();
        prepare()
            .await
            .ok()
            .expect("assembles with the project model");
        assert_eq!(cached_models(&backend), ["m1", "m2", "m3"]);
    }

    #[tokio::test]
    async fn test_prepare_reports_a_missing_session_as_session_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m1","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(dir.path().into(), global);
        let start = RunStart {
            run_id: "r1".into(),
            cwd: dir.path().into(),
            prompt: "hi".into(),
            session_id: Some("gone_1".into()),
            extra_roots: vec![],
            images: vec![],
        };
        let err = backend
            .prepare(&start, Arc::new(baiji_agent::AutoApprover))
            .await
            .err()
            .expect("a missing session must be an error");
        // serve 靠这个类型回 -32004
        let missing = err.downcast_ref::<crate::assemble::SessionNotFound>();
        assert_eq!(missing.map(|e| e.0.as_str()), Some("gone_1"));
    }

    #[tokio::test]
    async fn test_prepare_checks_the_session_before_resolving_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        // 没写 model 且地址不通：真要解析模型就得走自动发现，错误会是「模型自动发现失败」
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(dir.path().into(), global);
        let start = RunStart {
            run_id: "r1".into(),
            cwd: dir.path().into(),
            prompt: "hi".into(),
            session_id: Some("gone_2".into()),
            extra_roots: vec![],
            images: vec![],
        };
        let started = std::time::Instant::now();
        let err = backend
            .prepare(&start, Arc::new(baiji_agent::AutoApprover))
            .await
            .err()
            .expect("a missing session must be an error");
        // 错误是会话不存在，不是模型发现失败
        let missing = err.downcast_ref::<crate::assemble::SessionNotFound>();
        assert_eq!(missing.map(|e| e.0.as_str()), Some("gone_2"), "{err}");
        // 立刻返回，模型缓存也没被碰
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(backend.cache.try_lock().unwrap().is_empty());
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

    #[tokio::test]
    async fn test_prepare_with_images_without_vision_model_fails_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        // 全局配置没写 vision_model
        let global = home.join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m1","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(home.clone(), global);
        let err = backend
            .prepare(&image_start(&work), Arc::new(baiji_agent::AutoApprover))
            .await
            .err()
            .expect("images without a vision model must be an error");
        assert_eq!(err.to_string(), NO_VISION_MODEL);
        // 不是会话不存在，也不会建出会话或动模型缓存
        assert!(
            err.downcast_ref::<crate::assemble::SessionNotFound>()
                .is_none()
        );
        assert!(backend.cache.try_lock().unwrap().is_empty());
        assert!(!home.join("sessions").exists());
        // 同一份配置下，不带图片的提问照常运行
        backend
            .prepare(&text_start(&work), Arc::new(baiji_agent::AutoApprover))
            .await
            .expect("a text run does not need a vision model");
    }

    #[tokio::test]
    async fn test_text_and_vision_runs_keep_their_own_cached_models() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let global = home.join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m1","vision_model":"v1","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(home.clone(), global);
        let approver = || Arc::new(baiji_agent::AutoApprover);

        // 不带图：用平时的 model
        backend
            .prepare(&text_start(&work), approver())
            .await
            .expect("text run");
        assert_eq!(cached_models(&backend), ["m1"]);
        let text_provider = cached_provider(&backend, "m1");
        assert_eq!(text_provider.model(), "m1");

        // 带图：换成 vision_model，另占一格，不挤掉文字运行的那份
        backend
            .prepare(&image_start(&work), approver())
            .await
            .expect("image run");
        assert_eq!(cached_models(&backend), ["m1", "v1"]);
        assert_eq!(cached_provider(&backend, "v1").model(), "v1");
        assert!(Arc::ptr_eq(
            &text_provider,
            &cached_provider(&backend, "m1")
        ));

        // 追问（不带图）：回到 model，复用第一次的 Provider，不重新发现
        backend
            .prepare(&text_start(&work), approver())
            .await
            .expect("follow-up text run");
        assert_eq!(cached_models(&backend), ["m1", "v1"]);
        assert!(Arc::ptr_eq(
            &text_provider,
            &cached_provider(&backend, "m1")
        ));
    }

    #[tokio::test]
    async fn test_vision_model_is_reread_on_every_run() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let global = home.join("config.json");
        let with_vision = r#"{"vendor":"glm","api_key":"sk","model":"m1","vision_model":"v1","base_url":"http://127.0.0.1:9"}"#;
        std::fs::write(&global, with_vision).unwrap();
        let backend = ConfigBackend::new(home, global.clone());
        let approver = || Arc::new(baiji_agent::AutoApprover);
        backend
            .prepare(&image_start(&work), approver())
            .await
            .expect("an image run while vision_model is set");

        // 用户在终端里删了 vision_model：缓存里还有它的模型，这次运行也要报错
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m1","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let err = backend
            .prepare(&image_start(&work), approver())
            .await
            .err()
            .expect("a removed vision_model must fail the next image run");
        assert_eq!(err.to_string(), NO_VISION_MODEL);

        // 再写回去：下一次带图的运行又能起来
        std::fs::write(&global, with_vision).unwrap();
        backend
            .prepare(&image_start(&work), approver())
            .await
            .expect("an image run once vision_model is back");
    }

    #[tokio::test]
    async fn test_model_cache_is_cleared_when_a_fifth_model_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let global = home.join("config.json");
        let backend = ConfigBackend::new(home, global.clone());
        for model in ["m1", "m2", "m3", "m4"] {
            std::fs::write(
                &global,
                format!(
                    r#"{{"vendor":"glm","api_key":"sk","model":"{model}","base_url":"http://127.0.0.1:9"}}"#
                ),
            )
            .unwrap();
            backend
                .prepare(&text_start(&work), Arc::new(baiji_agent::AutoApprover))
                .await
                .expect("assembles");
        }
        // 满 4 个：都还在
        assert_eq!(cached_models(&backend), ["m1", "m2", "m3", "m4"]);
        // 第 5 个来了：整表清空，只剩新的这个
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m5","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        backend
            .prepare(&text_start(&work), Arc::new(baiji_agent::AutoApprover))
            .await
            .expect("assembles");
        assert_eq!(cached_models(&backend), ["m5"]);
    }
}
