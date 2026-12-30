//! 运行时设置：从未经环境变量展开的 JSON 原文更新用户指定字段。
//!
//! 供 `/config` 向导与 `/model` 命令使用：
//! - 读：原始 JSON + `api_key` 环境变量展开
//! - 写：模型设置和思考级别分开持久化，避免把项目级的覆盖项写入全局配置
//! - 重建：resolve_model_route → build_provider（端点决定协议路由）

use crate::{ModelRevision, config_file};
use anyhow::{Context, Result};
use std::path::Path;

/// 当前生效的运行时设置镜像（TUI 内可变）
#[derive(Clone)]
pub struct RuntimeSettings {
    pub vendor: String,
    pub endpoint: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub model: Option<String>,
    /// 已展开的明文 Key（向导输入或环境变量展开而来）
    pub api_key: String,
    /// 思考级别（None = 不启用）
    pub thinking: Option<baiji_ai::ThinkingLevel>,
    /// 外部 coding agent（动态斜杠命令 /codex /claude /pi …）
    pub external_agents: Vec<baiji_tools::tools::external_agent::ExternalAgentSpec>,
}

impl std::fmt::Debug for RuntimeSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeSettings")
            .field("vendor", &self.vendor)
            .field("model", &self.model)
            .field("thinking", &self.thinking)
            .finish_non_exhaustive()
    }
}

/// 自动接力配置（T4）：run 结束且 todo 未完成时自动继续
#[derive(Debug, Clone, Copy)]
pub struct AutoContinueConfig {
    pub enabled: bool,
    /// 接力链的累计轮次上限
    pub max_turns: u32,
}

impl Default for AutoContinueConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_turns: 96,
        }
    }
}

/// 状态栏提示（"智谱 GLM · glm-4.7"）
pub fn status_hint(settings: &RuntimeSettings) -> String {
    let vendor = baiji_ai::find_vendor(&settings.vendor);
    let name = vendor
        .map(|v| v.display_name)
        .unwrap_or_else(|| settings.vendor.as_str());
    let model = settings.model.as_deref().unwrap_or("auto");
    format!("{name} · {model}")
}

/// 从配置文件读取（api_key 展开 $ENV；缺 key 时为空串，由向导补）。
/// main 装配时用已解析的配置直接构造，此入口供测试与后续复用。
#[cfg_attr(not(test), allow(dead_code))]
pub fn load(config_path: &Path) -> Result<RuntimeSettings> {
    let mut value = config_file::read(config_path)?;
    if let Some(map) = value.as_object_mut() {
        map.remove("model_profiles");
    }
    config_file::expand_values(&mut value);
    let api_key = value["api_key"].as_str().unwrap_or_default().to_string();
    Ok(RuntimeSettings {
        vendor: value["vendor"].as_str().unwrap_or_default().to_string(),
        endpoint: value["endpoint"].as_str().map(String::from),
        base_url: value["base_url"].as_str().map(String::from),
        protocol: value["protocol"].as_str().map(String::from),
        model: value["model"].as_str().map(String::from),
        api_key,
        thinking: value["thinking"]
            .as_str()
            .and_then(baiji_ai::ThinkingLevel::parse),
        external_agents: serde_json::from_value(
            value
                .get("external_agents")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )
        .unwrap_or_default(),
    })
}

/// 配置文件里 api_key 字段的处理方式
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyUpdate<'a> {
    /// 保持文件中的原值（如 `"$ZHIPU_API_KEY"` 引用）不动
    Keep,
    /// 用户在向导中显式输入了新 Key
    Set(&'a str),
    /// 移除字段，回退到厂商推荐的环境变量（切换厂商且未输入新 Key 时）
    Remove,
}

/// 厂商切换且未输入新 Key 时的 Key 解析：绝不把旧厂商的 Key 发给新厂商，
/// 只从新厂商推荐的环境变量取；取不到返回空串（调用方报"缺少 API Key"）。
pub fn key_for_vendor(vendor_id: &str) -> String {
    baiji_ai::find_vendor(vendor_id)
        .filter(|v| !v.subscription())
        .and_then(|v| std::env::var(v.api_key_env).ok())
        .unwrap_or_default()
}

/// 只保存模型向导修改的字段。保留未展开的环境变量和未知字段。
pub(crate) fn save(
    config_path: &Path,
    settings: &RuntimeSettings,
    key: KeyUpdate<'_>,
    expected: Option<ModelRevision>,
) -> Result<ModelRevision> {
    config_file::update(config_path, expected, |map| {
        // /model 只选模型时保留现有厂商别名、端点和环境变量引用。
        let current_vendor = map
            .get("vendor")
            .and_then(|v| v.as_str())
            .map(baiji_ai::expand_env_vars);
        let same_vendor = current_vendor
            .as_deref()
            .and_then(baiji_ai::find_vendor)
            .is_some_and(|v| v.id == settings.vendor);
        if !same_vendor {
            map.insert("vendor".into(), serde_json::json!(settings.vendor));
            if settings.vendor == "chatgpt" {
                map.insert("vision_model".into(), serde_json::json!(settings.model));
                map.remove("protocol");
            } else if current_vendor
                .as_deref()
                .and_then(baiji_ai::find_vendor)
                .is_some_and(|v| v.subscription())
            {
                map.remove("vision_model");
            }
        }
        let current_endpoint = map
            .get("endpoint")
            .and_then(|v| v.as_str())
            .map(baiji_ai::expand_env_vars);
        match &settings.endpoint {
            _ if current_endpoint == settings.endpoint => {}
            Some(e) => {
                map.insert("endpoint".into(), serde_json::json!(e));
            }
            None => {
                map.remove("endpoint");
            }
        }
        match &settings.model {
            Some(m) => {
                map.insert("model".into(), serde_json::json!(m));
            }
            None => {
                map.remove("model");
            }
        }
        match key {
            KeyUpdate::Keep => {}
            KeyUpdate::Set(typed) => {
                map.insert("api_key".into(), serde_json::json!(typed));
            }
            KeyUpdate::Remove => {
                map.remove("api_key");
            }
        }
    })
}

pub(crate) fn save_thinking(
    config_path: &Path,
    level: Option<baiji_ai::ThinkingLevel>,
) -> Result<()> {
    config_file::update(config_path, None, |map| match level {
        Some(level) => {
            map.insert("thinking".into(), serde_json::json!(level.effort()));
        }
        None => {
            map.remove("thinking");
        }
    })
    .map(|_| ())
}

fn route(settings: &RuntimeSettings, model: &str) -> Result<baiji_ai::ProviderConfig> {
    let vendor = baiji_ai::find_vendor(&settings.vendor)
        .with_context(|| format!("未知厂商 '{}'", settings.vendor))?;
    if !vendor.subscription() {
        crate::config::validate_api_key(&settings.api_key)?;
    } else {
        anyhow::ensure!(settings.api_key.is_empty(), "Use codex login for ChatGPT");
    }
    let mut config = baiji_ai::vendors::resolve_model_route(
        vendor,
        model,
        settings.endpoint.as_deref(),
        settings.base_url.as_deref(),
        settings.protocol.as_deref(),
    )?;
    config.api_key = settings.api_key.clone();
    Ok(config)
}

pub fn provider_config(settings: &RuntimeSettings) -> Result<baiji_ai::ProviderConfig> {
    let model = settings
        .model
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .context("model 未设置（用 /model <名称> 或在向导中选择）")?;
    route(settings, model)
}

pub async fn discover_models_async(settings: &RuntimeSettings) -> Result<Vec<baiji_ai::ModelInfo>> {
    let vendor = baiji_ai::find_vendor(&settings.vendor)
        .with_context(|| format!("未知厂商 '{}'", settings.vendor))?;
    let config = route(settings, "")?;
    crate::models::discover_models(vendor, &config, settings.base_url.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_config(path: &Path, vendor: &str, api_key: &str) {
        std::fs::write(
            path,
            format!(
                r#"{{"vendor": "{vendor}", "api_key": "{api_key}", "policy": {{"bash_timeout_secs": 99}}}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn test_load_expands_env_and_save_preserves_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // SAFETY: 测试进程内设置环境变量
        unsafe { std::env::set_var("BAIJI_TUI_TEST_KEY", "sk-live") };
        write_config(&path, "glm", "$BAIJI_TUI_TEST_KEY");

        let settings = load(&path).unwrap();
        assert_eq!(settings.vendor, "glm");
        assert_eq!(settings.api_key, "sk-live"); // 已展开

        // 保存：更新 vendor/endpoint/model，未知字段 policy 保留
        let updated = RuntimeSettings {
            vendor: "glm".to_string(),
            base_url: None,
            protocol: None,
            endpoint: Some("coding".to_string()),
            model: Some("glm-4.7".to_string()),
            api_key: "sk-live".to_string(),
            thinking: None,
            external_agents: Vec::new(),
        };
        save(&path, &updated, KeyUpdate::Keep, None).unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["endpoint"], "coding");
        assert_eq!(value["model"], "glm-4.7");
        // 展开后的明文 Key 绝不回写，$ENV 引用保持原样
        assert_eq!(value["api_key"], "$BAIJI_TUI_TEST_KEY");
        assert!(!raw.contains("sk-live"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(value["policy"]["bash_timeout_secs"], 99, "未知字段保留");

        // endpoint/model 置 None → 字段移除
        let cleared = RuntimeSettings {
            endpoint: None,
            model: None,
            ..updated
        };
        save(&path, &cleared, KeyUpdate::Keep, None).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value.get("endpoint").is_none());
        assert!(value.get("model").is_none());

        // 显式输入的新 Key 才写入
        save(&path, &cleared, KeyUpdate::Set("sk-typed"), None).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["api_key"], "sk-typed");

        // 切换厂商未输入 Key → 移除字段（回退到新厂商的环境变量）
        save(&path, &cleared, KeyUpdate::Remove, None).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value.get("api_key").is_none());
    }

    #[test]
    fn model_only_change_keeps_the_configured_vendor_alias_and_raw_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"vendor":"zhipu","endpoint":null,"api_key":"$SYNTHETIC_TEST_KEY","model":"a"}"#,
        )
        .unwrap();
        let mut settings = load(&path).unwrap();
        settings.vendor = "glm".into();
        settings.model = Some("b".into());
        save(&path, &settings, KeyUpdate::Keep, None).unwrap();
        let raw = config_file::read(&path).unwrap();
        assert_eq!(
            raw,
            serde_json::json!({"vendor":"zhipu","endpoint":null,"api_key":"$SYNTHETIC_TEST_KEY","model":"b"})
        );
    }

    #[test]
    fn scoped_edits_preserve_unrelated_global_fields_and_hidden_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"vendor":"glm","model":"global","api_key":"sensitive","other":[42]}"#,
        )
        .unwrap();
        let mut settings = load(&path).unwrap();
        assert!(!format!("{settings:?}").contains("sensitive"));
        settings.model = Some("from-project".into());
        settings.thinking = Some(baiji_ai::ThinkingLevel::High);
        save_thinking(&path, Some(baiji_ai::ThinkingLevel::Low)).unwrap();
        let after = load(&path).unwrap();
        assert_eq!(after.model.as_deref(), Some("global"));
        assert_eq!(after.thinking, Some(baiji_ai::ThinkingLevel::Low));
        save(&path, &settings, KeyUpdate::Keep, None).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["thinking"], "low");
        assert_eq!(value["other"][0], 42);
        assert_eq!(value["api_key"], "sensitive");
    }

    #[cfg(unix)]
    #[test]
    fn settings_update_follows_the_config_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("actual.json");
        let link = dir.path().join("config.json");
        write_config(&target, "glm", "dummy");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        save_thinking(&link, Some(baiji_ai::ThinkingLevel::High)).unwrap();
        assert!(link.is_symlink());
        assert_eq!(
            load(&target).unwrap().thinking,
            Some(baiji_ai::ThinkingLevel::High)
        );
    }

    #[test]
    fn invalid_gateway_is_rejected_by_startup_preflight_and_switching() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"vendor":"glm","model":"mock","base_url":"not a url","api_key":"dummy"}"#,
        )
        .unwrap();
        let mut config = crate::AppConfig::load_with_project(&path, Path::new("")).unwrap();
        assert!(matches!(
            config.check_provider(&|_| None),
            Err(crate::config::SetupIssue::InvalidBaseUrl)
        ));
        assert!(config.resolve().is_err());
        assert!(provider_config(&load(&path).unwrap()).is_err());
    }

    #[test]
    fn startup_and_interactive_routes_agree_for_automatic_and_explicit_protocols() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for (config, expected) in [
            (
                serde_json::json!({"vendor":"opencode","model":"claude-test","api_key":"dummy"}),
                baiji_ai::Protocol::Anthropic,
            ),
            (
                serde_json::json!({"vendor":"zen","model":"gpt-5","api_key":"dummy"}),
                baiji_ai::Protocol::OpenAIResponses,
            ),
            (
                serde_json::json!({"vendor":"opencode","model":"claude-test","protocol":"chat","base_url":"https://custom.invalid/v4","api_key":"dummy"}),
                baiji_ai::Protocol::OpenAIChat,
            ),
        ] {
            std::fs::write(&path, config.to_string()).unwrap();
            let startup = crate::AppConfig::load_with_project(&path, Path::new(""))
                .unwrap()
                .resolve()
                .unwrap()
                .config;
            let interactive = provider_config(&load(&path).unwrap()).unwrap();
            assert_eq!(startup.protocol, expected);
            assert_eq!(startup.protocol, interactive.protocol);
            assert_eq!(startup.model, interactive.model);
            assert_eq!(startup.base_url, interactive.base_url);
        }
    }

    #[test]
    fn test_build_provider_routes_endpoint() {
        let settings = RuntimeSettings {
            vendor: "glm".to_string(),
            base_url: None,
            protocol: None,
            endpoint: Some("coding".to_string()),
            model: Some("glm-4.7".to_string()),
            api_key: "sk-test".to_string(),
            thinking: None,
            external_agents: Vec::new(),
        };
        let provider = baiji_ai::build_provider(provider_config(&settings).unwrap()).unwrap();
        assert_eq!(provider.protocol(), baiji_ai::Protocol::OpenAIChat);
        assert_eq!(provider.model(), "glm-4.7");

        let custom = RuntimeSettings {
            base_url: Some("https://custom.test/gateway".to_owned()),
            protocol: Some("responses".to_owned()),
            ..settings.clone()
        };
        for config in [
            provider_config(&custom).unwrap(),
            route(&custom, "").unwrap(),
        ] {
            assert_eq!(config.base_url, "https://custom.test/gateway");
            assert_eq!(config.protocol, baiji_ai::Protocol::OpenAIResponses);
        }

        // 缺 Key / 缺 model 的报错
        let bad = RuntimeSettings {
            api_key: String::new(),
            thinking: None,
            external_agents: Vec::new(),
            ..settings.clone()
        };
        assert!(provider_config(&bad).is_err());
        let bad = RuntimeSettings {
            model: None,
            ..settings
        };
        assert!(provider_config(&bad).is_err());
    }

    #[test]
    fn test_status_hint() {
        let settings = RuntimeSettings {
            vendor: "glm".to_string(),
            base_url: None,
            protocol: None,
            endpoint: None,
            model: Some("glm-4.7".to_string()),
            api_key: String::new(),
            thinking: None,
            external_agents: Vec::new(),
        };
        assert_eq!(status_hint(&settings), "智谱 GLM · glm-4.7");
        let settings = RuntimeSettings {
            model: None,
            ..settings
        };
        assert!(status_hint(&settings).contains("auto"));
    }
}
