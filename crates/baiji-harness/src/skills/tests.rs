use super::*;
use serde_json::json;
use std::fs;
fn write(root: &Path, folder: &str, name: &str, body: &str) {
    let path = root.join(folder);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {folder} summary\n---\n{body}"),
    )
    .unwrap();
}
#[test]
fn provenance_and_quarantine_keep_the_winning_entry_only() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write(user.path(), "general", "review", "USER-CANARY");
    write(project.path(), "team", "review", "PROJECT-CANARY");
    let root = project.path();
    write(root, "empty", "bad", "  ");
    write(root, "huge", "huge", &"x".repeat(1024 * 1024));
    fs::create_dir(root.join("missing")).unwrap();
    fs::create_dir(root.join("broken")).unwrap();
    fs::write(root.join("broken/SKILL.md"), "---\nname: broken").unwrap();
    let registry = Registry::new(
        Catalog::discover(&[user.path().into(), root.into()]),
        true,
        &[],
    );
    let report = registry.listing();
    assert_eq!(report.items.len(), 1);
    let entry = &report.items[0];
    assert_eq!(
        (entry.name.as_str(), entry.source, entry.directory.as_str()),
        ("review", Source::Project, "team")
    );
    for kind in [
        Problem::Shadowed,
        Problem::Missing,
        Problem::TooLarge,
        Problem::Invalid,
    ] {
        assert!(report.issues.iter().any(|i| i.problem == kind));
    }
    let view = serde_json::to_string(&report).unwrap();
    assert!(!view.contains("CANARY") && !view.contains(root.to_str().unwrap()));
    let prompt = registry.prompt().unwrap();
    assert!(prompt.contains("team summary") && !prompt.contains("CANARY"));
}
#[tokio::test]
async fn tool_prompt_and_runtime_toggle_share_the_same_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let scan = || Catalog::discover(&[dir.path().into()]);
    let registry = Registry::new(scan(), true, &[]);
    let tool = SkillTool::managed(registry.clone());
    assert!(!tool.available());
    write(dir.path(), "abc", "project-test", "first");
    registry.replace(scan(), true, &[]);
    assert!(tool.available());
    let call = || tool.execute(json!({"name":"project-test"}));
    assert!(call().await.unwrap().content.contains("first"));
    registry.set_enabled("project-test", false).unwrap();
    assert!(!tool.available() && registry.prompt().is_none());
    assert!(call().await.unwrap().is_error);
    write(dir.path(), "abc", "project-test", "updated");
    registry.replace(scan(), true, &[]);
    assert_eq!(registry.listing().items[0].status, Status::SessionOff);
    assert_eq!(
        registry.effective_policy(),
        (true, vec!["project-test".to_owned()])
    );
    registry.set_enabled("project-test", true).unwrap();
    assert!(registry.prompt().unwrap().contains("project-test"));
    assert!(call().await.unwrap().content.contains("updated"));
    registry.replace(scan(), true, &["project-test".into()]);
    assert_eq!(
        registry.set_enabled("project-test", true),
        Err(ChangeError::ConfiguredOff)
    );
    assert!(!tool.available() && call().await.unwrap().is_error);
    registry.replace(scan(), false, &[]);
    assert_eq!(registry.listing().items[0].status, Status::AllOff);
    assert_eq!(
        registry.set_enabled("project-test", true),
        Err(ChangeError::ConfiguredOff)
    );
    assert_eq!(
        registry.set_enabled("unknown", true),
        Err(ChangeError::Missing)
    );
    assert!(!tool.available() && registry.prompt().is_none());
}
#[tokio::test]
async fn session_history_is_bounded_and_omits_user_arguments() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "check", "check", "BODY-CANARY");
    let registry = Registry::new(Catalog::discover(&[dir.path().into()]), true, &[]);
    let tool = SkillTool::managed(registry.clone());
    for _ in 0..103 {
        let _ = tool.execute(json!({"name":"ARG-CANARY"})).await.unwrap();
    }
    assert!(
        tool.execute(json!({"name":"check","file":"FILE-CANARY"}))
            .await
            .unwrap()
            .is_error
    );
    let listing = registry.listing();
    assert_eq!(listing.calls.len(), 100);
    assert_eq!(listing.calls[0].outcome, Outcome::FileError);
    assert!(listing.calls[0].bundled);
    assert_eq!(listing.calls[1].outcome, Outcome::Missing);
    assert!(!serde_json::to_string(&listing).unwrap().contains("CANARY"));
    registry.set_enabled("check", false).unwrap();
    registry.reset_session();
    assert!(registry.listing().calls.is_empty() && tool.available());
    assert_eq!(registry.effective_policy(), (true, vec![]));
}
#[cfg(unix)]
#[tokio::test]
async fn reject_linked_manifests_and_swapped_directories() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("SKILL.md"), "SECRET").unwrap();
    fs::write(outside.path().join("private"), "SECRET").unwrap();
    let root = home.path();
    symlink(outside.path(), root.join("linked")).unwrap();
    fs::create_dir(root.join("doc")).unwrap();
    symlink(outside.path().join("SKILL.md"), root.join("doc/SKILL.md")).unwrap();
    write(root, "ok", "ok", "valid");
    let registry = Registry::new(Catalog::discover(&[root.into()]), true, &[]);
    assert_eq!(
        registry
            .listing()
            .issues
            .iter()
            .filter(|i| i.problem == Problem::Unsafe)
            .count(),
        2
    );
    let tool = SkillTool::managed(registry);
    fs::rename(root.join("ok"), root.join("old")).unwrap();
    symlink(outside.path(), root.join("ok")).unwrap();
    let body = tool.execute(json!({"name":"ok"})).await.unwrap();
    assert!(!body.content.contains("private"));
    let file = tool
        .execute(json!({"name":"ok","file":"private"}))
        .await
        .unwrap();
    assert!(file.is_error && !file.content.contains("SECRET"));
}
