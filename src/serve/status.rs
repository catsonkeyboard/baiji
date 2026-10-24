//! 不联网的状态检查：读 baiji 的配置，判断一次运行能不能开始。
//!
//! 只读本机文件和环境变量，不访问网络，也不调用会生成模板文件的
//! `AppConfig::load()`。读不到、读坏、缺密钥时给出中文原因，桌宠的设置窗口直接显示。

use crate::config::AppConfig;
use serde_json::{Value, json};
use std::path::Path;

/// 提示用户怎么让桌宠读到密钥：从访达打开的桌宠不继承终端里的环境变量
pub const ENV_HINT: &str =
    "。在 ~/.baiji/config.json 里直接写密钥，或用 launchctl setenv 设置后重启桌宠";

/// `status` 方法的返回内容
#[derive(Debug, Clone, PartialEq)]
pub struct StatusInfo {
    pub version: String,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub ready: bool,
    pub reason: Option<String>,
}

impl StatusInfo {
    /// `{version, vendor, model, ready, reason?}`：vendor/model 为 None 时写 null，reason 为 None 时不写
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "version": self.version,
            "vendor": self.vendor,
            "model": self.model,
            "ready": self.ready,
        });
        if let (Some(reason), Some(map)) = (&self.reason, value.as_object_mut()) {
            map.insert("reason".to_string(), json!(reason));
        }
        value
    }
}

/// 检查没通过：原因，以及此时已经读到的配置（`status_of` 要用它报告厂商和模型）
struct Failure {
    reason: String,
    // 装箱：配置结构很大，不让它撑大 Result 的错误分支
    config: Option<Box<AppConfig>>,
}

impl Failure {
    /// 配置读到之后才发现的问题
    fn with_config(reason: String, config: AppConfig) -> Self {
        Self {
            reason,
            config: Some(Box::new(config)),
        }
    }

    /// 连配置都没读到
    fn without_config(reason: String) -> Self {
        Self {
            reason,
            config: None,
        }
    }
}

/// 按顺序做五项检查，成功时返回（必要时补上了环境变量里密钥的）配置
fn check(
    global: &Path,
    project: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<AppConfig, Failure> {
    // 1. 全局配置文件必须存在
    if !global.exists() {
        return Err(Failure::without_config(
            "没有找到 baiji 的配置（~/.baiji/config.json）：在终端运行 baiji 完成配置".to_string(),
        ));
    }

    // 2. 读取并合并配置（项目路径为空串时 exists() 为 false，等于不合并）
    let mut cfg = AppConfig::load_with_project(global, project.unwrap_or(Path::new("")))
        .map_err(|e| Failure::without_config(format!("baiji 的配置读取失败：{e:#}")))?;

    // 3. 密钥写成了没展开的环境变量：从访达打开的桌宠读不到终端里的环境变量
    if let Some(key) = cfg.api_key.as_deref().filter(|k| k.trim().starts_with('$')) {
        let reason =
            format!("baiji 的密钥写的是环境变量 {key}，从访达打开的桌宠读不到它{ENV_HINT}");
        return Err(Failure::with_config(reason, cfg));
    }

    // 4. 配置里没有密钥：看厂商推荐的环境变量，读到了就写进配置，
    //    这样后面的 resolve() 用的就是这里检查过的值，而不是它自己再读一遍进程环境
    let has_key = cfg.api_key.as_deref().is_some_and(|k| !k.is_empty());
    if !has_key && let Some(vendor) = baiji_ai::find_vendor(&cfg.vendor) {
        match env(vendor.api_key_env).filter(|k| !k.is_empty()) {
            Some(key) => cfg.api_key = Some(key),
            None => {
                let reason = format!(
                    "baiji 没有密钥：配置里没有 api_key，也读不到环境变量 {}{ENV_HINT}",
                    vendor.api_key_env
                );
                return Err(Failure::with_config(reason, cfg));
            }
        }
    }

    // 5. 其余问题（未知厂商、协议、端点等）交给 resolve() 校验
    if let Err(e) = cfg.resolve() {
        return Err(Failure::with_config(
            format!("baiji 的配置有误：{e:#}"),
            cfg,
        ));
    }
    Ok(cfg)
}

/// 读全局配置（+ 可选的项目配置），判断能否运行；Err 是给人看的原因（中文）。
///
/// `env` 用来查环境变量（真实入口传 `|k| std::env::var(k).ok()`）。
/// 密钥来自环境变量时，把它写进返回配置的 `api_key`，保证 `resolve()` 用的就是检查过的那个值
pub fn load_checked(
    global: &Path,
    project: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<AppConfig, String> {
    check(global, project, env).map_err(|failure| failure.reason)
}

/// 配置里的厂商：认得出就取预设的 id（别名归一），认不出就保留原文
fn vendor_of(cfg: &AppConfig) -> String {
    baiji_ai::find_vendor(&cfg.vendor).map_or_else(|| cfg.vendor.clone(), |v| v.id.to_string())
}

/// 配置里的模型：写了就用它，否则取所选端点的默认模型，都没有就是 None（运行时再自动选）
fn model_of(cfg: &AppConfig) -> Option<String> {
    if let Some(model) = cfg.model.as_ref().filter(|m| !m.trim().is_empty()) {
        return Some(model.clone());
    }
    let vendor = baiji_ai::find_vendor(&cfg.vendor)?;
    let endpoint = vendor.find_endpoint(cfg.endpoint.as_deref()?)?;
    endpoint.default_model.map(str::to_string)
}

/// `status` 方法：不联网，只看本机配置
pub fn status_of(
    global: &Path,
    project: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> StatusInfo {
    let version = env!("CARGO_PKG_VERSION").to_string();
    match check(global, project, env) {
        Ok(cfg) => StatusInfo {
            version,
            vendor: Some(vendor_of(&cfg)),
            model: model_of(&cfg),
            ready: true,
            reason: None,
        },
        Err(failure) => StatusInfo {
            version,
            vendor: failure.config.as_deref().map(vendor_of),
            model: failure.config.as_deref().and_then(model_of),
            ready: false,
            reason: Some(failure.reason),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    /// 在目录里写一份 config.json 并返回路径
    fn write(dir: &Path, json: &str) -> PathBuf {
        let path = dir.join("config.json");
        std::fs::write(&path, json).unwrap();
        path
    }

    /// 什么环境变量都读不到：测试不依赖本机真实的环境变量
    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn test_missing_config() {
        let dir = tempfile::tempdir().unwrap();
        let s = status_of(&dir.path().join("config.json"), None, &none);
        assert!(!s.ready);
        assert_eq!(
            s.reason.as_deref(),
            Some("没有找到 baiji 的配置（~/.baiji/config.json）：在终端运行 baiji 完成配置")
        );
        assert_eq!(s.vendor, None);
        assert_eq!(s.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn test_malformed_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(
            status_of(&path, None, &none)
                .reason
                .unwrap()
                .starts_with("baiji 的配置读取失败：")
        );
    }

    #[test]
    fn test_unexpanded_env_key_explains_finder_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"vendor":"glm","api_key":"$PET_TEST_SURELY_UNSET_KEY"}"#,
        );
        let s = status_of(&path, None, &none);
        assert!(!s.ready);
        let reason = s.reason.unwrap();
        assert!(reason.contains("$PET_TEST_SURELY_UNSET_KEY"), "{reason}");
        assert!(reason.ends_with(ENV_HINT), "{reason}");
        assert_eq!(s.vendor.as_deref(), Some("glm"));
    }

    #[test]
    fn test_missing_key_names_the_vendor_env_var() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"glm"}"#);
        let reason = status_of(&path, None, &none).reason.unwrap();
        assert!(
            reason.contains("ZHIPU_API_KEY") && reason.contains("launchctl setenv"),
            "{reason}"
        );
    }

    #[test]
    fn test_key_from_env_is_ready_and_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"glm","model":"glm-4.6"}"#);
        let env = |k: &str| (k == "ZHIPU_API_KEY").then(|| "sk-env".to_string());
        let s = status_of(&path, None, &env);
        assert!(s.ready, "{:?}", s.reason);
        assert_eq!(s.model.as_deref(), Some("glm-4.6"));
        assert_eq!(
            load_checked(&path, None, &env).unwrap().api_key.as_deref(),
            Some("sk-env")
        );
    }

    #[test]
    fn test_unknown_vendor_is_a_config_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"nope","api_key":"sk"}"#);
        assert!(
            status_of(&path, None, &none)
                .reason
                .unwrap()
                .starts_with("baiji 的配置有误：")
        );
    }

    #[test]
    fn test_to_json_omits_reason_when_ready() {
        let s = StatusInfo {
            version: "1.0.0".into(),
            vendor: Some("glm".into()),
            model: None,
            ready: true,
            reason: None,
        };
        assert_eq!(
            s.to_json(),
            json!({"version": "1.0.0", "vendor": "glm", "model": null, "ready": true})
        );
    }

    #[test]
    fn test_missing_config_writes_no_template() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        status_of(&path, None, &none);
        assert!(!path.exists(), "状态检查不应生成模板文件");
    }

    #[test]
    fn test_vendor_alias_reports_the_preset_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"zhipu","api_key":"sk"}"#);
        let s = status_of(&path, None, &none);
        assert!(s.ready, "{:?}", s.reason);
        assert_eq!(s.vendor.as_deref(), Some("glm"));
        assert_eq!(s.model, None);
    }

    #[test]
    fn test_unknown_vendor_keeps_the_raw_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"nope","api_key":"sk"}"#);
        assert_eq!(
            status_of(&path, None, &none).vendor.as_deref(),
            Some("nope")
        );
    }

    #[test]
    fn test_model_falls_back_to_the_endpoint_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"vendor":"kimi","endpoint":"coding","api_key":"sk"}"#,
        );
        let s = status_of(&path, None, &none);
        assert!(s.ready, "{:?}", s.reason);
        assert_eq!(s.model.as_deref(), Some("kimi-for-coding"));
        // 配置里写了模型就以它为准
        let path = write(
            dir.path(),
            r#"{"vendor":"kimi","endpoint":"coding","model":"k2","api_key":"sk"}"#,
        );
        assert_eq!(status_of(&path, None, &none).model.as_deref(), Some("k2"));
    }

    #[test]
    fn test_empty_env_key_counts_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"glm"}"#);
        let env = |_: &str| Some(String::new());
        let s = status_of(&path, None, &env);
        assert!(!s.ready);
        assert!(s.reason.unwrap().contains("ZHIPU_API_KEY"));
    }

    #[test]
    fn test_explicit_key_wins_over_env() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"glm","api_key":"sk-file"}"#);
        let env = |_: &str| Some("sk-env".to_string());
        assert_eq!(
            load_checked(&path, None, &env).unwrap().api_key.as_deref(),
            Some("sk-file")
        );
    }

    #[test]
    fn test_failed_check_still_reports_vendor_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), r#"{"vendor":"glm","model":"glm-4.6"}"#);
        let s = status_of(&path, None, &none);
        assert!(!s.ready);
        assert_eq!(s.vendor.as_deref(), Some("glm"));
        assert_eq!(s.model.as_deref(), Some("glm-4.6"));
    }

    #[test]
    fn test_project_config_is_merged() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(dir.path(), r#"{"vendor":"glm","api_key":"sk"}"#);
        let project = dir.path().join("project.json");
        std::fs::write(&project, r#"{"model":"glm-5"}"#).unwrap();
        let s = status_of(&global, Some(&project), &none);
        assert!(s.ready, "{:?}", s.reason);
        assert_eq!(s.model.as_deref(), Some("glm-5"));
    }

    #[test]
    fn test_to_json_includes_reason_when_not_ready() {
        let s = StatusInfo {
            version: "1.0.0".into(),
            vendor: None,
            model: None,
            ready: false,
            reason: Some("没配置".into()),
        };
        assert_eq!(
            s.to_json(),
            json!({"version": "1.0.0", "vendor": null, "model": null, "ready": false, "reason": "没配置"})
        );
    }
}
