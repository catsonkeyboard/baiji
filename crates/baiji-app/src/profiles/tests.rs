use super::*;
use crate::settings;
use std::{fs, sync::Arc};

struct Fixture {
    dir: tempfile::TempDir,
    settings: RuntimeSettings,
    lib: Library,
    session: SessionManager,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            json!({"vendor":"glm","api_key":"original-secret","model":"first","endpoint":"coding",
            "vision_model":"image-one","unknown":"$STILL_RAW","policy":{"auto_verify":false}})
            .to_string(),
        )
        .unwrap();
        let settings = settings::load(&path).unwrap();
        let lib = Library::open(&path, dir.path()).unwrap();
        let provider =
            baiji_ai::build_provider(settings::provider_config(&settings).unwrap()).unwrap();
        let rt = Arc::new(baiji_agent::AgentRuntime::new(provider));
        let harness = baiji_harness::AgentHarness::new(rt, dir.path().join("sessions")).unwrap();
        let session =
            SessionManager::from(harness).with_model_revision(ModelRevision::of(&lib.original));
        Self {
            dir,
            settings,
            lib,
            session,
        }
    }
    fn draft(&self) -> Draft {
        let mut d = self.lib.draft(None).unwrap();
        d.set(Field::Name, "lab");
        d.set(Field::Vendor, "openai");
        d.set(Field::Key, "private-second");
        d.set(Field::Gateway, "https://gateway.invalid/secret-path/v1");
        d.set(Field::Protocol, "responses");
        d.set(Field::Model, "second");
        d
    }
    fn save(&mut self, preview: Preview) -> Result<()> {
        self.session
            .save_profile(&mut self.lib, preview, &mut self.settings, &[])
    }
    fn add(&mut self) {
        self.save(self.lib.prepare(&self.draft()).unwrap()).unwrap()
    }
    fn disk(&self) -> Value {
        config_file::read(&self.lib.path).unwrap()
    }
}

#[test]
fn active_route_round_trip_preserves_raw_fields_limits_and_existing_commands() {
    let mut t = Fixture::new();
    let initial = t.disk();
    let preview = t.lib.prepare(&t.draft()).unwrap();
    assert_eq!(t.disk(), initial);
    assert!(!format!("{:?}", preview.card).contains("secret-path"));
    t.save(preview).unwrap();
    assert_eq!(t.settings.api_key, "original-secret");
    assert_eq!(t.disk()["model_profiles"]["active"], "main");
    let change = t.lib.select("lab", Some("selected")).unwrap();
    let model = ModelInfo {
        id: "selected".into(),
        context_length: Some(22222),
        max_output_tokens: Some(157),
        ..Default::default()
    };
    t.session
        .save_profile(&mut t.lib, change, &mut t.settings, &[model])
        .unwrap();
    assert_eq!(t.session.max_response_tokens(), 157);
    assert_eq!(t.session.provider().model(), "selected");
    assert_eq!(t.settings.vendor, "openai");
    assert_eq!(t.settings.api_key, "private-second");
    assert_eq!(t.settings.protocol.as_deref(), Some("responses"));
    let raw = t.disk();
    assert_eq!(
        raw["model_profiles"]["saved"]["main"]["api_key"],
        "original-secret"
    );
    assert!(raw.get("endpoint").is_none() && raw.get("vision_model").is_none());
    assert_eq!(raw["policy"], initial["policy"]);
    let loaded = crate::AppConfig::inspect(&t.lib.path, &t.dir.path().join("missing")).unwrap();
    assert_eq!(loaded.0.resolve().unwrap().config.model, "selected");
    assert_eq!(loaded.1, 1); // Only the intentional unknown field.
    t.settings.model = Some("manual".into());
    t.session
        .switch_model(&t.lib.path, &t.settings, settings::KeyUpdate::Keep, &[])
        .unwrap();
    t.lib = Library::open(&t.lib.path, t.dir.path()).unwrap();
    t.save(t.lib.select("main", None).unwrap()).unwrap();
    assert_eq!(t.settings.api_key, "original-secret");
    assert_eq!(t.settings.endpoint.as_deref(), Some("coding"));
    assert_eq!(t.disk()["vision_model"], "image-one");
    assert_eq!(t.disk()["unknown"], "$STILL_RAW");
    assert_eq!(
        t.disk()["model_profiles"]["saved"]["lab"]["model"],
        "manual"
    );
    assert!(t.settings.base_url.is_none() && t.settings.protocol.is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&t.lib.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn favorites_are_isolated_and_rename_follows_route() {
    let mut t = Fixture::new();
    t.add();
    t.save(t.lib.favorite("lab", "only-local").unwrap())
        .unwrap();
    assert!(t.lib.favorites("main").is_empty());
    let mut d = t.lib.draft(Some("lab")).unwrap();
    assert_eq!(d.value(Field::Key), "");
    assert_eq!(d.value(Field::Gateway), "");
    d.set(Field::Name, "开发");
    t.save(t.lib.prepare(&d).unwrap()).unwrap();
    assert_eq!(t.lib.favorites("开发"), &["only-local"]);
    assert!(t.lib.favorites("lab").is_empty());
    t.save(t.lib.favorite("开发", "only-local").unwrap())
        .unwrap();
    assert!(t.lib.favorites("开发").is_empty());
    assert!(matches!(t.lib.remove("main"), Err(Error::Active)));
    t.save(t.lib.remove("开发").unwrap()).unwrap();
    assert_eq!(t.lib.names(), vec!["main"]);
    assert!(!t.disk().to_string().contains("private-second"));
}

#[test]
fn separate_key_required_on_route_change_and_unsafe_inputs_fail_closed() {
    let mut t = Fixture::new();
    for (field, value, error) in [
        (Field::Name, "main", Error::Duplicate),
        (Field::Name, "../x", Error::Name),
        (Field::Vendor, "unknown", Error::Vendor),
        (Field::Protocol, "xyz", Error::Protocol),
        (Field::Key, "", Error::Key),
        (Field::Key, "$BAIJI_INVALID_MISSING_REF", Error::Key),
        (Field::Gateway, "https://key@host.invalid/", Error::Gateway),
        (
            Field::Gateway,
            "https://host.invalid/?token=value",
            Error::Gateway,
        ),
        (Field::Gateway, "http://public.invalid/api", Error::Gateway),
        (Field::Endpoint, "coding", Error::Endpoint),
        (Field::Vision, "$ANY", Error::Model),
    ] {
        let mut d = t.draft();
        d.set(field, value);
        assert_eq!(t.lib.prepare(&d).err(), Some(error), "{field:?}");
    }
    t.add();
    let mut d = t.lib.draft(Some("lab")).unwrap();
    d.set(Field::Gateway, "http://127.0.0.1:8181/v1");
    assert!(matches!(t.lib.prepare(&d), Err(Error::Key)));
    d.set(Field::Key, "replacement");
    let change = t.lib.prepare(&d).unwrap();
    assert_eq!(change.card.origin, "http://127.0.0.1:8181");
    d.set(Field::Gateway, "");
    d.set(Field::Vendor, "glm");
    assert!(matches!(t.lib.prepare(&d), Err(Error::Gateway)));
    assert_eq!(t.settings.api_key, "original-secret");
}

#[test]
fn stale_files_stale_previews_and_busy_harness_never_publish() {
    let mut t = Fixture::new();
    t.add();
    let stale = t.lib.select("lab", None).unwrap();
    t.save(t.lib.favorite("main", "first").unwrap()).unwrap();
    assert_eq!(t.save(stale), Err(Error::Conflict));
    let handle = Arc::clone(&t.session.harness);
    let lock = handle.try_lock().unwrap();
    assert_eq!(t.save(t.lib.select("lab", None).unwrap()), Err(Error::Busy));
    drop(lock);
    let change = t.lib.select("lab", None).unwrap();
    let mut other = t.disk();
    other["outside"] = json!(25);
    fs::write(&t.lib.path, other.to_string()).unwrap();
    assert_eq!(t.save(change), Err(Error::Conflict));
    assert!(matches!(
        t.lib.request("lab", None, Check::List),
        Err(Error::Conflict)
    ));
    assert_eq!(t.disk(), other);
    assert_eq!(t.session.provider().model(), "first");
}

#[test]
fn project_cannot_supply_saved_routes_and_a_global_switch_never_writes_it() {
    let mut t = Fixture::new();
    let project = t.dir.path().join(".baiji/config.json");
    fs::create_dir(project.parent().unwrap()).unwrap();
    let p = json!({"model":"project","model_profiles":{"active":"evil","saved":{}},"vendor":"openai","api_key":"injected"});
    fs::write(&project, p.to_string()).unwrap();
    t.lib = Library::open(&t.lib.path, t.dir.path()).unwrap();
    assert!(t.lib.project_override);
    assert_eq!(t.lib.names(), vec!["main"]);
    t.add();
    t.save(t.lib.select("lab", None).unwrap()).unwrap();
    assert_eq!(t.settings.model.as_deref(), Some("second"));
    let cfg = crate::AppConfig::inspect(&t.lib.path, &project).unwrap().0;
    assert_eq!(cfg.model.as_deref(), Some("project"));
    assert_eq!(cfg.api_key.as_deref(), Some("private-second"));
    assert_eq!(config_file::read(&project).unwrap(), p);
    assert_eq!(
        t.disk()["model_profiles"]["saved"]["main"]["model"],
        "first"
    );
}

#[test]
fn discovery_filter_uses_only_confirmed_capabilities_and_reported_context() {
    let t = Fixture::new();
    let card = t.lib.card("main").unwrap();
    let mut info = ModelInfo {
        id: "large".into(),
        owned_by: Some("Example".into()),
        context_length: Some(256000),
        ..Default::default()
    };
    info.capabilities.tools = Some(true);
    let list = [info];
    let favorites = vec!["offline".into(), "large".into()];
    let filter = |q, f| {
        models(&card, &list, &favorites, Some("first"), q, f)
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(filter("EXAMPLE", Filter::All), vec!["large"]);
    assert_eq!(filter("", Filter::Tools), vec!["large"]);
    assert_eq!(filter("", Filter::Long), vec!["large"]);
    assert_eq!(filter("", Filter::Favorites), favorites);
    assert!(filter("", Filter::Vision).is_empty());
    assert!(filter("", Filter::Reasoning).is_empty());
}

#[test]
fn subscription_switch_preserves_the_prior_key_only_in_its_own_profile() {
    let mut t = Fixture::new();
    let mut draft = t.lib.draft(None).unwrap();
    draft.set(Field::Name, "subscription");
    draft.set(Field::Vendor, "chatgpt");
    draft.set(Field::Key, "wrong-key");
    assert!(matches!(t.lib.prepare(&draft), Err(Error::Key)));
    draft.set(Field::Key, "");
    t.save(t.lib.prepare(&draft).unwrap()).unwrap();
    let preview = t.lib.select("subscription", None).unwrap();
    assert_eq!(preview.card.protocol, "chatgpt");
    assert_eq!(
        preview.card.model.as_deref(),
        Some(baiji_ai::chatgpt::DEFAULT_MODEL)
    );
    t.save(preview).unwrap();
    assert!(t.settings.api_key.is_empty());
    assert_eq!(t.settings.vendor, "chatgpt");
    let value = t.disk();
    assert!(value.get("api_key").is_none() && value.get("endpoint").is_none());
    assert_eq!(
        value["model_profiles"]["saved"]["main"]["api_key"],
        "original-secret"
    );
    assert_eq!(
        settings::provider_config(&t.settings).unwrap().protocol,
        baiji_ai::Protocol::ChatGPT
    );
    t.save(t.lib.select("main", None).unwrap()).unwrap();
    assert_eq!(t.settings.api_key, "original-secret");
    assert_eq!(t.settings.model.as_deref(), Some("first"));
}
