use super::*;
use crate::{AutoContinueConfig, RuntimeSettings, SessionManager};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Default,
    Global,
    Project,
    Environment(&'static str),
}
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum DisplayValue {
    Missing,
    Automatic,
    Masked,
    Value(String),
    Count(usize),
    Variable(String, bool),
    Switch(bool),
    Off,
    Ignored,
    Open,
}
#[derive(Debug)]
pub struct Row {
    pub global: DisplayValue,
    pub project: DisplayValue,
    pub effective: DisplayValue,
    pub active: DisplayValue,
    pub origin: Origin,
    pub pending: bool,
}
pub struct Preview {
    pub row: Row,
    pub new_value: DisplayValue,
    pub immediate: bool,
    pub overridden: bool,
    pub reset: bool,
}

/// Keep all secret-bearing data inside the application layer.
pub struct Live(Value);

impl Layers {
    pub(super) fn source(&self, f: Field) -> Origin {
        let key = f.key;
        if let Some((_, name)) = config::ENV_SWITCHES
            .iter()
            .find(|(k, _)| *k == key || *k == "hooks" && key.starts_with("hooks."))
            && config::switch_override(name).is_some()
        {
            return Origin::Environment(name);
        }
        if f.project_allowed()
            && self.project.as_ref().is_some_and(|p| {
                leaf(p, key).is_some()
                    || (key.starts_with("ui.") && p.get("ui") == Some(&Value::Null))
            })
        {
            Origin::Project
        } else if leaf(&self.global, key).is_some() {
            Origin::Global
        } else {
            Origin::Default
        }
    }
}

fn contains_reference(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('$'),
        Value::Array(a) => a.iter().any(contains_reference),
        Value::Object(m) => m.values().any(contains_reference),
        _ => false,
    }
}

fn display(f: Field, value: Option<&Value>) -> DisplayValue {
    use DisplayValue as D;
    let Some(value) = value else {
        return D::Missing;
    };
    if value.is_null() {
        return if f.key == "thinking" {
            D::Off
        } else {
            D::Automatic
        };
    }
    if let Some(name) = value.as_str().and_then(fields::variable) {
        return D::Variable(name.to_owned(), variable_set(name));
    }
    if f.masked() {
        return value.as_array().map_or(D::Masked, |a| D::Count(a.len()));
    }
    match value {
        Value::String(s) => D::Value(s.clone()),
        _ => D::Value(value.to_string()),
    }
}

fn variable_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|s| !s.trim().is_empty())
}

fn normalized(cfg: &AppConfig) -> Value {
    let mut value = serde_json::to_value(cfg).expect("serializable settings");
    value["routing"] = json!(cfg.routing);
    value["usage"] = json!(cfg.usage);
    value["ui"] = json!(cfg.ui.clone().unwrap_or_default());
    value["llm_compaction"] = json!(cfg.llm_compaction.unwrap_or(false));
    value["max_tokens"] = json!(cfg.max_tokens.unwrap_or(8192).max(1));
    value["retry"]["base_delay_ms"] = json!(cfg.retry.base_delay_ms.max(1));
    value["retry"]["max_delay_ms"] = json!(cfg.retry.max_delay_ms.max(1));
    value["model"] = json!(cfg.configured_model());
    value["vision_model"] = json!(cfg.vision_model());
    value["thinking"] = json!(cfg.thinking);
    value["endpoint"] = json!(cfg.endpoint.as_deref().unwrap_or("api"));
    value["policy"]["verify_repair_attempts"] = json!(cfg.policy.verify_repair_attempts.min(2));
    value["compaction"]["max_estimated_tokens"] = json!(cfg.compaction.max_estimated_tokens);
    value["external_agents"] = json!(cfg.external_agents.as_deref().unwrap_or_default());
    if let Some(vendor) = baiji_ai::find_vendor(&cfg.vendor) {
        value["vendor"] = json!(vendor.id);
        if !vendor.subscription() && cfg.api_key.as_deref().is_none_or(|s| s.is_empty()) {
            value["api_key"] = json!(std::env::var(vendor.api_key_env).ok());
        }
        if let Ok(route) = cfg.model_route(vendor, cfg.configured_model().unwrap_or("")) {
            value["protocol"] = json!(route.protocol.as_str());
            value["base_url"] = json!(route.base_url);
        }
    }
    value
}

fn make_row(f: Field, raw: &Layers, cfg: &AppConfig, effective: &Value, live: &Live) -> Row {
    use DisplayValue as D;
    let key = f.key;
    if matches!(f.kind, Kind::Environment | Kind::Action) {
        let state = if f.kind == Kind::Action {
            D::Open
        } else {
            config::switch_override(key)
                .map_or_else(|| D::Variable(key.into(), variable_set(key)), D::Switch)
        };
        return Row {
            global: D::Missing,
            project: D::Missing,
            origin: Origin::Default,
            active: state.clone(),
            effective: state,
            pending: false,
        };
    }
    let mut origin = raw.source(f);
    let global = leaf(&raw.global, key);
    let project = raw.project.as_ref().and_then(|p| leaf(p, key));
    let source = if origin == Origin::Project {
        project
    } else {
        global
    };
    let resolved = leaf(effective, key);
    let running = leaf(&live.0, key);
    let by_env = source.is_some_and(contains_reference);
    let mut chosen = if by_env && !matches!(origin, Origin::Environment(_)) {
        display(f, source)
    } else {
        display(f, resolved)
    };
    if f.kind == Kind::Key
        && global
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        && let Some(vendor) = baiji_ai::find_vendor(&cfg.vendor)
        && !vendor.subscription()
    {
        let name = vendor.api_key_env;
        chosen = D::Variable(name.into(), variable_set(name));
        origin = Origin::Environment(name);
    }
    let pending = running != resolved && !(key == "model" && resolved.is_some_and(Value::is_null));
    // When a reference is replaced, the running value may still be an
    // expansion from the old file. Never reveal the old expanded list.
    let active = if pending && matches!(f.kind, Kind::List) {
        running
            .and_then(Value::as_array)
            .map_or(D::Masked, |a| D::Count(a.len()))
    } else if by_env && !matches!(origin, Origin::Environment(_)) {
        D::Masked
    } else {
        display(f, running)
    };
    Row {
        global: display(f, global),
        project: if !f.project_allowed() && project.is_some() {
            D::Ignored
        } else {
            display(f, project)
        },
        effective: chosen,
        active,
        origin,
        pending,
    }
}

impl Center {
    pub fn live(
        &self,
        session: &SessionManager,
        settings: &RuntimeSettings,
        auto: AutoContinueConfig,
        verify: bool,
        theme: &str,
        language: &str,
    ) -> Live {
        let mut active = session
            .active_config
            .as_deref()
            .unwrap_or(&self.resolved)
            .clone();
        session.refresh_skill_settings(&mut active.skills);
        active.model = settings.model.clone();
        active.vendor = settings.vendor.clone();
        active.protocol = settings.protocol.clone();
        active.base_url = settings.base_url.clone();
        active.endpoint = settings.endpoint.clone();
        active.api_key = Some(settings.api_key.clone());
        active.thinking = session.thinking().map(|v| v.effort().to_owned());
        active.max_turns = session.max_turns();
        active.max_tokens = Some(session.max_response_tokens());
        active.ui = Some(config::UiConfig {
            theme: theme.into(),
            language: language.into(),
            ..active.ui.take().unwrap_or_default()
        });
        active.policy.auto_continue = auto.enabled;
        active.policy.auto_continue_max_turns = auto.max_turns;
        active.policy.auto_verify = verify;
        active.policy.verify_repair_attempts = session.verification().repairs;
        active.policy.verify_repair_turns = session.verification().repair_turns;
        active.policy.verify_full_workspace = session.verification().full_workspace;
        Live(normalized(&active))
    }

    pub fn live_ui(
        &self,
        session: &SessionManager,
        settings: &RuntimeSettings,
        auto: AutoContinueConfig,
        verify: bool,
        ui: &config::UiConfig,
    ) -> Live {
        let mut live = self.live(session, settings, auto, verify, &ui.theme, &ui.language);
        live.0["ui"] = json!(ui);
        live
    }

    pub fn rows(&self, live: &Live) -> Vec<Row> {
        let effective = normalized(&self.resolved);
        FIELDS
            .iter()
            .map(|&f| make_row(f, &self.original, &self.resolved, &effective, live))
            .collect()
    }

    pub fn initial(&self, key: &str, scope: Scope) -> Result<String> {
        let f = field(key).ok_or(Error::Invalid)?;
        self.check(scope, f)?;
        if f.masked() {
            return Ok(String::new());
        }
        let raw = match scope {
            Scope::Global => leaf(&self.original.global, key),
            Scope::Project => self.original.project.as_ref().and_then(|p| leaf(p, key)),
        };
        // Never seed a missing global field from a project override or an
        // expanded environment value.
        let defaults: AppConfig =
            serde_json::from_value(json!({"vendor":"glm"})).map_err(|_| Error::Invalid)?;
        let defaults = normalized(&defaults);
        let value = raw
            .or_else(|| leaf(&self.original.global, key))
            .or_else(|| leaf(&defaults, key));
        match display(f, value) {
            DisplayValue::Value(s) => Ok(s),
            DisplayValue::Off => Ok("off".into()),
            _ => Ok(String::new()),
        }
    }

    pub fn preview(&self, key: &str, scope: Scope, edit: Edit<'_>, live: &Live) -> Result<Preview> {
        let candidate = self.proposal(key, scope, edit)?;
        let f = field(key).ok_or(Error::Invalid)?;
        let row = make_row(
            f,
            &candidate.layers,
            &candidate.cfg,
            &normalized(&candidate.cfg),
            live,
        );
        let new_value = if scope == Scope::Global {
            row.global.clone()
        } else {
            row.project.clone()
        };
        let overridden = matches!(row.origin, Origin::Environment(_))
            || (scope == Scope::Global && row.origin == Origin::Project);
        let immediate =
            f.immediate() && (key != "model" || candidate.cfg.configured_model().is_some());
        Ok(Preview {
            row,
            new_value,
            immediate,
            overridden,
            reset: matches!(edit, Edit::Reset),
        })
    }
}
