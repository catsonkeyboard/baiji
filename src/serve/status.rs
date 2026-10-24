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

/// 厂商不能自动选模型、配置里又没写模型时的原因
const NO_MODEL_REASON: &str =
    "baiji 没有配置模型：这个厂商不能自动选择模型，请在 ~/.baiji/config.json 里写上 model";

/// `status` 方法的返回内容
#[derive(Debug, Clone, PartialEq)]
pub struct StatusInfo {
    pub version: String,
    pub vendor: Option<String>,
    pub model: Option<String>,
    /// 看图模型（配置里的 `vision_model`，去掉空白后非空才算）；没配就是 None
    pub vision_model: Option<String>,
    pub ready: bool,
    pub reason: Option<String>,
}

impl StatusInfo {
    /// `{version, vendor, model, visionModel, ready, reason?}`：vendor/model/visionModel 为 None 时写 null
    /// （键总是在），reason 为 None 时不写
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "version": self.version,
            "vendor": self.vendor,
            "model": self.model,
            "visionModel": self.vision_model,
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

/// 按顺序做六项检查，成功时返回（必要时补上了环境变量里密钥的）配置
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
        // 只显示变量引用本身，不把整段原文（可能带着紧跟其后的明文）露到界面上
        let var = env_ref_token(key);
        let reason =
            format!("baiji 的密钥写的是环境变量 {var}，从访达打开的桌宠读不到它{ENV_HINT}");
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

    // 6. 厂商不能自动选模型，配置和所选端点又都没给模型：运行时一定选不出来
    if let Some(vendor) = baiji_ai::find_vendor(&cfg.vendor)
        && cannot_pick_model(vendor, &cfg)
    {
        return Err(Failure::with_config(NO_MODEL_REASON.to_string(), cfg));
    }
    Ok(cfg)
}

/// 密钥开头的环境变量引用：`$NAME`（`$` 加字母数字下划线）或 `${NAME}`（到第一个 `}`，含它）。
/// 调用方保证 `key`（去掉首尾空白后）以 `$` 开头；`${` 没有闭合的 `}` 时只取 `${` 后的变量名字符。
fn env_ref_token(key: &str) -> &str {
    let key = key.trim();
    // 从头数起连续的变量名字符（字母数字下划线）占多少字节
    let name_len = |s: &str| {
        s.char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
            .map_or(s.len(), |(i, _)| i)
    };
    match key.strip_prefix("${") {
        Some(braced) => match braced.find('}') {
            Some(close) => &key[..2 + close + 1],
            None => &key[..2 + name_len(braced)],
        },
        // 以 `$` 开头（1 字节）
        None => &key[..1 + name_len(&key[1..])],
    }
}

/// 这个厂商不能自动发现模型，而配置（含所选端点的默认模型）里也没有模型
fn cannot_pick_model(vendor: &baiji_ai::VendorPreset, cfg: &AppConfig) -> bool {
    !vendor.model_discovery && model_of(cfg).is_none()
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
            vision_model: cfg.vision_model().map(str::to_string),
            ready: true,
            reason: None,
        },
        Err(failure) => StatusInfo {
            version,
            vendor: failure.config.as_deref().map(vendor_of),
            model: failure.config.as_deref().and_then(model_of),
            // 全局配置没读到（不存在、写坏）时没有配置可看，就是 None
            vision_model: failure
                .config
                .as_deref()
                .and_then(AppConfig::vision_model)
                .map(str::to_string),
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
    fn test_unexpanded_env_key_shows_only_the_variable_name() {
        let dir = tempfile::tempdir().unwrap();
        for (key, shown, hidden) in [
            (
                "$BAIJI_SURELY_UNSET_VAR-suffix",
                "$BAIJI_SURELY_UNSET_VAR",
                "-suffix",
            ),
            (
                "${BAIJI_SURELY_UNSET_VAR}-suffix",
                "${BAIJI_SURELY_UNSET_VAR}",
                "-suffix",
            ),
            (
                "  $BAIJI_SURELY_UNSET_VAR sk-plain-text",
                "$BAIJI_SURELY_UNSET_VAR",
                "sk-plain-text",
            ),
        ] {
            let path = write(
                dir.path(),
                &format!(r#"{{"vendor":"glm","api_key":"{key}"}}"#),
            );
            let s = status_of(&path, None, &none);
            assert!(!s.ready);
            let reason = s.reason.unwrap();
            assert!(
                reason.contains(&format!("环境变量 {shown}，")),
                "key {key:?}: {reason}"
            );
            assert!(!reason.contains(hidden), "key {key:?}: {reason}");
            assert!(reason.ends_with(ENV_HINT), "key {key:?}: {reason}");
        }
    }

    #[test]
    fn test_env_ref_token_edge_cases() {
        assert_eq!(env_ref_token("$"), "$");
        assert_eq!(env_ref_token("$-x"), "$");
        assert_eq!(env_ref_token("${}x"), "${}");
        // 没有闭合的 `}`：只取变量名字符
        assert_eq!(env_ref_token("${FOO-oops"), "${FOO");
        assert_eq!(env_ref_token("$A_b9"), "$A_b9");
        // 变量名只认 ASCII 字母数字下划线
        assert_eq!(env_ref_token("$KEY密钥"), "$KEY");
        assert_eq!(env_ref_token("${密}后面"), "${密}");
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
            vision_model: None,
            ready: true,
            reason: None,
        };
        assert_eq!(
            s.to_json(),
            json!({"version": "1.0.0", "vendor": "glm", "model": null, "visionModel": null, "ready": true})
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

    /// 测试专用：目前内置预设的 model_discovery 全是 true，没法用真实厂商走到
    /// "不能自动选模型"这条分支，所以自己造一个不支持发现的预设
    static NO_DISCOVERY: baiji_ai::VendorPreset = baiji_ai::VendorPreset {
        id: "no-discovery",
        display_name: "No Discovery",
        protocol: baiji_ai::Protocol::OpenAIChat,
        base_url: "http://127.0.0.1:9",
        variants: &[],
        api_key_env: "NO_DISCOVERY_KEY",
        model_discovery: false,
        default_model: None,
        model_hints: &[],
        aliases: &[],
    };

    #[test]
    fn test_cannot_pick_model_when_discovery_is_off_and_no_model_is_set() {
        let cfg = |json: &str| serde_json::from_str::<AppConfig>(json).unwrap();
        // 不支持发现 + 没写模型 → 选不出来
        assert!(cannot_pick_model(
            &NO_DISCOVERY,
            &cfg(r#"{"vendor":"glm"}"#)
        ));
        assert!(cannot_pick_model(
            &NO_DISCOVERY,
            &cfg(r#"{"vendor":"glm","model":"  "}"#)
        ));
        // 写了模型就行
        assert!(!cannot_pick_model(
            &NO_DISCOVERY,
            &cfg(r#"{"vendor":"glm","model":"glm-4.6"}"#)
        ));
        // 支持发现的厂商：没写模型也能在运行时选
        let glm = baiji_ai::find_vendor("glm").unwrap();
        assert!(glm.model_discovery);
        assert!(!cannot_pick_model(glm, &cfg(r#"{"vendor":"glm"}"#)));
        // 端点自带默认模型（kimi coding）算有模型
        let kimi = baiji_ai::find_vendor("kimi").unwrap();
        let kimi_cfg = cfg(r#"{"vendor":"kimi","endpoint":"coding"}"#);
        assert!(!cannot_pick_model(kimi, &kimi_cfg));
        // 原因文案是约定好的
        assert_eq!(
            NO_MODEL_REASON,
            "baiji 没有配置模型：这个厂商不能自动选择模型，请在 ~/.baiji/config.json 里写上 model"
        );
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
            vision_model: Some("glm-4.6v".into()),
            ready: false,
            reason: Some("没配置".into()),
        };
        assert_eq!(
            s.to_json(),
            json!({"version": "1.0.0", "vendor": null, "model": null, "visionModel": "glm-4.6v", "ready": false, "reason": "没配置"})
        );
    }

    #[test]
    fn test_status_reports_the_vision_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"vendor":"glm","api_key":"sk","model":"m","vision_model":"glm-4.6v"}"#,
        );
        let s = status_of(&path, None, &none);
        assert!(s.ready, "{:?}", s.reason);
        assert_eq!(s.vision_model.as_deref(), Some("glm-4.6v"));
        assert_eq!(s.to_json()["visionModel"], "glm-4.6v");

        // 没写：键还在，值是 null
        let path = write(dir.path(), r#"{"vendor":"glm","api_key":"sk","model":"m"}"#);
        let s = status_of(&path, None, &none);
        assert_eq!(s.vision_model, None);
        let json = s.to_json();
        assert!(json.as_object().unwrap().contains_key("visionModel"));
        assert_eq!(json["visionModel"], Value::Null);

        // 只有空白等于没写
        let path = write(
            dir.path(),
            r#"{"vendor":"glm","api_key":"sk","model":"m","vision_model":"  "}"#,
        );
        assert_eq!(status_of(&path, None, &none).vision_model, None);
    }

    #[test]
    fn test_status_vision_model_comes_from_the_merged_config() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            r#"{"vendor":"glm","api_key":"sk","model":"m","vision_model":"global-v"}"#,
        );
        let project = dir.path().join("project.json");
        std::fs::write(&project, r#"{"vision_model":"project-v"}"#).unwrap();
        let s = status_of(&global, Some(&project), &none);
        assert_eq!(s.vision_model.as_deref(), Some("project-v"));
    }

    #[test]
    fn test_failed_check_still_reports_the_vision_model() {
        let dir = tempfile::tempdir().unwrap();
        // 没有密钥：检查没通过，但配置读到了
        let path = write(
            dir.path(),
            r#"{"vendor":"glm","model":"m","vision_model":"glm-4.6v"}"#,
        );
        let s = status_of(&path, None, &none);
        assert!(!s.ready);
        assert_eq!(s.vision_model.as_deref(), Some("glm-4.6v"));
        // 全局配置读失败（文件不存在、JSON 写坏）：没有看图模型
        let missing = status_of(&dir.path().join("none.json"), None, &none);
        assert_eq!(missing.vision_model, None);
        let broken = write(dir.path(), "{ not json");
        assert_eq!(status_of(&broken, None, &none).vision_model, None);
    }
}
