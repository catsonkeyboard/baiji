//! Editable leaves only. The loader is the authority for project scope.
use super::{Error, Result};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Bool,
    Number(u64, u64),
    Choice(&'static [&'static str]),
    Model,
    Key,
    List,
    Hooks,
    Agents,
    Url,
    Route,
    Routes,
    UiMap,
    Decimal,
    Currency,
    Prices,
    Action,
    Environment,
}

#[derive(Clone, Copy)]
pub struct Field {
    pub key: &'static str,
    pub group: &'static str,
    pub kind: Kind,
}

impl Field {
    pub fn project_allowed(self) -> bool {
        crate::config::allows_project(self.key)
    }
    pub fn immediate(self) -> bool {
        matches!(
            self.key,
            "ui.theme"
                | "ui.language"
                | "ui.layout"
                | "ui.input_rows"
                | "ui.show_todos"
                | "ui.fold_tools"
                | "ui.mouse"
                | "ui.clipboard"
                | "ui.colors"
                | "ui.shortcuts"
                | "thinking"
                | "model"
                | "api_key"
                | "policy.auto_continue"
                | "policy.auto_continue_max_turns"
                | "policy.auto_verify"
                | "policy.verify_repair_attempts"
                | "policy.verify_repair_turns"
                | "policy.verify_full_workspace"
        )
    }
    pub fn masked(self) -> bool {
        matches!(self.kind, Kind::Key | Kind::Hooks | Kind::Agents)
            || matches!(
                self.key,
                "base_url" | "web.searxng_url" | "policy.trusted_commands"
            )
    }
    pub fn editable(self) -> bool {
        !matches!(self.kind, Kind::Route | Kind::Action | Kind::Environment)
    }
}

pub const GROUPS: &[&str] = &[
    "model", "routing", "ui", "tools", "verify", "context", "retry", "skills", "hooks", "web",
    "usage", "env", "mcp",
];
const U32: u64 = u32::MAX as u64;
use Kind::*;
macro_rules! fields {
    ($($group:literal => { $($key:literal : $kind:expr),+ $(,)? }),+ $(,)?)=>{
        pub const FIELDS:&[Field]=&[$($(Field{key:$key,group:$group,kind:$kind},)+)+];
    };
}
fields! {
    "model"=>{
        "model":Model,"vision_model":Model,"thinking":Choice(&["off","minimal","low","medium","high"]),
        "max_tokens":Number(1,U32),"max_turns":Number(1,U32),
        "vendor":Route,"endpoint":Route,"protocol":Route,"base_url":Route,"api_key":Key,"/models":Action,
    },
    "routing"=>{
        "routing.default_task":Choice(&["coding","chat","architecture"]),
        "routing.allow_cross_provider":Bool,"routing.routes":Routes,
        "routing.max_requests_per_task":Number(0,U32),"routing.max_output_tokens":Number(1,U32),
        "routing.cooldown_secs":Number(0,3600),"routing.first_response_timeout_secs":Number(0,600),
        "/route":Action,
    },
    "ui"=>{
        "ui.theme":Choice(&["dark","light","ocean","forest","plum"]),
        "ui.language":Choice(&["en","zh"]),
        "ui.layout":Choice(&["standard","compact","focus"]),"ui.input_rows":Number(1,16),
        "ui.show_todos":Bool,"ui.fold_tools":Bool,"ui.mouse":Bool,
        "ui.clipboard":Choice(&["system","terminal","disabled"]),
        "ui.colors":UiMap,"ui.shortcuts":UiMap
    },
    "tools"=>{
        "policy.require_confirmation_tools":List,"policy.allowed_paths":List,
        "policy.auto_approve_readonly":Bool,"policy.trusted_commands":List,
        "policy.max_tool_output_bytes":Number(1,usize::MAX as u64),
        "policy.bash_timeout_secs":Number(1,300),"policy.compression_enabled":Bool,
        "policy.verbosity_steer":Bool,"policy.auto_continue":Bool,
        "policy.auto_continue_max_turns":Number(0,U32),"policy.max_task_tokens":Number(0,u64::MAX),
        "policy.max_subagent_tokens":Number(0,u64::MAX),
        "policy.adaptive_thinking":Bool,
        "policy.draft_thinking":Choice(&["minimal","low","medium","high"]),
        "policy.model_idle_timeout_secs":Number(0,U32),"policy.model_response_timeout_secs":Number(0,U32),
        "policy.repeated_tool_limit":Number(0,U32),"policy.no_progress_limit":Number(0,U32),
        "external_agents":Agents,"/permissions":Action,
    },
    "verify"=>{
        "policy.auto_verify":Bool,"policy.verify_full_workspace":Bool,
        "policy.verify_repair_attempts":Number(0,2),"policy.verify_repair_turns":Number(0,U32),
        "/verify plan":Action,
    },
    "context"=>{
        "compaction.enabled":Bool,"compaction.max_estimated_tokens":Number(1,usize::MAX as u64),
        "compaction.keep_recent_turns":Number(1,usize::MAX as u64),"llm_compaction":Bool,
    },
    "retry"=>{"retry.max_retries":Number(0,U32),"retry.base_delay_ms":Number(1,u64::MAX),"retry.max_delay_ms":Number(1,u64::MAX)},
    "usage"=>{
        "usage.enabled":Bool,"usage.currency":Currency,"usage.prices":Prices,
        "usage.budget_scope":Choice(&["project","all"]),"usage.warn_percent":Number(1,100),
        "usage.daily_tokens":Number(0,u64::MAX),"usage.monthly_tokens":Number(0,u64::MAX),
        "usage.daily_cost":Decimal,"usage.monthly_cost":Decimal,
    },
    "skills"=>{"skills.enabled":Bool,"skills.disabled":List},
    "hooks"=>{"hooks.run_start":Hooks,"hooks.turn_start":Hooks,"hooks.tool_call":Hooks,"hooks.tool_result":Hooks,"hooks.run_end":Hooks},
    "web"=>{"web.enabled":Bool,"web.search_engines":List,"web.searxng_url":Url},
    "env"=>{
        "api_key":Key,"BAIJI_COMPRESSION":Environment,"BAIJI_VERBOSITY_STEER":Environment,
        "BAIJI_SKILLS":Environment,"BAIJI_USAGE":Environment,"BAIJI_HOOKS":Environment,"BAIJI_WEB":Environment,
        "BAIJI_AGENTS_MD":Environment,"BAIJI_TELEMETRY":Environment,
    },
    "mcp"=>{"/permissions mcp":Action},
}

pub fn field(key: &str) -> Option<Field> {
    FIELDS.iter().copied().find(|f| f.key == key)
}

pub(super) fn variable(value: &str) -> Option<&str> {
    let name = value.strip_prefix('$')?;
    let name = if let Some(braced) = name.strip_prefix('{') {
        braced.strip_suffix('}')?
    } else {
        name
    };
    (!name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(name)
}

pub(crate) fn parse(field: Field, raw: &str) -> Result<Value> {
    if raw.len() > 32768 || raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let value = raw.trim();
    if value.is_empty() {
        return Err(Error::Invalid);
    }
    match field.kind {
        Bool => match value {
            "true" => Ok(json!(true)),
            "false" => Ok(json!(false)),
            _ => Err(Error::Invalid),
        },
        Number(min, max) => {
            let n = value.parse::<u64>().map_err(|_| Error::Range)?;
            if !(min..=max).contains(&n) {
                return Err(Error::Range);
            }
            Ok(json!(n))
        }
        Choice(options) => {
            if !options.contains(&value) {
                return Err(Error::Invalid);
            }
            Ok(if value == "off" {
                Value::Null
            } else {
                json!(value)
            })
        }
        Model => {
            if value.len() > 256
                || value.contains(['$', '\\'])
                || value.chars().any(char::is_whitespace)
            {
                return Err(Error::Invalid);
            }
            Ok(json!(value))
        }
        Currency => Ok(json!(value)),
        Decimal => value
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.)
            .map(|n| json!(n))
            .ok_or(Error::Range),
        Prices => {
            let prices: Value = serde_json::from_str(value).map_err(|_| Error::List)?;
            if !prices.is_array() {
                return Err(Error::List);
            }
            Ok(prices)
        }
        UiMap | Routes => {
            let routes: Value = serde_json::from_str(value).map_err(|_| Error::Invalid)?;
            if !routes.is_object() {
                return Err(Error::Invalid);
            }
            Ok(routes)
        }
        Key => {
            if value.starts_with('$') {
                let name = variable(value).ok_or(Error::Variable)?;
                let resolved = std::env::var(name).map_err(|_| Error::MissingVariable)?;
                if resolved.trim().is_empty()
                    || resolved
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                    || resolved.starts_with('$')
                {
                    return Err(Error::MissingVariable);
                }
            } else if value.contains('$') || value.chars().any(char::is_whitespace) {
                return Err(Error::Invalid);
            }
            Ok(json!(value))
        }
        Url => {
            if !baiji_ai::provider::valid_base_url(value)
                || value.contains(['$', '@', '?', '#'])
                || value.chars().any(char::is_whitespace)
            {
                return Err(Error::Invalid);
            }
            Ok(json!(value))
        }
        List | Hooks | Agents => {
            let array: Vec<Value> = serde_json::from_str(value).map_err(|_| Error::List)?;
            if field.key == "web.search_engines" && array.is_empty() {
                return Err(Error::List);
            }
            let mut seen = std::collections::HashSet::new();
            for item in &array {
                if field.kind == List {
                    let text = item
                        .as_str()
                        .filter(|s| {
                            !s.is_empty() && s.trim() == *s && !s.chars().any(char::is_control)
                        })
                        .ok_or(Error::List)?;
                    if !seen.insert(text) {
                        return Err(Error::List);
                    }
                    match field.key {
                        "web.search_engines"
                            if !matches!(text, "ddg" | "duckduckgo" | "searx" | "searxng") =>
                        {
                            return Err(Error::List);
                        }
                        "policy.require_confirmation_tools"
                            if text.chars().any(char::is_whitespace) =>
                        {
                            return Err(Error::List);
                        }
                        _ => {}
                    }
                } else {
                    let entry = item.as_object().ok_or(Error::List)?;
                    if !item["command"].as_str().is_some_and(|cmd| {
                        !cmd.trim().is_empty() && !cmd.chars().any(char::is_control)
                    }) {
                        return Err(Error::List);
                    }
                    let maximum = if field.kind == Hooks { 300 } else { 3600 };
                    if entry
                        .get("timeout_secs")
                        .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=maximum).contains(&n)))
                    {
                        return Err(Error::List);
                    }
                    if field.kind == Agents {
                        let name = item["name"]
                            .as_str()
                            .filter(|name| {
                                !name.is_empty()
                                    && name
                                        .chars()
                                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                            })
                            .ok_or(Error::List)?;
                        if !seen.insert(name) {
                            return Err(Error::List);
                        }
                    }
                    if entry.keys().any(|k| {
                        !matches!(k.as_str(), "command" | "timeout_secs")
                            && !(field.kind == Agents
                                && matches!(k.as_str(), "name" | "description"))
                    }) {
                        return Err(Error::List);
                    }
                }
            }
            Ok(Value::Array(array))
        }
        _ => Err(Error::ReadOnly),
    }
}
