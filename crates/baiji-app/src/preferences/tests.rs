use super::*;
use crate::{RuntimeSettings, SessionManager, settings};
use DisplayValue as D;
use Edit::{Reset, Set};
use Scope::{Global, Project};
use std::sync::Arc;

struct Fixture {
    dir: tempfile::TempDir,
    center: Center,
    runtime: RuntimeSettings,
    session: SessionManager,
}
impl Fixture {
    fn new(global: Value, project: Option<Value>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, global.to_string()).unwrap();
        if let Some(data) = project {
            fs::create_dir(dir.path().join(".baiji")).unwrap();
            fs::write(dir.path().join(".baiji/config.json"), data.to_string()).unwrap();
        }
        let center = Center::open(&path, dir.path()).unwrap();
        let cfg = &center.resolved;
        let provider = cfg.resolve().unwrap().config;
        let agent = Arc::new(baiji_agent::AgentRuntime::new(
            baiji_ai::build_provider(provider).unwrap(),
        ));
        let harness = baiji_harness::AgentHarness::new(agent, dir.path().join("sessions")).unwrap();
        let session = SessionManager::from(harness)
            .with_active_config(cfg)
            .with_model_revision(center.revision);
        let mut runtime = settings::load(&path).unwrap();
        runtime.model = cfg.model.clone();
        Self {
            dir,
            center,
            session,
            runtime,
        }
    }
    fn simple() -> Self {
        Self::new(
            json!({"vendor":"glm","model":"mock","api_key":"dummy"}),
            None,
        )
    }
    fn live(&self) -> Live {
        self.center.live(
            &self.session,
            &self.runtime,
            self.center.auto(),
            self.session.verification().automatic,
            "dark",
            "en",
        )
    }
    fn save(&mut self, key: &str, scope: Scope, edit: Edit<'_>) -> Result<()> {
        self.session
            .save_preference(&mut self.center, key, scope, edit, &mut self.runtime)
    }
    fn disk(&self, scope: Scope) -> Value {
        config_file::read(self.center.path(scope)).unwrap()
    }
    fn row(&self, key: &str) -> Row {
        self.center
            .rows(&self.live())
            .into_iter()
            .zip(FIELDS)
            .find(|(_, f)| f.key == key)
            .unwrap()
            .0
    }
}

#[test]
fn raw_layers_are_independent_and_restricted_fields_stay_ignored() {
    let global = json!({"vendor":"glm","model":"one","api_key":"key-secret","extra":{"x":"$RAW"},
        "ui":{"theme":"dark"},"policy":{"auto_verify":false}});
    let project = json!({"vendor":"blocked","api_key":"hidden","model":"local",
        "policy":{"auto_verify":true,"auto_continue":true},"extra":1});
    let mut t = Fixture::new(global.clone(), Some(project.clone()));
    assert!(t.center.ignored >= 3);
    let key = t.row("api_key");
    assert_eq!(key.project, D::Ignored);
    assert_eq!(key.active, D::Masked);
    assert_eq!(key.global, D::Masked);
    assert_eq!(t.center.initial("api_key", Global).unwrap(), "");
    assert_eq!(
        t.row("policy.auto_verify").effective,
        D::Value("false".into())
    );
    let preview = t
        .center
        .preview("model", Global, Set("other"), &t.live())
        .unwrap();
    assert_eq!(preview.row.origin, Origin::Project);
    assert!(preview.overridden);
    assert_eq!(preview.row.effective, D::Value("local".into()));
    assert_eq!(t.disk(Global), global);
    t.save("model", Global, Set("other")).unwrap();
    assert_eq!(t.runtime.model.as_deref(), Some("local"));
    assert_eq!(t.disk(Project), project);
    t.save("model", Project, Reset).unwrap();
    assert_eq!(t.runtime.model.as_deref(), Some("other"));
    assert_eq!(t.row("model").origin, Origin::Global);
    assert_eq!(t.disk(Global)["extra"], global["extra"]);
    assert_eq!(t.disk(Project)["policy"], project["policy"]);
    assert_eq!(t.disk(Project)["api_key"], "hidden");
}

#[test]
fn project_file_created_on_confirm_only_and_reset_restores_parent() {
    let mut t = Fixture::simple();
    for f in FIELDS.iter().filter(|f| !f.project_allowed()) {
        assert_eq!(
            t.save(f.key, Project, Reset),
            Err(Error::Restricted),
            "{}",
            f.key
        );
    }
    assert_eq!(
        t.save("policy.arbitrary", Project, Set("true")),
        Err(Error::Invalid)
    );
    assert_eq!(t.save("max_turns", Project, Reset), Err(Error::ReadOnly));
    t.center
        .preview("thinking", Project, Set("high"), &t.live())
        .unwrap();
    assert!(!t.dir.path().join(".baiji").exists());
    t.save("thinking", Project, Set("high")).unwrap();
    assert_eq!(t.session.thinking().unwrap().effort(), "high");
    t.save("ui.theme", Project, Set("light")).unwrap();
    t.save("thinking", Project, Reset).unwrap();
    assert!(t.session.thinking().is_none());
    assert_eq!(t.disk(Project), json!({"ui":{"theme":"light"}}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(t.center.path(Project))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn template_reset_restores_confirmation_and_runtime_is_not_reassembled() {
    let mut t = Fixture::new(
        json!({"vendor":"glm","model":"one","api_key":"dummy",
        "policy":{"require_confirmation_tools":[],"trusted_commands":["never-show"]},
        "hooks":{"tool_call":[{"command":"never-show"}]}}),
        None,
    );
    let rows = format!("{:?}", t.center.rows(&t.live()));
    assert!(!rows.contains("never-show"));
    assert_eq!(t.center.initial("hooks.tool_call", Global).unwrap(), "");
    t.save("policy.require_confirmation_tools", Global, Reset)
        .unwrap();
    assert_eq!(
        t.disk(Global)["policy"]["require_confirmation_tools"],
        json!(["bash", "write", "edit"])
    );
    assert!(t.row("policy.require_confirmation_tools").pending);
    t.save("hooks.tool_call", Global, Reset).unwrap();
    assert_eq!(t.disk(Global)["hooks"], json!({}));
    t.save("policy.verify_repair_attempts", Global, Set("2"))
        .unwrap();
    assert_eq!(t.session.verification().repairs, 2);
    t.save("policy.auto_verify", Global, Set("false")).unwrap();
    assert!(!t.session.verification().automatic);
    assert!(!t.row("policy.auto_verify").pending);
    t.save("model", Global, Reset).unwrap();
    assert_eq!(t.runtime.model.as_deref(), Some("one"));
    assert_eq!(t.row("model").effective, D::Automatic);
}

#[test]
fn malformed_input_and_cross_field_errors_leave_both_files_untouched() {
    let mut t = Fixture::new(
        json!({"vendor":"glm","api_key":"dummy","model":"one","retry":{"max_delay_ms":1000}}),
        Some(json!({"retry":{"max_delay_ms":3000}})),
    );
    let before = (t.disk(Global), t.disk(Project));
    for (k, v, e) in [
        ("max_turns", "0", Error::Range),
        ("policy.bash_timeout_secs", "301", Error::Range),
        ("compaction.keep_recent_turns", "0", Error::Range),
        ("policy.verify_repair_attempts", "3", Error::Range),
        ("retry.base_delay_ms", "2000", Error::RetryOrder),
        ("skills.disabled", "[1]", Error::List),
        ("web.search_engines", r#"["unknown"]"#, Error::List),
        ("web.searxng_url", "file:///x", Error::Invalid),
        (
            "hooks.run_end",
            r#"[{"command":"x","timeout_secs":301}]"#,
            Error::List,
        ),
        ("external_agents", r#"[{"command":"x"}]"#, Error::List),
        ("api_key", "$9", Error::Variable),
        (
            "api_key",
            "$BAIJI_UNSET_SETTINGS_FAKE_KEY",
            Error::MissingVariable,
        ),
        ("api_key", "abc def", Error::Invalid),
        ("model", "$HOME", Error::Invalid),
        ("ui.theme", "purple", Error::Invalid),
        ("vendor", "abc", Error::ReadOnly),
    ] {
        assert_eq!(t.save(k, Global, Set(v)), Err(e), "{k}");
    }
    assert_eq!(
        t.save("retry.max_delay_ms", Project, Set("10")),
        Err(Error::RetryOrder)
    );
    assert_eq!((t.disk(Global), t.disk(Project)), before);
}

#[test]
fn external_edits_on_either_layer_and_busy_session_abort_before_apply() {
    let mut t = Fixture::simple();
    let locked = Arc::clone(&t.session.harness);
    let guard = locked.try_lock().unwrap();
    assert_eq!(t.save("thinking", Global, Set("high")), Err(Error::Busy));
    drop(guard);
    fs::write(
        t.center.path(Global),
        r#"{"vendor":"glm","model":"outside","api_key":"new"}"#,
    )
    .unwrap();
    assert_eq!(
        t.save("thinking", Project, Set("high")),
        Err(Error::Conflict)
    );
    assert!(t.session.thinking().is_none());
    assert!(!t.center.path(Project).exists());
    t.center = Center::open(t.center.path(Global), t.dir.path()).unwrap();
    assert_eq!(
        t.save("api_key", Global, Set("other")),
        Err(Error::Conflict)
    );
    assert_eq!(t.runtime.api_key, "dummy");
    assert_eq!(t.disk(Global)["api_key"], "new");
    fs::create_dir(t.dir.path().join(".baiji")).unwrap();
    fs::write(t.center.path(Project), "{}").unwrap();
    assert_eq!(
        t.save("thinking", Global, Set("high")),
        Err(Error::Conflict)
    );
    assert!(t.disk(Global).get("thinking").is_none());
}

#[cfg(unix)]
#[test]
fn project_file_directory_and_lock_symlinks_cannot_redirect_edits() {
    use std::os::unix::fs::symlink;
    for file in [true, false] {
        let mut t = Fixture::simple();
        let path = t.center.path(Project);
        if file {
            fs::create_dir(path.parent().unwrap()).unwrap();
            symlink(t.center.path(Global), path).unwrap();
        } else {
            symlink(t.dir.path(), path.parent().unwrap()).unwrap();
        }
        assert_eq!(
            t.save("ui.theme", Project, Set("light")),
            Err(Error::UnsafePath)
        );
        assert!(
            Center::open(t.center.path(Global), t.dir.path())
                .unwrap()
                .project_locked()
        );
        assert!(t.disk(Global).get("ui").is_none());
    }
    let mut t = Fixture::simple();
    symlink(t.center.path(Global), t.dir.path().join("config.json.lock")).unwrap();
    assert_eq!(t.save("ui.theme", Global, Set("light")), Err(Error::Write));
    assert!(t.disk(Global).get("ui").is_none());
}

#[test]
fn environment_override_and_reference_never_write_or_display_expanded_values() {
    if std::env::var_os("BAIJI_SETTINGS_CHILD").is_none() {
        let name = "preferences::tests::environment_override_and_reference_never_write_or_display_expanded_values";
        let process = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("BAIJI_SETTINGS_CHILD", "1")
            .env("BAIJI_COMPRESSION", "off")
            .env("BAIJI_SKILLS", "on")
            .env("BAIJI_HOOKS", "off")
            .env("ZHIPU_API_KEY", "test-secret")
            .env("BAIJI_FAKE_BINDING", "other-secret")
            .output()
            .unwrap();
        assert!(
            process.status.success(),
            "{}",
            String::from_utf8_lossy(&process.stdout)
        );
        return;
    }
    let mut t = Fixture::new(
        json!({"vendor":"glm","model":"one","api_key":"$ZHIPU_API_KEY",
        "policy":{"allowed_paths":["$ZHIPU_API_KEY"]},"hooks":{"run_end":[{"command":"test-secret"}]}}),
        Some(json!({"policy":{"compression_enabled":true},"skills":{"enabled":false}})),
    );
    assert_eq!(t.row("skills.enabled").effective, D::Value("true".into()));
    assert_eq!(
        t.row("skills.enabled").origin,
        Origin::Environment("BAIJI_SKILLS")
    );
    let row = t.row("policy.compression_enabled");
    assert_eq!(row.origin, Origin::Environment("BAIJI_COMPRESSION"));
    assert_eq!(row.effective, D::Value("false".into()));
    assert_eq!(t.row("hooks.run_end").effective, D::Count(0));
    assert!(!format!("{:?}", t.center.rows(&t.live())).contains("-secret"));
    let preview = t
        .center
        .preview("policy.allowed_paths", Global, Set("[]"), &t.live())
        .unwrap();
    assert!(!format!("{:?}", preview.row).contains("-secret"));
    t.save("api_key", Global, Set("$BAIJI_FAKE_BINDING"))
        .unwrap();
    assert_eq!(t.runtime.api_key, "other-secret");
    assert_eq!(t.disk(Global)["api_key"], "$BAIJI_FAKE_BINDING");
    t.save("api_key", Global, Reset).unwrap();
    assert_eq!(t.runtime.api_key, "test-secret");
    assert_eq!(t.disk(Global)["api_key"], "$ZHIPU_API_KEY");
    assert!(!t.disk(Project).to_string().contains("-secret"));
}

#[test]
fn usage_settings_are_global_only_and_validated_before_save() {
    let mut t = Fixture::simple();
    let before = t.disk(Global);
    for (key, raw) in [
        ("usage.currency", "cny"),
        ("usage.warn_percent", "150"),
        ("usage.daily_cost", "-1"),
        (
            "usage.prices",
            r#"[{"vendor":"glm","model":"test","input":0.5}]"#,
        ),
        ("usage.monthly_cost", "NaN"),
    ] {
        assert!(t.save(key, Global, Set(raw)).is_err(), "{key}");
    }
    assert_eq!(t.disk(Global), before);
    assert_eq!(
        t.save("usage.enabled", Project, Set("false")),
        Err(Error::Restricted)
    );
    t.save(
        "usage.prices",
        Global,
        Set(r#"[{"vendor":"glm","model":"test","input":0.5,"output":2}]"#),
    )
    .unwrap();
    t.save("usage.daily_cost", Global, Set("0.05")).unwrap();
    t.save("usage.monthly_tokens", Global, Set("300")).unwrap();
    assert!(t.row("usage.daily_cost").pending);
    assert_eq!(t.disk(Global)["usage"]["daily_cost"], 0.05);
    assert_eq!(t.disk(Global)["usage"]["prices"][0]["input"], 0.5);
}

#[test]
fn interface_global_controls_ignore_project_overrides_and_reject_bad_maps() {
    let mut t = Fixture::new(
        json!({"vendor":"glm","api_key":"test","model":"demo","ui":{"mouse":true,"colors":{"accent":"#0077FF"},"shortcuts":{"chat":"F11"}}}),
        Some(
            json!({"ui":{"theme":"ocean","layout":"compact","mouse":false,"colors":{"accent":"#333333"},"shortcuts":{"help":"off"},"clipboard":"terminal","fold_tools":true}}),
        ),
    );
    let ui = t.center.ui();
    assert!(ui.mouse && !ui.fold_tools);
    assert_eq!(ui.clipboard, "system");
    assert_eq!(ui.binding("chat"), "F11");
    assert_eq!(ui.binding("help"), "f1");
    assert_eq!(ui.colors["accent"], "#0077FF");
    assert_eq!(
        (ui.theme.as_str(), ui.layout.as_str()),
        ("ocean", "compact")
    );
    let before = t.disk(Global);
    for (key, value) in [
        ("ui.shortcuts", r#"{"chat":"F1"}"#),
        ("ui.shortcuts", r#"{"chat":"ctrl+c"}"#),
        ("ui.shortcuts", r#"{"approve":"F11"}"#),
        ("ui.shortcuts", r#"{"copy":"enter"}"#),
        ("ui.shortcuts", r#"{"chat":"F13"}"#),
        ("ui.colors", r##"{"unknown":"#FFFFFF"}"##),
        ("ui.colors", r##"{"accent":"#12ZZ34"}"##),
        ("ui.input_rows", "0"),
        ("ui.input_rows", "17"),
    ] {
        assert!(t.save(key, Global, Set(value)).is_err(), "{key} {value}");
    }
    assert_eq!(t.disk(Global), before);
    t.save(
        "ui.shortcuts",
        Global,
        Set(r#"{"help":"F2","chat":"f1","prompts":"off"}"#),
    )
    .unwrap();
    assert_eq!(t.center.ui().binding("help"), "F2");
    t.save("ui.input_rows", Project, Set("12")).unwrap();
    assert_eq!(t.center.ui().input_rows, 12);
}
