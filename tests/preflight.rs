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
fn shipped_example_matches_the_generated_template_and_passes_offline_diagnostics() {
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
        .env("ZHIPU_API_KEY", "synthetic-credential")
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success() && report["ready"] == true, "{report}");
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|check| check["status"] == "ok")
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
        stderr.contains("ZHIPU_API_KEY") && stderr.contains("config.json"),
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
        message.contains("日志") && message.contains("API Key"),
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
