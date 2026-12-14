//! 每条命令都使用独立的临时 HOME 和工作目录。
use std::{path::Path, process::Command};

fn doctor(home: &Path, work: &Path, success: bool) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_baiji"))
        .args(["--doctor", "--json"])
        .current_dir(work)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("BAIJI_TELEMETRY", "file")
        .output()
        .unwrap();
    assert_eq!(output.status.success(), success);
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("secret"));
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["ready"], success);
    assert!(!home.join(".baiji/logs").exists());
    assert!(!home.join(".baiji/traces").exists());
    assert!(!home.join(".baiji/mcp-trust").exists());
    report
}

#[test]
fn missing_home_and_broken_config_never_create_a_template() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let result = doctor(home.path(), work.path(), false);
    assert_eq!(result["checks"][0]["code"], "config_missing");
    let root = home.path().join(".baiji");
    assert!(!root.exists());
    std::fs::create_dir(&root).unwrap();
    let path = root.join("config.json");
    std::fs::write(&path, r#"{"vendor":"secret-broken"#).unwrap();
    let result = doctor(home.path(), work.path(), false);
    assert_eq!(result["checks"][0]["code"], "config_invalid");
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        r#"{"vendor":"secret-broken"#
    );
}

#[test]
fn doctor_checks_project_overrides_and_trust_without_echoing_config() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    for dir in [&home, &work] {
        std::fs::create_dir(dir.path().join(".baiji")).unwrap();
    }
    let path = home.path().join(".baiji/config.json");
    std::fs::write(&path,r#"{"vendor":"opencode","api_key":"secret-key","base_url":"https://example.invalid/secret-url"}"#).unwrap();
    let automatic = doctor(home.path(), work.path(), true);
    assert!(automatic.to_string().contains("model_auto"));
    std::fs::write(
        work.path().join(".baiji/config.json"),
        r#"{"model":"secret-model","secret-field":"hidden","api_key":"ignored"}"#,
    )
    .unwrap();
    std::fs::write(
        work.path().join("mcporter.json"),
        r#"{"mcpServers":{"test":{"command":"secret-command"}}}"#,
    )
    .unwrap();
    let report = doctor(home.path(), work.path(), true);
    for code in [
        "model_configured",
        "project_loaded",
        "fields_ignored",
        "mcp_untrusted",
    ] {
        assert!(
            report["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["code"] == code)
        );
    }
    assert!(!home.path().join(".baiji/sessions").exists());
}

#[test]
fn doctor_reports_missing_credentials_bad_routes_and_storage_separately() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = home.path().join(".baiji");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("sessions"), b"").unwrap();
    for (field, code) in [
        (r#""api_key":null"#, "key_missing"),
        (r#""api_key":"$UNSET_SURELY_secret""#, "key_unresolved"),
        (
            r#""api_key":"secret","base_url":"secret:invalid""#,
            "base_url_invalid",
        ),
        (r#""api_key":"secret","max_turns":0"#, "turn_budget_zero"),
    ] {
        std::fs::write(
            root.join("config.json"),
            format!(r#"{{"vendor":"glm",{field}}}"#),
        )
        .unwrap();
        let report = doctor(home.path(), work.path(), false).to_string();
        assert!(report.contains(code) && report.contains("sessions_unavailable"));
    }
}

#[test]
fn running_from_home_reads_the_global_config_only_once() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".baiji");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("config.json"),
        r#"{"vendor":"glm","api_key":"secret-key","model":"fixture"}"#,
    )
    .unwrap();
    let report = doctor(home.path(), home.path(), true);
    assert_eq!(report["checks"][0]["code"], "config_loaded");
    assert_eq!(report["checks"][1]["code"], "global_only");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn project_link_to_global_settings_does_not_trigger_project_warnings() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    for dir in [&home, &work] {
        std::fs::create_dir(dir.path().join(".baiji")).unwrap();
    }
    let path = home.path().join(".baiji/config.json");
    std::fs::write(
        &path,
        r#"{"vendor":"glm","api_key":"secret-key","model":"fixture"}"#,
    )
    .unwrap();
    let link = work.path().join(".baiji/config.json");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let report = doctor(home.path(), work.path(), true);
    assert_eq!(report["checks"][0]["code"], "config_loaded");
    assert_eq!(report["checks"][1]["code"], "global_only");
    assert!(link.is_symlink());
}
