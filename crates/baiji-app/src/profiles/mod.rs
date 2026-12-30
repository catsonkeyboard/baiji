//! Named global routes. The active profile always lives in the existing
//! top-level fields so older clients, /model, /settings and serve agree.
mod catalog;
mod network;
#[cfg(test)]
mod tests;

pub use catalog::{Filter, models};
pub use network::{Check, Report, Request};

use crate::{
    ConfigConflict, ModelRevision, RuntimeSettings, SessionManager, config_file, preferences,
};
use baiji_ai::{ModelInfo, ProviderConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const ROUTE: &[&str] = &[
    "vendor",
    "endpoint",
    "base_url",
    "protocol",
    "api_key",
    "model",
    "vision_model",
];
type Raw = Map<String, Value>;
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Read,
    Invalid,
    Unknown,
    Duplicate,
    Name,
    Vendor,
    Endpoint,
    Gateway,
    Protocol,
    Key,
    Model,
    Busy,
    Conflict,
    Write,
    Active,
    Unsupported,
    Limit,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Profiles {
    pub(crate) active: String,
    #[serde(default)]
    saved: BTreeMap<String, Raw>,
    #[serde(default)]
    favorites: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    extra: Raw,
}

pub struct Library {
    path: PathBuf,
    target: PathBuf,
    original: Raw,
    profiles: Profiles,
    pub project_override: bool,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub name: String,
    pub vendor: &'static str,
    pub origin: String,
    pub protocol: &'static str,
    pub model: Option<String>,
    pub vision: Option<String>,
    pub custom: bool,
    pub ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    Create,
    Edit,
    Switch,
    Favorite,
    Unfavorite,
    Remove,
}

/// A reviewed change is bound to a specific file snapshot. No Debug impl
/// on anything containing raw configuration, typed credentials or a URL.
pub struct Preview {
    pub card: Card,
    pub change: Change,
    pub applies: bool,
    original: Raw,
    next: Raw,
    profiles: Profiles,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum Field {
    Name,
    Vendor,
    Endpoint,
    Gateway,
    Protocol,
    Key,
    Model,
    Vision,
}
pub const FIELDS: [Field; 8] = [
    Field::Name,
    Field::Vendor,
    Field::Endpoint,
    Field::Gateway,
    Field::Protocol,
    Field::Key,
    Field::Model,
    Field::Vision,
];

#[derive(Default)]
pub struct Draft {
    values: [String; 8],
    editing: Option<String>,
}
impl Draft {
    pub fn editing(&self) -> bool {
        self.editing.is_some()
    }
    pub fn value(&self, f: Field) -> &str {
        self.values[f as usize].trim()
    }
    pub fn set(&mut self, f: Field, s: &str) {
        self.values[f as usize] = s.to_string();
    }
    pub fn choices(&self, f: Field) -> Vec<&'static str> {
        match f {
            Field::Vendor => baiji_ai::all_vendors().iter().map(|v| v.id).collect(),
            Field::Endpoint => baiji_ai::find_vendor(self.value(Field::Vendor))
                .map(|v| v.endpoint_names())
                .unwrap_or_default(),
            Field::Protocol => vec!["auto", "chat", "responses", "anthropic"],
            _ => vec![],
        }
    }
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}
fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && !s.contains(['$', '\\'])
        && !s.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}
fn leaf<'a>(raw: &'a Raw, key: &str) -> Option<&'a str> {
    raw.get(key)?.as_str().filter(|v| !v.trim().is_empty())
}
fn route(raw: &Raw) -> Raw {
    raw.iter()
        .filter(|(k, _)| ROUTE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}
fn replace(target: &mut Raw, raw: &Raw) {
    for &k in ROUTE {
        if let Some(v) = raw.get(k) {
            target.insert(k.to_owned(), v.clone());
        } else {
            target.remove(k);
        }
    }
}

struct Resolved {
    card: Card,
    provider: ProviderConfig,
}

impl Profiles {
    pub(crate) fn target(&self, name: &str, model: Option<&str>) -> Result<(Card, ProviderConfig)> {
        let raw = self.saved.get(name).ok_or(Error::Unknown)?;
        let Resolved { card, provider } = resolve(name, raw, model)?;
        if !card.ready {
            return Err(Error::Key);
        }
        if card.model.is_none() {
            return Err(Error::Model);
        }
        Ok((card, provider))
    }
}
fn resolve(name: &str, raw: &Raw, model: Option<&str>) -> Result<Resolved> {
    let mut value = Value::Object(route(raw));
    config_file::expand_values(&mut value);
    let cfg: crate::AppConfig = serde_json::from_value(value).map_err(|_| Error::Invalid)?;
    let vendor = baiji_ai::find_vendor(&cfg.vendor).ok_or(Error::Vendor)?;
    let model = model.or_else(|| cfg.configured_model());
    if model.is_some_and(|m| !valid_model(m)) {
        return Err(Error::Model);
    }
    let mut provider = cfg
        .model_route(vendor, model.unwrap_or_default())
        .map_err(|_| Error::Endpoint)?;
    let custom = cfg
        .base_url
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let origin = if vendor.subscription() {
        if cfg.api_key.as_deref().is_some_and(|k| !k.is_empty()) {
            return Err(Error::Key);
        }
        baiji_ai::chatgpt::ORIGIN.to_owned()
    } else {
        baiji_ai::provider::gateway_origin(&provider.base_url).ok_or(Error::Gateway)?
    };
    // Never silently substitute a vendor's global key for a gateway key.
    let key = cfg
        .api_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            if custom || vendor.subscription() {
                None
            } else {
                std::env::var(vendor.api_key_env).ok()
            }
        });
    if let Some(key) = key.filter(|k| {
        crate::config::validate_api_key(k).is_ok() && k.bytes().all(|b| b.is_ascii_graphic())
    }) {
        provider.api_key = key;
    }
    if !provider.api_key.is_empty()
        && [model, cfg.vision_model(), Some(name)]
            .into_iter()
            .flatten()
            .any(|v| v == provider.api_key)
    {
        return Err(Error::Invalid);
    }
    let card = Card {
        name: name.to_owned(),
        vendor: vendor.id,
        origin,
        protocol: provider.protocol.as_str(),
        model: model.map(str::to_owned),
        vision: cfg
            .vision_model()
            .filter(|m| valid_model(m))
            .map(str::to_owned),
        custom,
        ready: vendor.subscription() || !provider.api_key.is_empty(),
    };
    Ok(Resolved { card, provider })
}

impl Library {
    /// Only model IDs from the active global profile. No discovery or project reads.
    pub fn active_favorites(path: &Path) -> Result<Vec<String>> {
        let mut lib = Self::read_global(path)?;
        Ok(lib
            .profiles
            .favorites
            .remove(&lib.profiles.active)
            .unwrap_or_default())
    }

    pub fn open(path: &Path, root: &Path) -> Result<Self> {
        let mut lib = Self::read_global(path)?;
        let project = root.join(".baiji/config.json");
        if project.try_exists().map_err(|_| Error::Read)?
            && project.canonicalize().map_err(|_| Error::Read)? != lib.target
        {
            let p = config_file::read(&project).map_err(|_| Error::Read)?;
            lib.project_override = p.get("model").is_some() || p.get("vision_model").is_some();
        }
        Ok(lib)
    }

    fn read_global(path: &Path) -> Result<Self> {
        let target = path.canonicalize().map_err(|_| Error::Read)?;
        let original = config_file::read(&target)
            .map_err(|_| Error::Read)?
            .as_object()
            .cloned()
            .ok_or(Error::Read)?;
        let profiles: Profiles = match original.get("model_profiles") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| Error::Invalid)?,
            None => Profiles {
                active: "main".into(),
                saved: BTreeMap::new(),
                favorites: BTreeMap::new(),
                extra: Raw::new(),
            },
        };
        if profiles.saved.contains_key(&profiles.active)
            || !valid_name(&profiles.active)
            || profiles.saved.keys().any(|s| !valid_name(s))
            || profiles
                .favorites
                .iter()
                .any(|(s, models)| !valid_name(s) || models.iter().any(|m| !valid_model(m)))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            path: path.into(),
            target,
            original,
            profiles,
            project_override: false,
        })
    }
    pub fn active(&self) -> &str {
        &self.profiles.active
    }
    pub fn names(&self) -> Vec<String> {
        std::iter::once(&self.profiles.active)
            .chain(self.profiles.saved.keys())
            .cloned()
            .collect()
    }
    fn raw(&self, name: &str) -> Result<Raw> {
        if name == self.active() {
            let mut current = route(&self.original);
            // Existing top-level gateways may use the startup loader's
            // implicit key. Pin the reference when parking that route,
            // never the expanded value or another profile's credential.
            if leaf(&current, "base_url").is_some()
                && leaf(&current, "api_key").is_none()
                && let Some(vendor) = leaf(&current, "vendor").and_then(baiji_ai::find_vendor)
            {
                current.insert("api_key".into(), json!(format!("${}", vendor.api_key_env)));
            }
            Ok(current)
        } else {
            self.profiles.saved.get(name).cloned().ok_or(Error::Unknown)
        }
    }
    pub fn card(&self, name: &str) -> Result<Card> {
        Ok(resolve(name, &self.raw(name)?, None)?.card)
    }
    pub fn favorites(&self, name: &str) -> &[String] {
        self.profiles
            .favorites
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub fn draft(&self, name: Option<&str>) -> Result<Draft> {
        let mut draft = Draft::default();
        if let Some(name) = name {
            let raw = self.raw(name)?;
            draft.editing = Some(name.to_owned());
            draft.set(Field::Name, name);
            for (f, k) in [
                (Field::Vendor, "vendor"),
                (Field::Endpoint, "endpoint"),
                (Field::Protocol, "protocol"),
                (Field::Model, "model"),
                (Field::Vision, "vision_model"),
            ] {
                if let Some(s) = leaf(&raw, k) {
                    draft.set(f, s);
                }
            }
        } else {
            draft.set(Field::Vendor, "openai");
        }
        Ok(draft)
    }

    fn check_name(&self, d: &Draft) -> Result<()> {
        let name = d.value(Field::Name);
        if !valid_name(name) {
            return Err(Error::Name);
        }
        if d.editing.as_deref() != Some(name)
            && (name == self.active() || self.profiles.saved.contains_key(name))
        {
            return Err(Error::Duplicate);
        }
        Ok(())
    }
    pub fn validate(&self, d: &Draft, f: Field) -> Result<()> {
        let s = d.value(f);
        match f {
            Field::Name => self.check_name(d),
            Field::Vendor if baiji_ai::find_vendor(s).is_none() => Err(Error::Vendor),
            Field::Endpoint if !s.is_empty() && !d.choices(f).contains(&s) => Err(Error::Endpoint),
            Field::Gateway
                if s.is_empty()
                    && let Some(old) = d.editing.as_deref()
                    && let raw = self.raw(old)?
                    && leaf(&raw, "base_url").is_some()
                    && leaf(&raw, "vendor") != Some(d.value(Field::Vendor)) =>
            {
                Err(Error::Gateway)
            }
            Field::Gateway
                if !s.is_empty() && s != "-" && !baiji_ai::provider::valid_profile_gateway(s) =>
            {
                Err(Error::Gateway)
            }
            Field::Protocol
                if !matches!(s, "" | "auto") && baiji_ai::Protocol::parse(s).is_none() =>
            {
                Err(Error::Protocol)
            }
            Field::Key
                if baiji_ai::find_vendor(d.value(Field::Vendor))
                    .is_some_and(|v| v.subscription()) =>
            {
                if s.is_empty() {
                    Ok(())
                } else {
                    Err(Error::Key)
                }
            }
            Field::Key if s.is_empty() => {
                if self.route_changed(d)?
                    || !self.card(d.editing.as_deref().ok_or(Error::Key)?)?.ready
                {
                    Err(Error::Key)
                } else {
                    Ok(())
                }
            }
            Field::Key => {
                if !baiji_ai::expand_env_vars(s)
                    .bytes()
                    .all(|b| b.is_ascii_graphic())
                {
                    return Err(Error::Key);
                }
                preferences::fields::parse(preferences::field("api_key").unwrap(), s)
                    .map_err(|_| Error::Key)?;
                Ok(())
            }
            Field::Model | Field::Vision if !s.is_empty() && !valid_model(s) => Err(Error::Model),
            _ => Ok(()),
        }
    }
    fn draft_route(&self, d: &Draft) -> Result<Raw> {
        let mut raw = match d.editing.as_deref() {
            Some(n) => self.raw(n)?,
            None => Raw::new(),
        };
        for (key, field) in [
            ("vendor", Field::Vendor),
            ("endpoint", Field::Endpoint),
            ("base_url", Field::Gateway),
            ("protocol", Field::Protocol),
            ("model", Field::Model),
            ("vision_model", Field::Vision),
        ] {
            let s = d.value(field);
            match (field, s) {
                (Field::Gateway, "") => continue,
                (Field::Gateway, "-") | (Field::Protocol, "auto") | (_, "") => {
                    raw.remove(key);
                }
                _ => {
                    raw.insert(key.into(), json!(s));
                }
            }
        }
        Ok(raw)
    }
    fn route_changed(&self, d: &Draft) -> Result<bool> {
        let Some(old) = d.editing.as_deref() else {
            return Ok(true);
        };
        let old = self.raw(old)?;
        let new = self.draft_route(d)?;
        Ok(["vendor", "endpoint", "base_url", "protocol"]
            .iter()
            .any(|k| leaf(&old, k) != leaf(&new, k)))
    }
}

impl Library {
    fn preview(
        &self,
        change: Change,
        card: Card,
        applies: bool,
        mut next: Raw,
        profiles: Profiles,
    ) -> Result<Preview> {
        next.insert(
            "model_profiles".into(),
            serde_json::to_value(&profiles).map_err(|_| Error::Invalid)?,
        );
        Ok(Preview {
            change,
            card,
            applies,
            original: self.original.clone(),
            next,
            profiles,
        })
    }
    pub fn prepare(&self, d: &Draft) -> Result<Preview> {
        for f in FIELDS {
            self.validate(d, f)?;
        }
        let name = d.value(Field::Name);
        let mut raw = self.draft_route(d)?;
        if baiji_ai::find_vendor(d.value(Field::Vendor)).is_some_and(|v| v.subscription()) {
            raw.remove("api_key");
        }
        if !d.value(Field::Key).is_empty() {
            raw.insert("api_key".into(), json!(d.value(Field::Key)));
        }
        let card = resolve(name, &raw, None)?.card;
        if !card.ready {
            return Err(Error::Key);
        }
        let mut profiles = self.profiles.clone();
        let mut next = self.original.clone();
        let applies = d.editing.as_deref() == Some(self.active());
        if let Some(old) = &d.editing {
            profiles.saved.remove(old);
            if let Some(favorites) = profiles.favorites.remove(old)
                && !self.route_changed(d)?
            {
                profiles.favorites.insert(name.into(), favorites);
            }
        }
        if applies {
            if card.model.is_none() {
                return Err(Error::Model);
            }
            profiles.active = name.into();
            replace(&mut next, &raw);
        } else {
            if profiles.saved.len() >= 63 {
                return Err(Error::Limit);
            }
            profiles.saved.insert(name.into(), raw);
        }
        self.preview(
            if d.editing() {
                Change::Edit
            } else {
                Change::Create
            },
            card,
            applies,
            next,
            profiles,
        )
    }

    pub fn select(&self, name: &str, model: Option<&str>) -> Result<Preview> {
        let mut raw = self.raw(name)?;
        if let Some(model) = model {
            if !valid_model(model) {
                return Err(Error::Model);
            }
            raw.insert("model".into(), json!(model));
        }
        let card = resolve(name, &raw, None)?.card;
        if !card.ready {
            return Err(Error::Key);
        }
        if card.model.is_none() {
            return Err(Error::Model);
        }
        let mut profiles = self.profiles.clone();
        let mut next = self.original.clone();
        if name != self.active() {
            profiles.saved.remove(name);
            profiles
                .saved
                .insert(self.active().to_owned(), self.raw(self.active())?);
            profiles.active = name.to_owned();
        }
        replace(&mut next, &raw);
        self.preview(Change::Switch, card, true, next, profiles)
    }

    pub fn favorite(&self, name: &str, model: &str) -> Result<Preview> {
        if !valid_model(model) {
            return Err(Error::Model);
        }
        let card = resolve(name, &self.raw(name)?, Some(model))?.card;
        let mut profiles = self.profiles.clone();
        let list = profiles.favorites.entry(name.into()).or_default();
        let change = if list.iter().any(|m| m == model) {
            list.retain(|item| item != model);
            Change::Unfavorite
        } else {
            if list.len() >= 256 {
                return Err(Error::Limit);
            }
            list.push(model.into());
            Change::Favorite
        };
        self.preview(change, card, false, self.original.clone(), profiles)
    }
    pub fn remove(&self, name: &str) -> Result<Preview> {
        if name == self.active() {
            return Err(Error::Active);
        }
        let card = self.card(name)?;
        let mut profiles = self.profiles.clone();
        profiles.saved.remove(name);
        profiles.favorites.remove(name);
        self.preview(Change::Remove, card, false, self.original.clone(), profiles)
    }

    pub fn unchanged(&self) -> Result<()> {
        if self.path.canonicalize().ok().as_ref() != Some(&self.target)
            || config_file::read(&self.path)
                .map_err(|_| Error::Read)?
                .as_object()
                != Some(&self.original)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl SessionManager {
    /// Build locally before publication. A failed save cannot affect this
    /// session. A favorite or inactive profile never replaces a live client.
    pub fn save_profile(
        &mut self,
        lib: &mut Library,
        preview: Preview,
        current: &mut RuntimeSettings,
        discovered: &[ModelInfo],
    ) -> Result<()> {
        if preview.original != lib.original {
            return Err(Error::Conflict);
        }
        let mut harness = self.harness.try_lock().map_err(|_| Error::Busy)?;
        let mut revision = self.model_revision.lock().unwrap();
        if revision.is_some_and(|r| r != ModelRevision::of(&lib.original)) {
            return Err(Error::Conflict);
        }
        lib.unchanged()?;
        let replacement = if preview.applies {
            let resolved = resolve(&preview.profiles.active, &preview.next, None)?;
            if !resolved.card.ready {
                return Err(Error::Key);
            }
            let provider = resolved.provider;
            let vendor = baiji_ai::find_vendor(resolved.card.vendor).ok_or(Error::Vendor)?;
            let metadata = discovered
                .iter()
                .find(|m| preview.change == Change::Switch && m.id == provider.model);
            let built = crate::models::build_model(vendor, provider, metadata)
                .map_err(|_| Error::Invalid)?;
            let mut settings = current.clone();
            let mut value = Value::Object(route(&preview.next));
            config_file::expand_values(&mut value);
            let cfg: crate::AppConfig =
                serde_json::from_value(value).map_err(|_| Error::Invalid)?;
            settings.vendor = vendor.id.into();
            settings.endpoint = cfg.endpoint;
            settings.base_url = cfg.base_url;
            settings.protocol = cfg.protocol;
            settings.model = Some(built.provider_config.model.clone());
            settings.api_key = built.provider_config.api_key.clone();
            let same_model = metadata.is_none()
                && current.vendor == settings.vendor
                && current.endpoint == settings.endpoint
                && current.base_url == settings.base_url
                && current.protocol == settings.protocol
                && current.model == settings.model;
            Some((settings, built, cfg.vision_model, same_model))
        } else {
            None
        };
        let (active, vision) = match &replacement {
            Some((settings, _, vision, _)) => (settings, Some(vision.clone())),
            None => (&*current, None),
        };
        let plans = self
            .prepare_routes(active, Some(&preview.profiles), vision)
            .map_err(|_| Error::Invalid)?;
        let updated = config_file::update_target(&lib.path, &lib.target, |map| {
            if *map != lib.original {
                return Err(ConfigConflict::Changed.into());
            }
            *map = preview.next.clone();
            Ok(())
        })
        .map_err(|e| match e.downcast_ref::<ConfigConflict>() {
            Some(ConfigConflict::Busy) => Error::Busy,
            Some(ConfigConflict::Changed) => Error::Conflict,
            None => Error::Write,
        })?;
        *revision = Some(updated);
        self.publish_routes(plans);
        lib.original = preview.next;
        lib.profiles = preview.profiles;
        if let Some((settings, built, vision, same_model)) = replacement {
            if same_model {
                self.runtime
                    .model_handle()
                    .refresh_credentials(built.provider, built.provider_config);
            } else {
                harness.apply_model(built.provider, built.provider_config, built.limits);
            }
            if let Some(active) = &mut self.active_config {
                let active = std::sync::Arc::make_mut(active);
                active.vendor = settings.vendor.clone();
                active.vision_model = vision;
            }
            *current = settings;
        }
        Ok(())
    }
}
