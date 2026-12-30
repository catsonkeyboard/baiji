//! 发布前的离线 CLI 验收。每次测试都隔离用户目录和工作目录。
//! 模型运行仅覆盖缺少凭证的提前退出路径。带合成凭证时只运行只读诊断。
use std::fs;
use std::process::{Command, Output};

struct Sandbox {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
        }
    }
    fn root(&self) -> std::path::PathBuf {
        self.home.path().join(".baiji")
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_baiji"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("BAIJI_HOOKS", "off")
            .env("BAIJI_WEB", "off")
            .current_dir(self.work.path())
            .args(args);
        cmd
    }
    fn run(&self, args: &[&str], code: i32) -> Output {
        let result = self.command(args).output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!String::from_utf8_lossy(&result.stderr).contains("panicked"));
        result
    }
}

#[test]
fn init_requires_a_terminal_before_creating_any_files() {
    let env = Sandbox::new();
    let result = env.run(&["init"], 1);
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("TTY"));
    assert!(!env.root().exists());
    let help = env.run(&["init", "--help"], 0);
    assert!(String::from_utf8_lossy(&help.stdout).contains("baiji init"));
    assert!(!env.root().exists());
}

#[test]
fn version_help_and_empty_session_list_are_read_only() {
    let env = Sandbox::new();
    for flag in ["--version", "-V"] {
        let out = env.run(&[flag], 0);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            concat!("baiji ", env!("CARGO_PKG_VERSION"))
        );
    }
    let help = env.run(&["--help"], 0);
    assert!(String::from_utf8(help.stdout).unwrap().contains("--doctor"));
    let sessions = env.run(&["--sessions"], 0);
    assert!(
        String::from_utf8(sessions.stdout)
            .unwrap()
            .contains("暂无会话")
    );
    assert!(!env.root().exists());
    assert_eq!(fs::read_dir(env.work.path()).unwrap().count(), 0);
}

#[test]
fn shipped_example_matches_the_template_and_reports_missing_subscription_offline() {
    let sample = include_str!("../config.sample.json");
    let expected = baiji_app::AppConfig::template();
    // 示例可能被本地编辑过。失败时不将其内容写入测试日志。
    assert!(
        serde_json::from_str::<serde_json::Value>(sample).unwrap()
            == serde_json::from_str::<serde_json::Value>(&expected).unwrap(),
        "config.sample.json 与首次启动模板不一致"
    );
    let env = Sandbox::new();
    fs::create_dir(env.root()).unwrap();
    fs::write(env.root().join("config.json"), sample).unwrap();
    let out = env
        .command(&["--doctor", "--json"])
        .env("OPENAI_API_KEY", "synthetic-credential")
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        !out.status.success() && report["ready"] == false,
        "{report}"
    );
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["code"] == "chatgpt_login_required" && check["status"] == "error")
    );
    assert!(out.stderr.is_empty() && !report.to_string().contains("synthetic-credential"));
    assert!(fs::read_to_string(env.root().join("config.json")).unwrap() == sample);
    assert_eq!(fs::read_dir(env.root()).unwrap().count(), 1);
}

#[test]
fn first_launch_explains_the_missing_key_and_never_overwrites_user_settings() {
    let env = Sandbox::new();
    let args = ["-e", "offline smoke test", "--plan"];
    let first = env.run(&args, 1);
    assert!(first.stdout.is_empty());
    let stderr = String::from_utf8(first.stderr).unwrap();
    assert!(
        stderr.contains("codex login") && stderr.contains("config.json"),
        "{stderr}"
    );
    let config = env.root().join("config.json");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        baiji_app::AppConfig::template()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            config.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let custom = r#"{"vendor":"glm","api_key":"$UNDEFINED_TEST_KEY","model":"local-choice"}"#;
    fs::write(&config, custom).unwrap();
    env.run(&args, 1);
    assert_eq!(fs::read_to_string(config).unwrap(), custom);
    assert!(!env.root().join("sessions").exists());
    assert_eq!(fs::read_dir(env.work.path()).unwrap().count(), 0);
}

#[test]
fn unavailable_log_directory_does_not_panic_or_hide_config_diagnostics() {
    let env = Sandbox::new();
    fs::create_dir(env.root()).unwrap();
    let logs = env.root().join("logs");
    fs::write(&logs, b"keep").unwrap();
    let result = env.run(&["-e", "offline smoke test", "--plan"], 1);
    assert!(result.stdout.is_empty());
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(
        message.contains("日志") && message.contains("codex login"),
        "{message}"
    );
    let report = env.run(&["--doctor", "--json"], 1);
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code"] == "logs_unavailable" && c["status"] == "warning")
    );
    assert_eq!(fs::read(&logs).unwrap(), b"keep");
    assert!(env.root().join("config.json").is_file());
}

#[test]
fn invalid_home_and_session_paths_return_errors_instead_of_empty_results() {
    let env = Sandbox::new();
    fs::write(env.root(), b"keep").unwrap();
    let result = env.run(&["-e", "offline smoke test", "--plan"], 1);
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read(env.root()).unwrap(), b"keep");
    let env = Sandbox::new();
    fs::create_dir(env.root()).unwrap();
    let path = env.root().join("sessions");
    fs::write(&path, b"keep").unwrap();
    let result = env.run(&["--sessions"], 1);
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read(path).unwrap(), b"keep");
}

#[test]
fn workspace_release_metadata_agrees_with_the_binary() {
    let result = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    assert_eq!(
        packages.len(),
        metadata["workspace_members"].as_array().unwrap().len()
    );
    for package in packages {
        let name = &package["name"];
        assert_eq!(package["version"], env!("CARGO_PKG_VERSION"), "{name}");
        assert_eq!(package["license"], env!("CARGO_PKG_LICENSE"), "{name}");
        assert_eq!(
            package["repository"],
            env!("CARGO_PKG_REPOSITORY"),
            "{name}"
        );
        assert_eq!(package["edition"], "2024", "{name}");
    }
}

#[test]
fn reference_preview_and_invalid_mentions_run_before_configuration() {
    let env = Sandbox::new();
    fs::write(env.work.path().join("file one.txt"), "preview only").unwrap();
    let preview = env.run(&["--preview-refs", "-e", "read @\"file one.txt\""], 0);
    let json: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(json[0]["content"], "preview only");
    assert_eq!(json[0]["truncated"], false);
    for flag in ["--refs", "--preview-refs"] {
        for input in ["@missing", "@../outside", "@.env", "mail@example.com"] {
            let output = env.run(&["-e", input, flag], 1);
            assert!(output.stdout.is_empty());
        }
    }
    assert!(!env.root().exists());
}

#[test]
fn verification_plan_is_offline_and_never_executes_project_commands() {
    let env = Sandbox::new();
    let root = env.work.path();
    fs::write(root.join("Cargo.toml"), "").unwrap();
    let builtin = env.run(&["--verify-plan"], 0);
    assert!(String::from_utf8_lossy(&builtin.stdout).contains("cargo test --workspace"));
    fs::create_dir(root.join(".baiji")).unwrap();
    let file = root.join(".baiji/verify.json");
    fs::write(&file, r#"{"commands":["printf synthetic > executed"]}"#).unwrap();
    let output = env.run(
        &[
            "--verify-plan",
            "--changed",
            "src/lib.rs",
            "--changed",
            "api.rs",
            "--json",
        ],
        0,
    );
    let scoped: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(scoped["custom"], true);
    assert!(scoped["checks"][0]["command"].is_null());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic"));
    env.run(&["--changed", "src/lib.rs"], 1);
    env.run(&["--verify-plan", "--changed", "../outside.rs"], 1);
    env.run(&["--verify-plan", "--changed", "/absolute.rs"], 1);
    let custom = env.run(&["--verify-plan"], 0);
    assert!(String::from_utf8_lossy(&custom.stdout).contains("printf synthetic"));
    fs::write(&file, r#"{"commands":[]}"#).unwrap();
    env.run(&["--verify-plan"], 1);
    env.run(&["--verify"], 1);
    env.run(&["--verify", "-e", "hi", "--plan"], 1);
    assert!(!root.join("executed").exists());
    assert!(!env.root().exists());
}

#[test]
fn invalid_arguments_fail_before_setup_trust_logging_and_model_requests() {
    let env = Sandbox::new();
    for args in [
        &["-e", "not-for-errors", "--plna"][..],
        &["serve", "--unknown"],
        &["--trust-mcp", "--doctor"],
        &["init", "--verify"],
        &["--continue", "--session", "id"],
        &["--sessions", "--search"],
        &["session", "sumary", "id"],
        &["--sesions=not-for-errors"],
        &["--yes", "-y", "-e", "not-for-errors"],
    ] {
        let result = env.run(args, 1);
        let err = String::from_utf8(result.stderr).unwrap();
        assert!(
            result.stdout.is_empty() && err.contains("--help"),
            "{args:?} {err}"
        );
        assert!(!err.contains("not-for-errors"));
        assert!(!env.root().exists());
    }
    let result = env.run(&["--sesions"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("--sessions"));
}

#[test]
fn line_range_preview_is_offline_and_rejects_invalid_selectors_atomically() {
    let env = Sandbox::new();
    fs::write(
        env.work.path().join("résumé 1"),
        "OUTSIDE\n第二行\nthird\nOUTSIDE",
    )
    .unwrap();
    let preview = env.run(&["--preview-refs", "-e", "review @\"résumé 1\"#L2-3"], 0);
    let json: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(json[0]["lines"], serde_json::json!({"start":2,"end":3}));
    assert_eq!(json[0]["path"], "résumé 1");
    assert_eq!(json[0]["content"], "第二行\nthird\n");
    for flag in ["--refs", "--preview-refs"] {
        let result = env.run(&[flag, "-e", "@\"résumé 1\"#L1 @\"résumé 1\"#L3-1"], 1);
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("OUTSIDE"));
    }
    assert!(!env.root().exists());
}

#[test]
fn revoking_project_mcp_trust_works_offline_with_changed_or_invalid_configuration() {
    let env = Sandbox::new();
    let config = env.work.path().join("mcporter.json");
    fs::write(
        &config,
        r#"{"mcpServers":{"local":{"command":"not-started","env":{"SECRET":"SENSITIVE"}}}}"#,
    )
    .unwrap();
    env.run(&["--trust-mcp"], 0);
    let record = fs::read_dir(env.root().join("mcp-trust"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_to_string(&record).unwrap().len(), 64);
    fs::write(&config, "unparseable").unwrap();
    for args in [
        ["--untrust-mcp", "--trust-mcp"],
        ["--untrust-mcp", "--plan"],
        ["--untrust-mcp", "--doctor"],
    ] {
        env.run(&args, 1);
        assert!(record.is_file());
    }
    env.run(&["--untrust-mcp"], 0);
    assert!(!record.exists());
    env.run(&["--untrust-mcp"], 0);
    assert!(!env.root().join("config.json").exists());
    assert!(!env.root().join("sessions").exists());
}

#[cfg(unix)]
#[test]
fn git_reference_preview_is_offline_scoped_and_never_executes_workspace_git() {
    use std::os::unix::fs::PermissionsExt;
    let env = Sandbox::new();
    let root = env.work.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(root)
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", "-b", "main"]);
    fs::write(root.join("git"), "#!/bin/sh\nprintf ran > unexpected\n").unwrap();
    fs::set_permissions(root.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("sample"), "staged\n").unwrap();
    fs::write(root.join(".env.fixture"), "PROTECTED-VALUE").unwrap();
    git(&["add", "sample", ".env.fixture"]);
    fs::write(root.join("sample"), "working\n").unwrap();
    let out = env.run(&["--preview-refs", "-e", "@git:staged @git:diff"], 0);
    let items: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(items[0]["path"], "git:staged");
    assert_eq!(items[0]["omitted"], 1);
    assert!(items[0]["content"].as_str().unwrap().contains("+staged"));
    assert!(!items[0]["content"].as_str().unwrap().contains("working"));
    assert!(items[1]["content"].as_str().unwrap().contains("+working"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("PROTECTED-VALUE"));
    for invalid in [
        "@git:last",
        "@git:--help",
        "@git:diff#L1",
        "@git:diff @git:missing",
    ] {
        assert!(
            env.run(&["--preview-refs", "-e", invalid], 1)
                .stdout
                .is_empty()
        );
    }
    assert!(!env.root().exists() && !root.join("unexpected").exists());
}

#[test]
fn machine_errors_have_one_envelope_and_reject_invalid_arguments_before_setup() {
    let env = Sandbox::new();
    for args in [
        &["--json", "-e", "x", "--stream-json"][..],
        &["-e", "x", "--json", "--model"],
        &["-e", "x", "--stream-json", "--model", "bad model"],
        &["--stream-json", "--exec", "message", "--bogus"],
        &["--json", "-e", "secret prompt", "--output", "--output"],
    ] {
        let out = env.run(args, 1);
        let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(row["type"], "result");
        assert_eq!(row["error"]["code"], "invalid_arguments");
        assert_eq!(row["exit_code"], 1);
        assert!(row["answer"].is_null() && row["session_id"].is_null());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("secret prompt"));
    }
    assert!(env.run(&["-e", "--json", "--bogus"], 1).stdout.is_empty());
    assert!(!env.root().exists());
}

#[test]
fn structured_preparation_failures_include_ids_and_do_not_print_the_raw_error() {
    let env = Sandbox::new();
    for (args, code) in [
        (
            &["-e", "@missing", "--refs", "--stream-json"][..],
            "references",
        ),
        (
            &["--session", "nonexistent", "-e", "hello", "--json"],
            "session",
        ),
    ] {
        let out = env.run(args, 1);
        let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(row["error"]["code"], code);
        assert!(row["task_id"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(row["session_id"].is_null() && row["answer"].is_null());
        assert_eq!(row["runs"], 0);
    }
    fs::create_dir_all(env.root()).unwrap();
    let config = env.root().join("config.json");
    let before = r#"{"vendor":"NO-SUCH-PROVIDER","api_key":"private-key-for-fixture"}"#;
    fs::write(&config, before).unwrap();
    let out = env.run(
        &[
            "--model",
            "one-shot",
            "--json",
            "--output",
            "报告.json",
            "-e",
            "x",
        ],
        1,
    );
    assert_eq!(
        fs::read(env.work.path().join("报告.json")).unwrap(),
        out.stdout
    );
    for bytes in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("private-key-for-fixture") && !text.contains("NO-SUCH-PROVIDER"));
    }
    let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["error"]["code"], "config");
    assert_eq!(fs::read_to_string(config).unwrap(), before);
    assert!(!env.root().join("sessions").exists());
}

#[test]
fn output_preflight_never_clobbers_or_follows_existing_targets() {
    let env = Sandbox::new();
    let root = env.work.path();
    fs::write(root.join("keep"), "user data").unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("new", root.join("link")).unwrap();
    for dest in ["keep", "folder", "missing/out", "new/"] {
        let out = env.run(&["-e", "message", "--output", dest, "--json"], 1);
        let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(row["error"]["code"], "output");
    }
    #[cfg(unix)]
    env.run(&["-e", "message", "--output", "link"], 1);
    assert!(!root.join("new").exists() && !env.root().exists());
    assert_eq!(fs::read_to_string(root.join("keep")).unwrap(), "user data");
}

#[test]
fn image_preview_is_offline_and_never_serializes_bytes_or_directories() {
    let env = Sandbox::new();
    let dir = env.work.path().join("private-name");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("a b.png");
    image::RgbImage::from_pixel(12, 9, image::Rgb([3, 4, 5]))
        .save(&file)
        .unwrap();
    let args = [
        "--image",
        "private-name/a b.png",
        "-e",
        "look",
        "--preview-refs",
    ];
    let output = env.run(&args, 0);
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result[0]["name"], "a b.png");
    assert_eq!(result[0]["kind"], "image");
    assert_eq!(result[0]["width"], 12);
    assert_eq!(result[0]["height"], 9);
    let text = result.to_string();
    assert!(!text.contains("private-name") && !text.contains("base64") && !text.contains("iVBOR"));
    fs::write(env.work.path().join("readme"), "copy").unwrap();
    let mixed = env.run(
        &[
            "--image",
            file.to_str().unwrap(),
            "-e",
            "look @readme",
            "--preview-refs",
        ],
        0,
    );
    let result: serde_json::Value = serde_json::from_slice(&mixed.stdout).unwrap();
    assert_eq!(result[0]["content"], "copy");
    assert_eq!(result[1]["name"], "a b.png");
    fs::write(file, b"not an image").unwrap();
    for invalid in ["private-name/a b.png", "../private.png", "absent.webp"] {
        let output = env.run(&["-e", "look", "--image", invalid, "--json"], 1);
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["error"]["code"], "images");
        assert!(!result.to_string().contains(invalid));
    }
    assert!(!env.root().exists());
}

#[test]
fn absent_vision_model_rejected_before_provider_and_session() {
    let env = Sandbox::new();
    fs::create_dir(env.root()).unwrap();
    fs::write(
        env.root().join("config.json"),
        r#"{"vendor":"glm","model":"text","api_key":"dummy"}"#,
    )
    .unwrap();
    image::RgbImage::new(2, 3)
        .save(env.work.path().join("a.png"))
        .unwrap();
    let output = env.run(&["--json", "-e", "look", "--image", "a.png"], 1);
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "vision_model");
    assert!(!env.root().join("sessions").exists());
}

#[test]
fn offline_index_and_auto_references_are_isolated_and_check_visibility() {
    let env = Sandbox::new();
    let work = env.work.path();
    fs::write(
        work.join("invoice flow.rs"),
        "fn issue_invoice() -> u8 {\n  37\n}\nfn secret(){ /* BODY-CANARY */ }\n",
    )
    .unwrap();
    fs::write(work.join("notes.txt"), "manual note").unwrap();
    let json = |args: &[&str]| {
        serde_json::from_slice::<serde_json::Value>(&env.run(args, 0).stdout).unwrap()
    };
    assert_eq!(
        json(&["index", "status", "--json"])["stats"]["persisted"],
        false
    );
    assert_eq!(
        json(&["index", "search", "issue_invoice", "--json"])["hits"][0]["anchor"]["end"],
        3
    );
    assert!(!env.root().exists());
    assert_eq!(json(&["index", "build", "--json"])["stats"]["added"], 1);
    let preview = json(&[
        "--auto-refs",
        "--preview-refs",
        "-e",
        "inspect issue_invoice",
    ]);
    assert_eq!(preview[0]["path"], "invoice flow.rs");
    assert!(preview[0]["content"].as_str().unwrap().contains("37"));
    assert!(!preview.to_string().contains("BODY-CANARY"));
    let both = json(&[
        "--refs",
        "--preview-refs",
        "--auto-refs",
        "-e",
        "inspect issue_invoice @notes.txt",
    ]);
    assert_eq!(both[0]["content"], "manual note");
    assert_eq!(both[1]["path"], "invoice flow.rs");
    fs::write(work.join(".ignore"), "invoice flow.rs\n").unwrap();
    let refreshed = json(&["index", "refresh", "--json"]);
    assert_eq!(refreshed["stats"]["removed"], 1);
    let none = env.run(&["--auto-refs", "--json", "-e", "issue_invoice"], 1);
    let result: serde_json::Value = serde_json::from_slice(&none.stdout).unwrap();
    assert_eq!(result["error"]["code"], "references");
    assert!(!env.root().join("sessions").exists());
    assert!(!env.root().join("config.json").exists());
    assert!(!env.root().join("logs").exists());
}

#[test]
fn invalid_index_and_automatic_selection_arguments_are_rejected_before_setup() {
    let env = Sandbox::new();
    for args in [
        &["index", "unknown"][..],
        &["index", "task"],
        &["index", "search", "--json"],
        &["index", "overview", "extra"],
        &["index", "build", "in:../outside"],
        &["index", "impact", "in:/absolute", "price"],
        &["index", "task", "in:src"],
        &["index", "rebuild", "--yes"],
        &["index", "build", "--json", "--json"],
        &["--auto-refs"],
        &["--auto-refs", "--session", "abc", "-e", "/continue"],
        &["--auto-refs", "-e", "x", "--auto-refs"],
    ] {
        env.run(args, 1);
    }
    assert!(!env.root().exists());
}

#[test]
fn lsp_status_is_offline_and_queries_respect_the_global_kill_switch() {
    let s = Sandbox::new();
    fs::create_dir(s.work.path().join(".baiji")).unwrap();
    fs::write(
        s.work.path().join(".baiji/config.json"),
        r#"{"lsp":{"enabled":false}}"#,
    )
    .unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&s.run(&["lsp", "status", "--json"], 0).stdout).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 4);
    for row in value.as_array().unwrap() {
        assert_eq!(row["enabled"], true);
        assert_eq!(row["running"], false);
        assert_eq!(row["automatic"], false);
    }
    s.run(&["lsp", "definition", "no.ts:0:1"], 1);
    s.run(&["lsp", "start", "python"], 1);
    let result = s
        .command(&["lsp", "diagnostics", "a.py", "--json"])
        .env("BAIJI_LSP", "off")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["error"],
        "disabled"
    );
    assert!(!s.root().exists());
}

#[test]
fn skills_inspection_is_offline_and_omits_bodies_credentials_and_server_commands() {
    let s = Sandbox::new();
    let local = s.work.path().join(".baiji/skills/review");
    fs::create_dir_all(&local).unwrap();
    fs::write(
        local.join("SKILL.md"),
        "---\ndescription: local review\n---\nPRIVATE-BODY",
    )
    .unwrap();
    let mcp = s.work.path().join("mcporter.json");
    fs::write(
        &mcp,
        r#"{"mcpServers":{"catalog":{"command":"DO-NOT-RUN","env":{"TOKEN":"PRIVATE-KEY"}}}}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        let result = s.run(args, 0);
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(!text.contains("PRIVATE") && !text.contains("DO-NOT-RUN"));
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let list = run(&["skills", "--json"]);
    assert_eq!(list["items"][0]["source"], "project");
    assert_eq!(list["items"][0]["status"], "active");
    let report = run(&["skills", "doctor", "--json"]);
    assert_eq!(report["mcp"]["state"], "untrusted");
    assert_eq!(report["mcp"]["servers"][0], "catalog");
    assert!(!s.root().exists());
    s.run(&["skills", "disable", "review"], 1);
    s.run(&["skills", "show", "missing", "--json"], 1);
    assert!(!s.root().exists());
    fs::create_dir_all(s.root()).unwrap();
    fs::write(
        s.root().join("config.json"),
        r#"{"api_key":"PRIVATE-KEY","skills":{"disabled":["review"]}}"#,
    )
    .unwrap();
    let one = run(&["skills", "show", "review", "--json"]);
    assert_eq!(one["status"], "config_off");
    fs::write(
        s.work.path().join(".baiji/config.json"),
        r#"{"skills":{"disabled":[]}}"#,
    )
    .unwrap();
    assert_eq!(
        run(&["skills", "list", "--json"])["items"][0]["status"],
        "active"
    );
    fs::write(mcp, "{").unwrap();
    assert_eq!(
        run(&["skills", "doctor", "--json"])["mcp"]["state"],
        "invalid"
    );
    assert!(!s.root().join("sessions").exists());
    assert!(!s.root().join("logs").exists());
}

#[test]
fn projects_cli_and_explicit_cwd_are_offline_and_scoped() {
    let s = Sandbox::new();
    let root = s.work.path();
    let other = root.join("work trees").join("二");
    fs::create_dir_all(other.join(".baiji/skills/local")).unwrap();
    fs::write(other.join(".baiji/skills/local/SKILL.md"), "LOCAL-BODY").unwrap();
    fs::write(other.join("note.txt"), "OTHER").unwrap();
    fs::write(root.join("note.txt"), "ORIGINAL").unwrap();
    let output = |args: &[&str]| String::from_utf8(s.run(args, 0).stdout).unwrap();
    let inspect = |args: &[&str]| serde_json::from_str::<serde_json::Value>(&output(args)).unwrap();
    let path = "work trees/二";
    assert_eq!(inspect(&["projects", "--json"]), serde_json::json!([]));
    let view = output(&["-C", path, "--preview-refs", "-e", "@note.txt"]);
    assert!(view.contains("OTHER") && !view.contains("ORIGINAL"));
    let items = inspect(&["--cwd", path, "skills", "--json"]);
    assert_eq!(items["items"][0]["name"], "local");
    assert!(!items.to_string().contains("LOCAL-BODY"));
    for args in [
        &["-C", "missing", "-e", "msg"][..],
        &["-C", path, "--cwd", path],
        &["--add-dir", "missing", "-e", "test"],
        &["-C", path, "serve"],
        &["--add-dir", "."],
        &["projects", "add", "--json"],
        &["--add-dir", path, "--sessions"],
    ] {
        s.run(args, 1);
    }
    assert!(!s.root().exists());
    let list = inspect(&["projects", "pin", path, "--json"]);
    assert_eq!(list[0]["pinned"], true);
    assert_eq!(
        list[0]["path"],
        other.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        inspect(&["-C", path, "projects", "list", "--json"])[0]["current"],
        true
    );
    assert_eq!(
        inspect(&["projects", "forget", path, "--json"]),
        serde_json::json!([])
    );
    assert!(other.join("note.txt").exists());
    for p in ["config.json", "sessions", "logs", "mcp-trust"] {
        assert!(!s.root().join(p).exists());
    }
}

#[test]
fn usage_reports_are_offline_validated_and_do_not_require_a_model() {
    let s = Sandbox::new();
    let read = |args: &[&str]| {
        serde_json::from_slice::<serde_json::Value>(&s.run(args, 0).stdout).unwrap()
    };
    let empty = read(&["usage", "--json"]);
    assert_eq!(empty["totals"]["total_tokens"], 0);
    assert_eq!(empty["totals"]["estimated_cost"], serde_json::Value::Null);
    s.run(&["usage", "model", "--from", "2027-02-29"], 1);
    s.run(&["usage", "--model", "test", "--period", "day"], 1);
    assert!(!s.root().exists());
    fs::create_dir_all(s.root()).unwrap();
    fs::write(
        s.root().join("config.json"),
        r#"{"api_key":"KEY-CANARY","usage":{"daily_tokens":500}}"#,
    )
    .unwrap();
    fs::create_dir_all(s.work.path().join(".baiji")).unwrap();
    fs::write(
        s.work.path().join(".baiji/config.json"),
        r#"{"usage":{"enabled":false}}"#,
    )
    .unwrap();
    let r = read(&["usage", "budget", "--json"]);
    assert_eq!(r["enabled"], true);
    assert_eq!(r["budgets"][0]["limit"], 500.0);
    assert!(!r.to_string().contains("CANARY"));
    let output = s
        .command(&["usage", "--json"])
        .env("BAIJI_USAGE", "off")
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["enabled"],
        false
    );
    for name in ["usage", "sessions", "logs", "projects.json"] {
        assert!(!s.root().join(name).exists());
    }
}

#[test]
fn design_review_is_offline_and_rejects_incomplete_or_mixed_requests() {
    let env = Sandbox::new();
    let dir = env.work.path().join(".baiji/specs");
    fs::create_dir_all(&dir).unwrap();
    let doc = r#"## Requirements
- [R1] Deliver the operation
## Design
Use module A and its public caller.
## Tasks
- [ ] [R1] Cover module A
## Acceptance
```baiji-cases
[{"name":"example","requirement":"R1","input":"private-case","expected":"private-result"}]
```
"#;
    fs::write(dir.join("demo.md"), doc).unwrap();
    fs::write(
        env.work.path().join(".baiji/verify.json"),
        r#"{"spec_runner":"printf bad > ran"}"#,
    )
    .unwrap();
    let result = env.run(&["spec", "check", "demo", "--json"], 0);
    let summary: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(summary["cases"], 1);
    assert_eq!(summary["runner_configured"], true);
    assert_eq!(summary["digest"].as_str().unwrap().len(), 64);
    assert!(!summary.to_string().contains("private-") && !summary.to_string().contains("printf"));
    for args in [
        &["spec", "check", "../demo"][..],
        &["spec", "check", "missing", "--json"],
        &["--stages", "-e", "demo"],
        &["--clarify", "-e", "reply"],
        &["--session", "s", "--clarify", "--verify", "-e", "reply"],
        &["--session", "s", "--clarify", "--design", "-e", "reply"],
        &["--stages", "--design", "--plan", "-e", "demo"],
        &["--design", "--verify", "-e", "demo"],
        &["--design", "--plan", "-e", "demo"],
        &["--approve-spec", "not-a-digest", "-e", "demo"],
        &[
            "--approve-spec",
            summary["digest"].as_str().unwrap(),
            "-e",
            "run",
        ],
        &["--design", "--session", "old", "-e", "demo"],
    ] {
        env.run(args, 1);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("demo.md"), dir.join("link.md")).unwrap();
        env.run(&["spec", "check", "link"], 1);
    }
    assert!(!env.root().exists());
    assert!(!env.work.path().join("ran").exists());
}
