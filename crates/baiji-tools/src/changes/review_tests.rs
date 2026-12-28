use super::*;
use crate::tools::WriteTool;
use baiji_agent::AgentTool;

struct Repo {
    root: tempfile::TempDir,
    history: ChangeHistory,
    tool: WriteTool,
}
impl Repo {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = Arc::new(ExecutionEnv::new(root.path()));
        let history = env.change_history();
        history.begin_task();
        Self {
            root,
            history,
            tool: WriteTool::new(env),
        }
    }
    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    async fn write(&self, name: &str, text: &str) -> u64 {
        let r = self
            .tool
            .execute(serde_json::json!({"path":name,"content":text}))
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        self.history.operations()[0].id
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.file(name)).unwrap()
    }
    async fn apply(&self, selection: Selection<'_>) {
        self.history
            .review(selection)
            .unwrap()
            .restore()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn earlier_hunk_can_be_undone_without_erasing_later_independent_lines() {
    let r = Repo::new();
    let initial = "一\r\nsame\nold\nsame2\nlast";
    fs::write(r.file("a"), initial).unwrap();
    let id = r.write("a", "二\r\nsame\nnew\nsame2\nlast").await;
    let task = r.history.operations()[0].task;
    r.history.begin_task();
    r.write("a", "二\r\nsame\nnew\nsame2\nchanged").await;
    assert_eq!(r.history.operations().len(), 2);
    assert_eq!(r.history.hunks(id).unwrap().len(), 2);
    assert!(
        !r.history
            .review(Selection::TaskId(task))
            .unwrap()
            .can_restore()
    );
    assert!(r.history.review(Selection::Hunk(id, 0)).is_err());
    assert!(r.history.review(Selection::Hunk(id, 3)).is_err());
    r.apply(Selection::Hunk(id, 1)).await;
    assert_eq!(r.read("a"), "一\r\nsame\nnew\nsame2\nchanged");
    r.apply(Selection::Redo).await;
    assert_eq!(r.read("a"), "二\r\nsame\nnew\nsame2\nchanged");
    r.apply(Selection::Operation(id)).await;
    assert_eq!(r.read("a"), "一\r\nsame\nold\nsame2\nchanged");
    r.apply(Selection::Latest).await;
    assert_eq!(r.read("a"), initial);
    r.apply(Selection::Redo).await;
    r.apply(Selection::Redo).await;
    assert_eq!(r.read("a"), "二\r\nsame\nnew\nsame2\nchanged");
}

#[tokio::test]
async fn overlapping_edits_and_late_recreation_are_never_silently_merged() {
    let r = Repo::new();
    fs::write(r.file("a"), "initial").unwrap();
    let id = r.write("a", "one").await;
    r.write("a", "two").await;
    assert!(r.history.review(Selection::Operation(id)).is_err());
    r.write("new", "data").await;
    r.apply(Selection::Latest).await;
    let redo = r.history.review(Selection::Redo).unwrap();
    fs::write(r.file("new"), "external").unwrap();
    assert!(redo.restore().await.is_err());
    assert_eq!(r.read("new"), "external");
    r.write("b", "branch").await;
    assert!(
        r.history
            .review(Selection::Redo)
            .unwrap()
            .files()
            .is_empty()
    );
    assert_eq!(r.read("a"), "two");
}

#[tokio::test]
async fn stacked_undo_redo_restores_contiguous_history_and_creation() {
    let r = Repo::new();
    for text in ["one", "two", "three"] {
        r.write("a", text).await;
    }
    for _ in 0..3 {
        r.apply(Selection::Latest).await;
    }
    assert!(!r.file("a").exists());
    for text in ["one", "two", "three"] {
        r.apply(Selection::Redo).await;
        assert_eq!(r.read("a"), text);
    }
    r.apply(Selection::Task).await;
    assert!(!r.file("a").exists());
    r.apply(Selection::Redo).await;
    assert_eq!(r.read("a"), "three");
}

#[tokio::test]
async fn failed_batch_compensates_creations_and_writes_then_permits_retry() {
    let r = Repo::new();
    fs::write(r.file("b"), "dirty").unwrap();
    for name in ["a", "b", "c"] {
        r.write(name, "agent").await;
    }
    let batch = r.history.review(Selection::Task).unwrap();
    let failure = batch
        .restore_checked(|i| {
            ensure!(i != 2, "injected");
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("rolled back 2"));
    for name in ["a", "b", "c"] {
        assert_eq!(r.read(name), "agent");
    }
    assert_eq!(r.history.storage_stats().redo, 0);
    r.apply(Selection::Task).await;
    assert_eq!(r.read("b"), "dirty");
    assert!(!r.file("a").exists());
    let batch = r.history.review(Selection::Redo).unwrap();
    assert!(
        batch
            .restore_checked(|i| {
                ensure!(i != 2, "fail redo");
                Ok(())
            })
            .await
            .is_err()
    );
    assert_eq!(r.read("b"), "dirty");
    assert!(!r.file("a").exists());
    r.apply(Selection::Redo).await;
    assert_eq!(r.read("b"), "agent");
}

#[tokio::test]
async fn compensation_will_not_overwrite_an_intervening_user_edit() {
    let r = Repo::new();
    r.write("a", "agent").await;
    r.write("b", "agent").await;
    let batch = r.history.review(Selection::Task).unwrap();
    let err = batch
        .restore_checked(|i| {
            if i == 1 {
                fs::write(r.file("a"), "late user change")?;
                bail!("simulated");
            }
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("compensation incomplete"));
    assert_eq!(r.read("a"), "late user change");
    assert!(!r.history.review(Selection::Task).unwrap().can_restore());
}

#[tokio::test]
async fn storage_is_opt_in_and_bound_to_one_project_session_and_revision() {
    let r = Repo::new();
    let home = tempfile::tempdir().unwrap();
    r.write("before", "not part of checkpoint").await;
    r.history.checkpoint("mark").unwrap();
    assert!(!home.path().join("checkpoints").exists());
    r.history.enable_storage(home.path(), "session").unwrap();
    r.history.set_storage_limit(2).unwrap();
    assert!(r.history.set_storage_limit(0).is_err());
    let id = r.write("after", "saved").await;
    let fresh = || ExecutionEnv::new(r.root.path()).change_history();
    let other = Repo::new();
    assert!(!fresh().load_storage(home.path(), "different").unwrap());
    assert!(
        !ExecutionEnv::new(other.root.path())
            .change_history()
            .load_storage(home.path(), "session")
            .unwrap()
    );
    let restored = fresh();
    assert!(restored.load_storage(home.path(), "session").unwrap());
    assert_eq!(restored.operations().len(), 1);
    assert_eq!(restored.operations()[0].id, id);
    assert_eq!(restored.storage_stats().limit, 2 * 1024 * 1024);
    let pending = restored.review(Selection::Since("mark")).unwrap();
    pending.restore().await.unwrap();
    assert_eq!(r.read("before"), "not part of checkpoint");
    assert!(!r.file("after").exists());
    assert!(r.history.disable_storage().is_err());
    restored.drop_checkpoint("mark").unwrap();
    assert!(restored.checkpoints().is_empty());
    restored.disable_storage().unwrap();
    assert!(!fresh().load_storage(home.path(), "session").unwrap());
}

#[tokio::test]
async fn quota_failure_never_reloads_an_incomplete_checkpoint_or_loses_live_undo() {
    let r = Repo::new();
    let home = tempfile::tempdir().unwrap();
    let h = &r.history;
    h.enable_storage(home.path(), "s").unwrap();
    h.set_storage_limit(1).unwrap();
    h.checkpoint("before").unwrap();
    r.write("a", "saved").await;
    r.write("b", &"x".repeat(1024 * 1024)).await;
    assert!(h.storage_stats().error.is_some());
    assert_eq!(
        h.review(Selection::Since("before")).unwrap().files().len(),
        2
    );
    let other = ExecutionEnv::new(r.root.path()).change_history();
    assert!(other.load_storage(home.path(), "s").is_err());
    assert!(other.checkpoints().is_empty());
    h.set_storage_limit(3).unwrap();
    let clean = ExecutionEnv::new(r.root.path()).change_history();
    clean.load_storage(home.path(), "s").unwrap();
    assert_eq!(
        clean
            .review(Selection::Since("before"))
            .unwrap()
            .files()
            .len(),
        2
    );
    assert!(h.storage_stats().error.is_none());
}
