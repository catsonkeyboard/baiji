//! 真实 CLI + 隔离用户目录。不需要凭证，也不连接模型。
use baiji_harness::project_key;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

struct Sandbox {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            project: tempfile::tempdir().unwrap(),
        }
    }

    fn sessions(&self) -> PathBuf {
        self.home.path().join(".baiji/sessions")
    }

    fn seed(&self, id: &str, project: Option<&str>, question: &str) -> PathBuf {
        let dir = self.sessions();
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join(format!("{id}.jsonl"));
        let rows = [
            json!({"record":"started","meta":{"id":id,"project":project,
                "created_at":"2026-01-02T12:00:00Z"}}),
            json!({"record":"message","message":{"role":"user","content":question}}),
            json!({"record":"title","title":"First title"}),
            json!({"record":"message","message":{"role":"assistant","content":"early result",
                "reasoning":[{"text":"private-reasoning"}],
                "tool_calls":[{"id":"t","name":"read","arguments":{"path":"private-path"}}]}}),
            json!({"record":"message","message":{"role":"tool","content":"","tool_results":[
                {"tool_call_id":"t","content":"private-output"}]}}),
            json!({"record":"summary","content":"private-summary","kept_messages":0}),
            json!({"record":"message","message":{"role":"system","content":"private-system"}}),
            json!({"record":"message","message":{"role":"user","content":"second question"}}),
            json!({"record":"message","message":{"role":"assistant","content":"final result"}}),
            json!({"record":"todo","items":[{"id":1,"content":"test","status":"done"}]}),
        ];
        fs::write(
            &log,
            rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
        )
        .unwrap();
        log
    }

    fn cli(&self, args: &[&str], success: bool) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_baiji"))
            .args(args)
            .current_dir(self.project.path())
            .env_clear()
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), success, "{args:?} {stderr}");
        assert!(!stderr.contains("panicked") && !stderr.contains("private-"));
        if success {
            assert!(stderr.is_empty(), "{stderr}");
        }
        assert!(!self.home.path().join(".baiji/config.json").exists());
        assert!(!self.home.path().join(".baiji/logs").exists());
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.cli(args, true)).unwrap()
    }
}

#[test]
fn labels_are_durable_without_touching_history_or_starting_a_session() {
    let env = Sandbox::new();
    let key = project_key(env.project.path());
    let log = env.seed("s1", Some(&key), "迁移 ApiServer");
    let before = fs::read(&log).unwrap();
    env.cli(&["session", "rename", "s1", "  一次迁移  "], true);
    env.cli(&["session", "favorite", "s1"], true);
    env.cli(&["session", "pin", "s1"], true);
    let saved = env.json(&[
        "--sessions",
        "--favorites",
        "--search",
        "APISERVER",
        "--json",
    ]);
    assert_eq!(saved[0]["title"], "一次迁移");
    assert_eq!(saved[0]["pinned"], true);
    assert_eq!(
        env.json(&["--sessions", "--search", "private", "--json"]),
        json!([])
    );
    assert!(
        env.cli(&["--sessions", "--search", "一次"], true)
            .contains("★")
    );
    env.cli(&["session", "archive", "s1"], true);
    assert_eq!(env.json(&["--sessions", "--json"]), json!([]));
    assert_eq!(
        env.json(&["--sessions", "--archived", "--json"])[0]["id"],
        "s1"
    );
    env.cli(&["--continue", "-e", "stop"], false);
    for action in ["unarchive", "unfavorite", "unpin"] {
        env.cli(&["session", action, "s1"], true);
    }
    let meta = env.json(&["--sessions", "--json"]);
    assert_eq!(meta[0]["pinned"], false);
    assert_eq!(meta[0]["favorite"], false);
    assert_eq!(meta[0]["title"], "一次迁移");
    assert_eq!(fs::read(&log).unwrap(), before);
    let store = baiji_harness::JsonlStore::new(env.sessions());
    assert_eq!(
        store.load("s1").unwrap().meta.title.as_deref(),
        Some("一次迁移")
    );
}

#[test]
fn export_reads_precompaction_text_and_cannot_overwrite_or_emit_internal_fields() {
    let env = Sandbox::new();
    let log = env.seed("old", None, "历史输入");
    let before = fs::read(&log).unwrap();
    let summary = env.json(&["session", "summary", "old", "--json"]);
    assert_eq!(summary["first_question"], "历史输入");
    assert_eq!(summary["last_answer"], "final result");
    assert_eq!(summary["turns"], 2);
    assert_eq!(summary["tool_calls"], 1);
    assert_eq!(summary["total_todos"], 1);
    assert_eq!(summary["open_todos"], 0);
    for file in ["history.md", "history.json"] {
        env.cli(&["session", "export", "old", file], true);
        let dest = env.project.path().join(file);
        let data = fs::read_to_string(&dest).unwrap();
        assert!(
            data.contains("历史输入")
                && data.contains("early result")
                && data.contains("final result")
        );
        assert!(!data.contains("private-"));
        if file.ends_with(".json") {
            let json: Value = serde_json::from_str(&data).unwrap();
            assert_eq!(json["messages"].as_array().unwrap().len(), 4);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        env.cli(&["session", "export", "old", file], false);
        assert_eq!(fs::read_to_string(dest).unwrap(), data);
    }
    env.cli(&["session", "export", "old", "bad.txt"], false);
    env.cli(
        &[
            "session",
            "export",
            "old",
            env.sessions().join("out.json").to_str().unwrap(),
        ],
        false,
    );
    assert_eq!(fs::read(&log).unwrap(), before);
}

#[test]
fn foreign_projects_are_read_only_and_never_auto_resumed() {
    let env = Sandbox::new();
    env.seed("foreign", Some("another"), "private-foreign");
    env.seed("legacy", None, "untagged");
    assert_eq!(
        env.json(&["--sessions", "--search", "private-foreign", "--json"]),
        json!([])
    );
    assert_eq!(
        env.json(&["--sessions", "--search", "another", "--json"])[0]["id"],
        "foreign"
    );
    for cmd in [
        vec!["session", "archive", "foreign"],
        vec!["session", "summary", "foreign"],
        vec!["session", "export", "foreign", "foreign.md"],
        vec!["session", "rename", "../foreign", "bad"],
        vec!["session", "rename", "legacy", "  "],
        vec!["--session", "foreign"],
        vec!["--session", "unknown", "-e", "query"],
        vec!["--continue", "--session", "legacy"],
        vec!["--continue"],
    ] {
        env.cli(&cmd, false);
    }
    assert!(!env.project.path().join("foreign.md").exists());
    assert_eq!(fs::read_dir(env.sessions()).unwrap().count(), 2);
}

#[test]
fn latest_is_based_on_real_activity_and_ignores_empty_and_archived_sessions() {
    let env = Sandbox::new();
    let key = project_key(env.project.path());
    let old = env.seed("z_old", Some(&key), "old");
    let recent = env.seed("a_recent", Some(&key), "recent");
    let newest = env.seed("newest", Some(&key), "archived");
    for (i, file) in [old, recent, newest].iter().enumerate() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(10_000 + i as u64);
        fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }
    env.cli(&["session", "archive", "newest"], true);
    env.cli(&["session", "pin", "z_old"], true);
    env.cli(&["session", "rename", "z_old", "renamed"], true);
    baiji_harness::JsonlStore::new(env.sessions())
        .empty_session(key.clone())
        .unwrap();
    let lib = baiji_harness::SessionLibrary::new(env.sessions(), Some(key));
    assert_eq!(lib.latest().unwrap(), "a_recent");
    assert_eq!(env.json(&["--sessions", "--json"])[0]["id"], "z_old");
}

#[test]
fn broken_labels_do_not_block_other_sessions_or_damage_the_log() {
    let env = Sandbox::new();
    let key = project_key(env.project.path());
    env.seed("healthy", Some(&key), "healthy");
    let log = env.seed("broken", Some(&key), "broken");
    let labels = log.with_extension("meta.json");
    fs::write(&labels, "{").unwrap();
    let lib = baiji_harness::SessionLibrary::new(env.sessions(), Some(key));
    assert_eq!(lib.latest().unwrap(), "healthy");
    let list = env.json(&["--sessions", "--json"]);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], "healthy");
    let store = baiji_harness::JsonlStore::new(env.sessions());
    assert_eq!(
        store.load("broken").unwrap().meta.title.as_deref(),
        Some("First title")
    );
    env.cli(&["session", "pin", "broken"], false);
    assert_eq!(fs::read_to_string(labels).unwrap(), "{");
    env.cli(&["--session", "healthy"], false);
}

#[cfg(unix)]
#[test]
fn competing_writer_blocks_metadata_changes_until_released() {
    let env = Sandbox::new();
    let log = env.seed("one", None, "body");
    let writer = fs::File::open(&log).unwrap();
    writer.try_lock().unwrap();
    env.cli(&["session", "rename", "one", "conflict"], false);
    assert!(!log.with_extension("meta.json").exists());
    drop(writer);
    env.cli(&["session", "rename", "one", "available"], true);
    assert_eq!(env.json(&["--sessions", "--json"])[0]["title"], "available");
}

#[test]
fn task_summary_is_offline_and_compaction_does_not_hide_it() {
    use std::io::Write;
    let env = Sandbox::new();
    let key = project_key(env.project.path());
    let log = env.seed("recover", Some(&key), "start");
    let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
    for row in [
        json!({"record":"task","state":{"goal":"Keep-CASE","experts":true,"status":"running","verification":{"status":"checking","passed":0,"planned":3,"files":2,"lines":[4,1]}}}),
        json!({"record":"todo","items":[{"id":7,"content":"next action","status":"in_progress","note":"waiting"}]}),
        json!({"record":"summary","content":"prior","kept_messages":0}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    drop(file);
    let before = fs::read(&log).unwrap();
    let info = env.json(&["session", "summary", "recover", "--json"]);
    let task = &info["task"];
    assert_eq!(task["goal"], "Keep-CASE");
    assert_eq!(task["status"], "interrupted");
    assert_eq!(task["verification"]["status"], "interrupted");
    assert_eq!(task["next"], "next action");
    assert_eq!(task["next_note"], "waiting");
    assert_eq!(task["can_continue"], true);
    assert_eq!(task["paused"], true);
    assert!(
        env.cli(&["session", "summary", "recover"], true)
            .contains("Keep-CASE")
    );
    env.cli(&["-e", "/continue"], false);
    env.cli(
        &["--session", "recover", "-e", "/continue", "--plan"],
        false,
    );
    assert_eq!(fs::read(&log).unwrap(), before);
}
