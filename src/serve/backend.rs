//! 桌宠后端每次请求都重新检查配置。模型复用、视觉路由、会话校验由应用层处理。
//! status 始终只读全局配置，不启动模型或创建配置模板。
use super::Backend;
use super::status::{StatusInfo, load_checked, status_of};
use super::wire::RunStart;
use baiji_app::{AgentService, AssembleOptions, SessionManager};
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct ConfigBackend {
    service: AgentService,
    global: PathBuf,
}

impl ConfigBackend {
    pub fn new(baiji_dir: PathBuf, global: PathBuf) -> Self {
        Self {
            service: AgentService::new(baiji_dir),
            global,
        }
    }
}

/// 真实的环境变量查询
fn real_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[async_trait::async_trait]
impl Backend for ConfigBackend {
    fn favorite_models(&self) -> Vec<String> {
        let mut models =
            baiji_app::profiles::Library::active_favorites(&self.global).unwrap_or_default();
        models.truncate(64);
        models
    }

    fn session_library(&self, cwd: &std::path::Path) -> Option<baiji_app::SessionLibrary> {
        Some(self.service.session_library(cwd))
    }

    fn status(&self) -> StatusInfo {
        status_of(&self.global, None, &real_env)
    }

    async fn cancelled_session(&self, start: &RunStart) -> anyhow::Result<String> {
        self.service
            .cancelled_session(&start.cwd, start.session_id.as_deref())
    }

    async fn prepare(
        &self,
        start: &RunStart,
        approver: Arc<dyn baiji_agent::Approver>,
        cancel: CancellationToken,
    ) -> anyhow::Result<SessionManager> {
        // 每次现读：全局配置 + 工作目录下的项目配置。原因已经是写给用户看的中文，原样带出去
        let project = start.cwd.join(".baiji").join("config.json");
        let mut cfg =
            load_checked(&self.global, Some(&project), &real_env).map_err(anyhow::Error::msg)?;
        if let Some(model) = &start.desktop.model {
            cfg.model = Some(model.clone());
            cfg.routing.pin_model = true;
        }
        let prepared = self
            .service
            .prepare_cancellable(
                &cfg,
                approver,
                AssembleOptions {
                    workdir: start.cwd.clone(),
                    extra_roots: start.extra_roots.clone(),
                    session: start.session_id.clone(),
                    // serve 不接力、没有计划模式、不开后台命令（桌宠里没有地方看后台任务）
                    plan: false,
                    background_jobs: false,
                },
                !start.images.is_empty(),
                &cancel,
            )
            .await?;
        if start.desktop.action.is_some() {
            let checks = baiji_app::verification::Settings::load(&start.cwd, &cfg.policy);
            if let Some(history) = prepared.session.change_history() {
                history.begin_task();
            }
            return Ok(prepared.session.with_verification(checks));
        }
        Ok(prepared.session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::wire::ImageRef;
    use baiji_app::models::NO_VISION_MODEL;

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
            desktop: Default::default(),
        };
        let err = backend
            .prepare(
                &start,
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            // AgentHarness 没有 Debug，不能用 unwrap_err
            .err()
            .expect("a missing config must be an error");
        assert_eq!(
            err.to_string(),
            "没有找到 baiji 的配置（~/.baiji/config.json）：在终端运行 baiji 完成配置"
        );
    }

    fn cached_models(backend: &ConfigBackend) -> Vec<String> {
        backend.service.models().cached_models()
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
            desktop: Default::default(),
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
    async fn cancelled_preparation_skips_discovery_and_creates_only_the_response_session() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let global = home.path().join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"test","model":"unused"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(home.path().to_path_buf(), global);
        let request = text_start(work.path());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = backend
            .prepare(&request, Arc::new(baiji_agent::AutoApprover), cancel)
            .await;
        assert!(result.is_err());
        assert!(backend.service.models().cached_models().is_empty());
        assert!(!home.path().join("sessions").exists());
        let id = backend.cancelled_session(&request).await.unwrap();
        let saved = baiji_harness::JsonlStore::new(home.path().join("sessions"))
            .load(&id)
            .unwrap();
        assert!(saved.messages.is_empty());
        assert_eq!(
            saved.meta.project,
            Some(baiji_harness::project_key(work.path()))
        );
    }

    #[tokio::test]
    async fn cross_project_resume_is_rejected_before_discovery_or_tools() {
        let dir = tempfile::tempdir().unwrap();
        let work_a = tempfile::tempdir().unwrap();
        let work_b = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.json");
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"test","model":"unused"}"#,
        )
        .unwrap();
        let backend = ConfigBackend::new(dir.path().into(), global);
        let id = backend
            .cancelled_session(&text_start(work_a.path()))
            .await
            .unwrap();
        let mut request = text_start(work_b.path());
        request.session_id = Some(id.clone());
        let error = backend
            .prepare(
                &request,
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("session belongs to project"));
        assert!(backend.cancelled_session(&request).await.is_err());
        assert!(cached_models(&backend).is_empty());
        request.cwd = work_a.path().into();
        assert_eq!(backend.cancelled_session(&request).await.unwrap(), id);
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
            desktop: Default::default(),
        };
        let prepare = || {
            backend.prepare(
                &start,
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
        };

        // 第一次：装配成功，会话落在这个 home 下，模型进缓存
        let session = prepare().await.expect("a valid config must assemble");
        let id = session.id().await;
        assert!(baiji_harness::JsonlStore::new(home.join("sessions")).exists(&id));
        assert_eq!(cached_models(&backend), ["m1"]);
        let first = session.provider();

        // 配置没变：复用同一个 Provider
        let next = prepare().await.expect("assembles again");
        assert!(Arc::ptr_eq(&first, &next.provider()));

        // 全局配置改了模型：下一次运行就按新配置重新发现（旧的那份还留在小表里）
        write_global("m2");
        let switched = prepare().await.expect("assembles with the new model");
        assert_eq!(cached_models(&backend), ["m1", "m2"]);
        assert!(!Arc::ptr_eq(&first, &switched.provider()));
        assert!(Arc::ptr_eq(&first, &next.provider()));

        // 工作目录里的项目配置也每次现读，并参与缓存键
        std::fs::write(work.join(".baiji/config.json"), r#"{"model":"m3"}"#).unwrap();
        prepare().await.expect("assembles with the project model");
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
            desktop: Default::default(),
        };
        let err = backend
            .prepare(
                &start,
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("a missing session must be an error");
        // serve 靠这个类型回 -32004
        let missing = err.downcast_ref::<baiji_app::SessionNotFound>();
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
            desktop: Default::default(),
        };
        let started = std::time::Instant::now();
        let err = backend
            .prepare(
                &start,
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("a missing session must be an error");
        // 错误是会话不存在，不是模型发现失败
        let missing = err.downcast_ref::<baiji_app::SessionNotFound>();
        assert_eq!(missing.map(|e| e.0.as_str()), Some("gone_2"), "{err}");
        // 立刻返回，模型缓存也没被碰
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(cached_models(&backend).is_empty());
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
            .prepare(
                &image_start(&work),
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("images without a vision model must be an error");
        assert_eq!(err.to_string(), NO_VISION_MODEL);
        // 不是会话不存在，也不会建出会话或动模型缓存
        assert!(err.downcast_ref::<baiji_app::SessionNotFound>().is_none());
        assert!(cached_models(&backend).is_empty());
        assert!(!home.join("sessions").exists());
        // 同一份配置下，不带图片的提问照常运行
        backend
            .prepare(
                &text_start(&work),
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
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
        let text = backend
            .prepare(&text_start(&work), approver(), CancellationToken::new())
            .await
            .expect("text run");
        assert_eq!(cached_models(&backend), ["m1"]);
        let text_provider = text.provider();
        assert_eq!(text_provider.model(), "m1");

        // 带图：换成 vision_model，另占一格，不挤掉文字运行的那份
        let vision = backend
            .prepare(&image_start(&work), approver(), CancellationToken::new())
            .await
            .expect("image run");
        assert_eq!(cached_models(&backend), ["m1", "v1"]);
        assert_eq!(vision.provider().model(), "v1");
        assert!(!Arc::ptr_eq(&text_provider, &vision.provider()));

        // 追问（不带图）：回到 model，复用第一次的 Provider，不重新发现
        let next = backend
            .prepare(&text_start(&work), approver(), CancellationToken::new())
            .await
            .expect("follow-up text run");
        assert_eq!(cached_models(&backend), ["m1", "v1"]);
        assert!(Arc::ptr_eq(&text_provider, &next.provider()));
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
            .prepare(&image_start(&work), approver(), CancellationToken::new())
            .await
            .expect("an image run while vision_model is set");

        // 用户在终端里删了 vision_model：缓存里还有它的模型，这次运行也要报错
        std::fs::write(
            &global,
            r#"{"vendor":"glm","api_key":"sk","model":"m1","base_url":"http://127.0.0.1:9"}"#,
        )
        .unwrap();
        let err = backend
            .prepare(&image_start(&work), approver(), CancellationToken::new())
            .await
            .err()
            .expect("a removed vision_model must fail the next image run");
        assert_eq!(err.to_string(), NO_VISION_MODEL);

        // 再写回去：下一次带图的运行又能起来
        std::fs::write(&global, with_vision).unwrap();
        backend
            .prepare(&image_start(&work), approver(), CancellationToken::new())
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
                .prepare(
                    &text_start(&work),
                    Arc::new(baiji_agent::AutoApprover),
                    CancellationToken::new(),
                )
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
            .prepare(
                &text_start(&work),
                Arc::new(baiji_agent::AutoApprover),
                CancellationToken::new(),
            )
            .await
            .expect("assembles");
        assert_eq!(cached_models(&backend), ["m5"]);
    }
}
