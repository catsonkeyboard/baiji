//! 首次配置只读全局文件，保留未展开的 JSON，完成确认前不创建目录或启动运行时。
use crate::{AppConfig, ConfigConflict, config::SetupIssue, config_file};
use anyhow::{Context, Result, ensure};
use baiji_ai::{ProviderConfig, VendorPreset};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Setup {
    path: PathBuf,
    original: Value,
    initial: AppConfig,
    new: bool,
}

/// 密钥可能是环境变量引用。展开后的值只用于当前进程。
pub struct Selection<'a> {
    pub vendor: &'a VendorPreset,
    pub endpoint: Option<&'a str>,
    pub key: &'a str,
    pub model: Option<&'a str>,
    pub language: &'a str,
}

fn decode(mut raw: Value) -> Result<AppConfig> {
    if let Some(map) = raw.as_object_mut() {
        map.remove("model_profiles");
    }
    config_file::expand_values(&mut raw);
    // 解析错误可能包含用户的配置值，不向终端转发原始内容。
    serde_json::from_value(raw)
        .ok()
        .context("Invalid global configuration")
}

impl Setup {
    pub fn open(path: &Path) -> Result<Self> {
        let new = !path.try_exists()?;
        let original = if new {
            serde_json::from_str(&AppConfig::template())?
        } else {
            config_file::read(path)?
        };
        ensure!(
            original.is_object() && (original["ui"].is_null() || original["ui"].is_object()),
            "Invalid global configuration"
        );
        let initial = decode(original.clone())?;
        Ok(Self {
            path: path.into(),
            original,
            initial,
            new,
        })
    }

    pub fn initial(&self) -> &AppConfig {
        &self.initial
    }

    pub fn needs_setup(&self) -> bool {
        self.new
            || matches!(
                self.initial
                    .clone()
                    .check_provider(&|name| std::env::var(name).ok()),
                Err(SetupIssue::MissingKey(_)
                    | SetupIssue::UnresolvedKey
                    | SetupIssue::ModelRequired)
            )
    }

    pub fn custom_route(&self) -> bool {
        [
            self.initial.base_url.as_deref(),
            self.initial.protocol.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| !s.trim().is_empty())
    }

    pub fn same_vendor(&self, vendor: &VendorPreset) -> bool {
        baiji_ai::find_vendor(&self.initial.vendor).is_some_and(|current| current.id == vendor.id)
    }

    pub fn has_saved_key(&self, vendor: &VendorPreset) -> bool {
        !self.new
            && self.same_vendor(vendor)
            && self
                .initial
                .api_key
                .as_deref()
                .is_some_and(|k| !k.trim().is_empty())
    }

    pub fn can_select(&self, vendor: &VendorPreset) -> bool {
        !self.custom_route() || self.same_vendor(vendor)
    }

    fn candidate(&self, choice: &Selection<'_>) -> Result<(Value, AppConfig)> {
        ensure!(
            self.can_select(choice.vendor),
            "Custom route belongs to the configured vendor"
        );
        ensure!(matches!(choice.language, "en" | "zh"), "Invalid language");
        let mut raw = self.original.clone();
        let same = self.same_vendor(choice.vendor);
        if !same {
            raw["vendor"] = json!(choice.vendor.id);
        }
        if !same
            || choice.endpoint.unwrap_or("api") != self.initial.endpoint.as_deref().unwrap_or("api")
        {
            raw["endpoint"] = json!(choice.endpoint);
        }
        let typed = choice.key.trim();
        if choice.vendor.subscription() {
            ensure!(typed.is_empty(), "ChatGPT uses codex login");
            raw["api_key"] = Value::Null;
        } else if !typed.is_empty() {
            ensure!(!typed.chars().any(char::is_control), "Invalid API key");
            raw["api_key"] = json!(typed);
        } else if !self.has_saved_key(choice.vendor) {
            raw["api_key"] = json!(format!("${}", choice.vendor.api_key_env));
        }
        if !same {
            raw["vision_model"] = if choice.vendor.subscription() {
                json!(choice.model)
            } else {
                Value::Null
            };
        }
        if !same || choice.model != self.initial.model.as_deref() {
            raw["model"] = json!(choice.model);
        }
        if raw["ui"]["language"].is_null()
            || self.initial.ui.as_ref().map(|ui| ui.language.as_str()) != Some(choice.language)
        {
            raw["ui"]["language"] = json!(choice.language);
        }
        let cfg = decode(raw.clone())?;
        ensure!(
            choice.vendor.subscription()
                || cfg
                    .api_key
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control)),
            "Missing or invalid API key"
        );
        Ok((raw, cfg))
    }

    /// 只构造请求参数，不联网。只有用户选择探测后才请求当前端点。
    pub fn provider(&self, choice: &Selection<'_>) -> Result<ProviderConfig> {
        Ok(self.candidate(choice)?.1.resolve()?.config)
    }

    pub fn save(&self, choice: &Selection<'_>) -> Result<AppConfig> {
        let model = choice.model.context("Missing model")?;
        ensure!(
            !model.trim().is_empty()
                && !model.contains('$')
                && !model.chars().any(char::is_control),
            "Invalid model name"
        );
        let (next, config) = self.candidate(choice)?;
        let route = config.resolve()?.config;
        ensure!(
            route.model == model && model != route.api_key,
            "Invalid model selection"
        );
        if self.new {
            let bytes = serde_json::to_string_pretty(&next)? + "\n";
            if !config_file::create_if_absent(&self.path, || bytes)? {
                return Err(ConfigConflict::Changed.into());
            }
        } else {
            config_file::update_checked(&self.path, |map| {
                if self.original.as_object() != Some(map) {
                    return Err(ConfigConflict::Changed.into());
                }
                *map = next.as_object().context("Invalid configuration")?.clone();
                Ok(())
            })?;
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glm() -> Selection<'static> {
        Selection {
            vendor: baiji_ai::find_vendor("glm").unwrap(),
            endpoint: Some("coding"),
            key: "$HOME",
            model: Some("CaseSensitive-1"),
            language: "zh",
        }
    }

    #[test]
    fn first_save_preserves_reference_defaults_and_file_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/config.json");
        let setup = Setup::open(&path).unwrap();
        assert!(setup.needs_setup());
        assert!(!path.parent().unwrap().exists());
        assert!(
            setup
                .provider(&Selection {
                    key: "$BAIJI_SETUP_TEST_UNSET_8075",
                    ..glm()
                })
                .is_err()
        );
        assert!(!path.exists());
        setup.save(&glm()).unwrap();
        let raw = config_file::read(&path).unwrap();
        assert_eq!(raw["api_key"], "$HOME");
        assert_eq!(raw["ui"]["language"], "zh");
        assert_eq!(raw["endpoint"], "coding");
        assert_eq!(raw["model"], "CaseSensitive-1");
        assert_eq!(
            raw["policy"]["require_confirmation_tools"],
            json!(["bash", "write", "edit"])
        );
        assert!(!Setup::open(&path).unwrap().needs_setup());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn existing_gateway_and_unknown_fields_survive_same_vendor_setup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let raw = json!({"vendor":"zhipu","api_key":"$HOME","base_url":"https://gateway.invalid/v1",
            "protocol":"chat","vision_model":"vision","ui":{"theme":"light","extra":42},
            "policy":{"allowed_paths":["$HOME"]},"unknown":{"field":"$HOME"}});
        std::fs::write(&path, raw.to_string()).unwrap();
        let setup = Setup::open(&path).unwrap();
        let other = Selection {
            vendor: baiji_ai::find_vendor("openai").unwrap(),
            endpoint: None,
            ..glm()
        };
        assert!(setup.provider(&other).is_err());
        assert!(setup.save(&other).is_err());
        setup.save(&Selection { key: "", ..glm() }).unwrap();
        let saved = config_file::read(&path).unwrap();
        for field in [
            "vendor",
            "api_key",
            "base_url",
            "protocol",
            "vision_model",
            "policy",
            "unknown",
        ] {
            assert_eq!(saved[field], raw[field]);
        }
        assert_eq!(
            saved["ui"],
            json!({"language":"zh","theme":"light","extra":42})
        );
    }

    #[test]
    fn stale_setup_never_overwrites_a_new_or_edited_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let a = Setup::open(&path).unwrap();
        let b = Setup::open(&path).unwrap();
        a.save(&glm()).unwrap();
        assert!(matches!(
            b.save(&glm()).unwrap_err().downcast_ref(),
            Some(ConfigConflict::Changed)
        ));
        let editing = Setup::open(&path).unwrap();
        let original = r#"{"vendor":"glm","ui":{"language":"en"}}"#;
        std::fs::write(&path, original).unwrap();
        assert!(matches!(
            editing.save(&glm()).unwrap_err().downcast_ref(),
            Some(ConfigConflict::Changed)
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::write(&path, "{").unwrap();
        assert!(Setup::open(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
    }
}
