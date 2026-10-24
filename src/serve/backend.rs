//! 真实后端：每次都现读 baiji 的配置，再按请求装配出一次运行。
//!
//! - `status`：不联网，只重新读全局配置（见 [`status_of`]）；
//! - `prepare`：读「全局 + 工作目录下 `.baiji/config.json`」，通过检查后装配 harness。
//!
//! 配置从不缓存，所以在终端里改了模型、删了密钥，下一次运行就按新配置来。
//! 缓存的只有模型发现的结果（要联网拉厂商的模型列表）：按 [`ModelKey`] 缓存，
//! 厂商、端点、地址、协议、模型或密钥有一项变了，下一次运行就重新发现。
//! 这里不调用 `AppConfig::load()`——它在配置不存在时会生成模板文件，serve 不碰用户的文件。

use super::Backend;
use super::status::{StatusInfo, load_checked, status_of};
use super::wire::RunStart;
use crate::assemble::{self, AssembleOptions, ModelSetup};
use crate::config::AppConfig;
use baiji_harness::AgentHarness;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

/// 决定模型发现结果能否复用的那几项配置。密钥只存哈希，不存原文
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// 读真实配置的后端
pub struct ConfigBackend {
    /// `~/.baiji`：会话、记忆、技能等都在它下面
    baiji_dir: PathBuf,
    /// 全局配置文件（`~/.baiji/config.json`）
    global: PathBuf,
    /// 最近一次模型发现的结果。锁一直持有到发现结束：
    /// 两次同时开始的运行不会各自重复联网，后到的直接复用先到的结果
    cache: tokio::sync::Mutex<Option<(ModelKey, ModelSetup)>>,
}

impl ConfigBackend {
    pub fn new(baiji_dir: PathBuf, global: PathBuf) -> Self {
        Self {
            baiji_dir,
            global,
            cache: tokio::sync::Mutex::new(None),
        }
    }

    /// 配置没变就复用缓存里的模型，否则重新发现并写入缓存（失败不缓存）
    async fn model_for(&self, cfg: &AppConfig) -> anyhow::Result<ModelSetup> {
        let key = model_key(cfg);
        let mut cache = self.cache.lock().await;
        if let Some((cached_key, model)) = cache.as_ref()
            && *cached_key == key
        {
            return Ok(model.clone());
        }
        let model = assemble::resolve_model(cfg).await?;
        *cache = Some((key, model.clone()));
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

    /// 缓存里现在的 Provider（用指针区分「复用」和「重新发现」）
    fn cached_provider(backend: &ConfigBackend) -> Arc<dyn baiji_ai::Provider> {
        let cache = backend.cache.try_lock().unwrap();
        cache
            .as_ref()
            .expect("the model must be cached")
            .1
            .provider
            .clone()
    }

    fn cached_model(backend: &ConfigBackend) -> Option<String> {
        let cache = backend.cache.try_lock().unwrap();
        cache.as_ref().and_then(|(key, _)| key.model.clone())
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
        };
        let prepare = || backend.prepare(&start, Arc::new(baiji_agent::AutoApprover));

        // 第一次：装配成功，会话落在这个 home 下，模型进缓存
        let harness = prepare().await.ok().expect("a valid config must assemble");
        let id = harness.session().meta.id.clone();
        assert!(baiji_harness::JsonlStore::new(home.join("sessions")).exists(&id));
        assert_eq!(cached_model(&backend).as_deref(), Some("m1"));
        let first = cached_provider(&backend);

        // 配置没变：复用同一个 Provider
        prepare().await.ok().expect("assembles again");
        assert!(Arc::ptr_eq(&first, &cached_provider(&backend)));

        // 全局配置改了模型：下一次运行就按新配置重新发现
        write_global("m2");
        prepare().await.ok().expect("assembles with the new model");
        assert_eq!(cached_model(&backend).as_deref(), Some("m2"));
        assert!(!Arc::ptr_eq(&first, &cached_provider(&backend)));

        // 工作目录里的项目配置也每次现读，并参与缓存键
        std::fs::write(work.join(".baiji/config.json"), r#"{"model":"m3"}"#).unwrap();
        prepare()
            .await
            .ok()
            .expect("assembles with the project model");
        assert_eq!(cached_model(&backend).as_deref(), Some("m3"));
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
        assert!(backend.cache.try_lock().unwrap().is_none());
    }
}
