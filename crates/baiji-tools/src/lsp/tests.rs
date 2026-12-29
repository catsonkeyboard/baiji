use super::*;
use document::{Encoding, load};
use serde_json::{Value, json};
use tempfile::TempDir;

fn sample() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("app.ts"), "a😀中x\r\nfinish\n").unwrap();
    (dir, root)
}

#[test]
fn command_coordinates_are_positive_and_keep_spaces() {
    let q = Query::parse("refs", "@\"my folder/a.ts\":23:11").unwrap();
    assert_eq!(
        (q.path.as_str(), q.line, q.column),
        ("my folder/a.ts", 23, 11)
    );
    for bad in [
        "app.ts:1",
        "app.ts:0:1",
        "app.ts:1:-1",
        "app.ts:1:0",
        "app.go:1:1",
    ] {
        assert!(Query::parse("definition", bad).is_err())
    }
    assert!(Query::parse("start", "app.rs:1:1").is_err());
    assert!(Query::parse("diagnostics", "app.rs").is_ok());
}

#[test]
fn unicode_and_multiline_ranges_round_trip() {
    let (_dir, root) = sample();
    let doc = load(&root, "app.ts").unwrap();
    for (enc, width) in [
        (Encoding::Utf8, 8),
        (Encoding::Utf16, 4),
        (Encoding::Utf32, 3),
    ] {
        let pos = doc.position(1, 4, enc).unwrap();
        assert_eq!(pos["character"], width);
        assert_eq!(doc.point(&pos, enc).unwrap(), (1, 4));
        let range = client::full_range("a\r\na😀中", enc);
        assert_eq!(range["end"], json!({"line":1,"character":width}));
    }
    assert!(doc.position(1, 6, Encoding::Utf16).is_err());
    assert!(
        doc.point(&json!({"line":0,"character":2}), Encoding::Utf16)
            .is_err()
    );
    assert_eq!(doc.position(3, 1, Encoding::Utf16).unwrap()["character"], 0);
    assert_eq!(
        client::full_range(&doc.text, Encoding::Utf16)["end"],
        json!({"line":2,"character":0})
    );
}
#[test]
fn restrict_local_sources_and_returned_uris() {
    let (_dir, root) = sample();
    for path in [".secret.ts", "target/app.ts", "node_modules/app.ts"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "secret").unwrap();
        assert!(load(&root, path).is_err());
    }
    assert!(load(&root, "../app.ts").is_err());
    assert!(document::uri_path(&root, "https://invalid/app.ts").is_err());
    assert!(document::uri_path(&root, "file:///etc/other.ts").is_err());
    assert!(load(&root, "app.ts").is_ok());
    std::fs::write(root.join("binary.ts"), b"x\x00").unwrap();
    assert!(load(&root, "binary.ts").is_err());
    assert!(excerpt(&root, "app.ts", 9).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("app.ts"), root.join("link.ts")).unwrap();
        assert!(load(&root, "link.ts").is_err());
    }
}

#[test]
fn parse_location_links_and_filter_foreign_or_duplicate_results() {
    let (_dir, root) = sample();
    let doc = load(&root, "app.ts").unwrap();
    std::fs::write(root.join("other file.ts"), "😀z").unwrap();
    let other = load(&root, "other file.ts").unwrap();
    let q = Query::parse("type", "app.ts:1:1").unwrap();
    let mut report = Report::new(&q, &doc, 1).unwrap();
    let range = json!({"start":{"line":0,"character":2},"end":{"line":0,"character":3}});
    let value = json!([{"targetUri":other.uri,"targetSelectionRange":range},
        {"uri":other.uri,"range":range},{"uri":"file:///etc/x.ts","range":range}, {"bad":1}]);
    report.parse(&root, &doc, &value, Encoding::Utf16).unwrap();
    assert_eq!(report.locations.len(), 1);
    assert_eq!(report.locations[0].column, 2);
    assert_eq!(report.locations[0].path, "other file.ts");
    assert_eq!(report.omitted, 2);
    assert!(!report.render().contains("/etc"));
}

#[test]
fn signature_hover_and_diagnostics_are_sanitized_and_bounded() {
    let (_dir, root) = sample();
    let doc = load(&root, "app.ts").unwrap();
    let q = Query::parse("signature", "app.ts:1:1").unwrap();
    let mut r = Report::new(&q, &doc, 2).unwrap();
    r.parse(&root,&doc,&json!({"signatures":[{"label":"f(a)","parameters":[{"documentation":"first"}]}],"activeParameter":0}),Encoding::Utf16).unwrap();
    assert!(r.text.contains("first"));
    r.action = Action::Hover;
    r.parse(
        &root,
        &doc,
        &json!({"contents":[{"value":"doc\u{1b}[0m"}]}),
        Encoding::Utf16,
    )
    .unwrap();
    assert!(r.text.contains("doc") && !r.text.contains('\x1b'));
    let item = json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"message":"bad","code":42});
    r.action = Action::Diagnostics;
    r.parse(&root, &doc, &Value::Array(vec![item; 102]), Encoding::Utf16)
        .unwrap();
    assert_eq!(r.counts(), (100, 0));
    assert_eq!(r.omitted, 2);
    assert_eq!(r.feedback().matches("bad").count(), 8);
    assert!(r.feedback().contains("fix relevant"));
    r.pending = true;
    assert!(!r.feedback().contains("errors"));
}
#[test]
fn reports_are_scoped_by_uri_and_version() {
    let inbox = wire::Inbox::default();
    let rx = inbox.open("x", 2);
    inbox.publish(&json!({"uri":"x","version":1,"diagnostics":[]}));
    inbox.publish(&json!({"uri":"other","version":2,"diagnostics":[]}));
    assert!(rx.borrow().is_none());
    inbox.publish(&json!({"uri":"x","version":2,"diagnostics":[]}));
    assert!(rx.borrow().as_ref().unwrap().versioned);
    let next = inbox.open("x", 3);
    assert!(next.borrow().is_none());
    inbox.publish(&json!({"uri":"x","diagnostics":[]}));
    assert!(!next.borrow().as_ref().unwrap().versioned);
}

#[test]
fn server_requests_never_execute_code_or_apply_edits() {
    let call = |method: &str| {
        wire::reply(
            &json!({"id":"req","method":method,"params":{"items":[{"section":"java.x"},{"section":"secrets"}]}}),
            &Value::Null,
            &json!({"java":{"x":4}}),
        )
    };
    assert_eq!(call("workspace/applyEdit")["result"]["applied"], false);
    assert_eq!(call("workspace/executeCommand")["error"]["code"], -32601);
    assert_eq!(call("workspace/configuration")["result"], json!([4, null]));
}

#[tokio::test]
async fn bounded_framing_handles_multiple_messages() {
    let mut bytes=&b"Content-Type: application/vscode-jsonrpc\r\ncontent-length: 2\r\n\r\n{}Content-Length: 4\r\n\r\nnull"[..];
    assert_eq!(wire::read(&mut bytes).await.unwrap(), json!({}));
    assert_eq!(wire::read(&mut bytes).await.unwrap(), Value::Null);
    for input in [
        "Content-Length: 99999999\r\n\r\n",
        "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        "Content-Length: 2\r\n\r\n{",
        "Content-Length: 1\r\n\r\n{",
        &"x".repeat(8200),
    ] {
        assert!(wire::read(&mut input.as_bytes()).await.is_err());
    }
}

#[tokio::test]
async fn project_trust_is_exact_and_disabling_diagnostics_is_independent() {
    let (_dir, root) = sample();
    let mut cfg = Settings {
        trusted_projects: vec![root.parent().unwrap().to_owned()],
        ..Settings::default()
    };
    let q = Query::parse("diagnostics", "app.ts").unwrap();
    let manager = Manager::new(&root, cfg.clone()).unwrap();
    assert_eq!(
        manager.query(&q, false).await.unwrap_err(),
        Error::Untrusted
    );
    assert!(manager.after_edit("app.ts").await.is_none());
    cfg.trusted_projects = vec![root.clone()];
    cfg.auto_diagnostics = false;
    let manager = Manager::new(&root, cfg.clone()).unwrap();
    assert!(manager.after_edit("app.ts").await.is_none());
    manager.stop(Language::TypeScript).await;
    assert_eq!(
        manager.query(&q, false).await.unwrap_err(),
        Error::Untrusted
    );
    cfg.enabled = false;
    assert_eq!(
        Manager::new(&root, cfg)
            .unwrap()
            .query(&q, true)
            .await
            .unwrap_err(),
        Error::Disabled
    );
}
#[test]
fn no_shell_commands_or_project_executables() {
    let (_dir, root) = sample();
    let mut cfg = Settings::default();
    cfg.servers.insert(
        Language::Python,
        CommandSpec {
            command: "python -m pylsp".into(),
            args: vec![],
        },
    );
    assert!(cfg.validate().is_err());
    cfg.servers.get_mut(&Language::Python).unwrap().command = root.join("app.ts");
    assert!(client::resolve(&root, &cfg, Language::Python).is_err());
    cfg.timeout_secs = 0;
    assert!(cfg.validate().is_err());
}
