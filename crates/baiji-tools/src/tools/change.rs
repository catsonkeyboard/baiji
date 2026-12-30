//! 在审批前读取白名单内的文件。授权只适用于本次展示的目标、原文和结果。
use crate::changes::Stamp;
use crate::env::{ExecutionEnv, PUBLISH, stage_write};
use baiji_agent::{FileChange, PreparedFileChange, ToolOutput};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::{fs, io::AsyncReadExt};

/// Opaque, workspace-local precondition for a versioned read. Bind identical
/// contents in different files to distinct revisions. No path is disclosed.
pub(super) fn revision(target: &Path, text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(target.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(text.as_bytes());
    format!("r1_{}", &format!("{:x}", hash.finalize())[..24])
}

pub(super) struct Snapshot {
    env: Arc<ExecutionEnv>,
    path: String,
    pub target: PathBuf,
    pub before: Option<String>,
}

fn target_for(env: &ExecutionEnv, path: &str) -> Result<PathBuf, ToolOutput> {
    env.resolve_paths(path)
        .map(|(_, target)| target)
        .map_err(|e| ToolOutput::policy_denied(format!("[Policy denied] {e}")))
}

fn io_error(e: std::io::Error) -> ToolOutput {
    ToolOutput::err(format!("[Error] File change failed: {e}"))
}

async fn read_text(path: &Path, limit: u64) -> Result<Option<String>, ToolOutput> {
    let metadata = match fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(e)),
    };
    if !metadata.is_file() || metadata.len() > limit {
        return Err(ToolOutput::err(format!(
            "[Error] Approval requires a regular UTF-8 file of at most {limit} bytes"
        )));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await
        .map_err(io_error)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(io_error)?;
    if bytes.len() as u64 > limit || bytes.contains(&0) {
        return Err(ToolOutput::err(
            "[Error] Cannot preview binary or oversized file",
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ToolOutput::err("[Error] Cannot preview non-UTF-8 file"))
}

impl Snapshot {
    pub async fn read(
        env: &Arc<ExecutionEnv>,
        args: &serde_json::Value,
    ) -> Result<Self, ToolOutput> {
        let path = args["path"]
            .as_str()
            .ok_or_else(|| ToolOutput::err("[Error] missing required argument 'path'"))?;
        let target = target_for(env, path)?;
        let before = read_text(&target, env.max_file_size).await?;
        if let Some(expected) = args.get("expected_revision") {
            let current = before.as_deref().map(|text| revision(&target, text));
            if expected.as_str() != Some(current.as_deref().unwrap_or("absent")) {
                return Err(ToolOutput::err(
                    "[Revision conflict] No change applied. Read the current file with mode=versioned, reconcile external edits and recheck dependent files before retrying.",
                ).with_issue(baiji_agent::EditIssue::Conflict));
            }
        }
        Ok(Self {
            env: env.clone(),
            path: path.to_owned(),
            target,
            before,
        })
    }

    pub fn prepare(
        self,
        after: String,
        replacements: Option<usize>,
        success: String,
    ) -> Result<Option<PreparedFileChange>, ToolOutput> {
        let Self {
            env,
            path,
            target,
            before,
        } = self;
        if after.len() as u64 > env.max_file_size || after.contains('\0') {
            return Err(ToolOutput::err(
                "[Error] Cannot preview binary or oversized output",
            ));
        }
        let preview = Arc::new(FileChange {
            path,
            before,
            after,
            replacements,
        });
        let directory = target
            .parent()
            .ok_or_else(|| ToolOutput::policy_denied("Missing parent directory"))?
            .to_owned();
        let change = preview.clone();
        let destination = target.clone();
        let apply = Box::pin(async move {
            match commit(&env, &target, change).await {
                Ok(()) => ToolOutput::ok(success),
                Err(error) => error,
            }
        });
        Ok(Some(PreparedFileChange {
            target: destination,
            preview,
            apply,
            directory,
        }))
    }
}

pub(super) async fn review_syntax(
    target: &Path,
    change: Arc<FileChange>,
) -> Result<(), ToolOutput> {
    use crate::signatures::{Lang, syntax_errors};
    let Some(lang) = Lang::detect(target) else {
        return Ok(());
    };
    let result = tokio::task::spawn_blocking(move || {
        let (count, line) = syntax_errors(&change.after, lang)?;
        let prior = if count > 0
            && let Some(before) = change.before.as_ref()
        {
            syntax_errors(before, lang)?.0
        } else {
            0
        };
        Some((count, prior, line))
    })
    .await
    .ok()
    .flatten();
    match result {
        Some((count, prior, _)) if count <= prior => Ok(()),
        Some((_, _, line)) => Err(ToolOutput::err(format!(
            "[Stage review] New syntax errors near line {line}. No write. Re-read the declaration and fix the proposed edit."
        )).with_issue(baiji_agent::EditIssue::Review)),
        None => Err(ToolOutput::err(
            "[Stage review] Could not parse the proposed change. No write.",
        ).with_issue(baiji_agent::EditIssue::Review)),
    }
}

fn conflict() -> ToolOutput {
    ToolOutput::err(
        "[Conflict] File changed during approval. Nothing written. Read it again and request a new approval.",
    ).with_issue(baiji_agent::EditIssue::Conflict)
}

pub(super) async fn recheck(
    env: &ExecutionEnv,
    target: &Path,
    change: &FileChange,
) -> Result<(), ToolOutput> {
    if target_for(env, &change.path)? != target
        || read_text(target, env.max_file_size).await? != change.before
    {
        return Err(conflict());
    }
    Ok(())
}

async fn commit(
    env: &ExecutionEnv,
    target: &Path,
    change: Arc<FileChange>,
) -> Result<(), ToolOutput> {
    if target_for(env, &change.path)? != target {
        return Err(conflict());
    }
    if change.before.is_none()
        && let Some(parent) = target.parent()
    {
        fs::create_dir_all(parent).await.map_err(io_error)?;
    }
    let tmp = stage_write(target, change.after.as_bytes())
        .await
        .map_err(io_error)?;
    // 同一进程内的审批写入不能同时通过旧内容校验。
    let _guard = PUBLISH.lock().await;
    recheck(env, target, &change).await?;
    let mut journal = env.journal.lock().unwrap();
    let stamps = if journal.active() {
        if change.before.as_deref() == Some(change.after.as_str()) {
            return Ok(());
        }
        let before = change
            .before
            .as_ref()
            .map(|_| Stamp::read(target))
            .transpose()
            .map_err(io_error)?;
        Some((before, Stamp::read(&tmp).map_err(io_error)?))
    } else {
        None
    };
    if change.before.is_some() {
        tmp.persist(target).map_err(|e| io_error(e.error))?;
    } else {
        tmp.persist_noclobber(target)
            .map_err(|e| io_error(e.error))?;
    }
    if let Some((before, after)) = stamps {
        journal.record(target, change, before, after);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{EditTool, WriteTool};
    use baiji_agent::{AgentTool, ToolStatus};
    use serde_json::json;

    #[tokio::test]
    async fn staged_syntax_checks_use_the_target_language_and_ignore_existing_defects() {
        for (name, bad, good) in [
            ("a.rs", "fn demo( {", "fn demo() {}"),
            (
                "a.py",
                "def run(x:\n    return x",
                "def run(x):\n    return x",
            ),
            ("a.ts", "function f(x: ) {", "function f(x: number) {}"),
            ("a.js", "function foo( {", "function foo(){}"),
            ("a.java", "class Demo { int a( {", "class Demo {}"),
            (
                "a.go",
                "package example\nfunc f( {",
                "package example\nfunc f() {}\n",
            ),
        ] {
            let check = |before: Option<&str>, after: &str| {
                Arc::new(FileChange {
                    path: name.to_owned(),
                    before: before.map(str::to_owned),
                    after: after.to_owned(),
                    replacements: None,
                })
            };
            assert!(
                review_syntax(Path::new(name), check(Some(good), bad))
                    .await
                    .is_err(),
                "{name}"
            );
            assert!(
                review_syntax(Path::new(name), check(Some(bad), good))
                    .await
                    .is_ok()
            );
            assert!(
                review_syntax(Path::new(name), check(Some(bad), bad))
                    .await
                    .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn guarded_changes_bind_the_full_fresh_file_and_target_even_without_a_journal() {
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(ExecutionEnv::new(dir.path()));
        let reader = crate::tools::ReadTool::new(env.clone());
        let edit = EditTool::new(env.clone());
        let write = WriteTool::new(env.clone());
        let path = dir.path().join("a");
        fs::write(&path, "one\r\ntwo\r\n").await.unwrap();
        fs::write(dir.path().join("b"), "one\r\ntwo\r\n")
            .await
            .unwrap();
        let read = json!({"mode":"versioned", "path":"./a", "limit":1});
        let first = reader.execute(read.clone()).await.unwrap();
        assert!(first.content.contains("1\tone") && !first.content.contains("two"));
        let token = |s: &str| {
            s.strip_prefix("[revision ")
                .unwrap()
                .split(']')
                .next()
                .unwrap()
                .to_owned()
        };
        let old = token(&first.content);
        let mut change =
            json!({"path":"b","old_string":"one","new_string":"new","expected_revision": old});
        assert!(edit.execute(change.clone()).await.unwrap().is_error);
        change["path"] = json!("a");
        fs::write(&path, "one\r\nTWO\r\n").await.unwrap();
        assert!(edit.prepare_file_change(&change).await.is_err());
        assert!(edit.execute(change.clone()).await.unwrap().is_error);
        assert!(
            write
                .execute(json!({"path":"a","content":"bad","expected_revision":old}))
                .await
                .unwrap()
                .is_error
        );
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "one\r\nTWO\r\n");
        let fresh = reader.execute(read).await.unwrap();
        change["expected_revision"] = json!(token(&fresh.content));
        assert!(!edit.execute(change).await.unwrap().is_error);
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "new\r\nTWO\r\n");
        let create = json!({"path":"fresh","content":"once","expected_revision":"absent"});
        assert!(!write.execute(create.clone()).await.unwrap().is_error);
        assert!(write.execute(create).await.unwrap().is_error);
        assert!(
            write
                .execute(json!({"path":"a","content":"bad","expected_revision":null}))
                .await
                .unwrap()
                .is_error
        );
    }

    #[tokio::test]
    async fn new_file_preview_neither_creates_directories_nor_overwrites_a_late_arrival() {
        let dir = tempfile::tempdir().unwrap();
        let tool = WriteTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let path = dir.path().join("new/name");
        let args = json!({"path":"new/name", "content":"proposal"});
        let request = tool.prepare_file_change(&args).await.unwrap().unwrap();
        assert_eq!(request.preview.before, None);
        assert!(!path.parent().unwrap().exists());
        drop(request);
        assert!(!path.parent().unwrap().exists());
        let request = tool.prepare_file_change(&args).await.unwrap().unwrap();
        fs::create_dir(path.parent().unwrap()).await.unwrap();
        fs::write(&path, "my text").await.unwrap();
        assert!(request.apply.await.is_error);
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "my text");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[tokio::test]
    async fn edit_preview_uses_all_occurrences_and_the_final_batch_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Api.txt");
        fs::write(&path, "Old\nOld\nA\n").await.unwrap();
        let tool = EditTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let args = json!({"path":"Api.txt","edits":[
            {"old_string":"Old","new_string":"Intermediate","replace_all":true},
            {"old_string":"Intermediate","new_string":"New","replace_all":true},
            {"old_string":"A","new_string":"B"}
        ]});
        let request = tool.prepare_file_change(&args).await.unwrap().unwrap();
        assert_eq!(request.preview.replacements, Some(5));
        assert_eq!(request.preview.before.as_deref(), Some("Old\nOld\nA\n"));
        assert_eq!(request.preview.after, "New\nNew\nB\n");
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "Old\nOld\nA\n");
        assert!(!request.apply.await.is_error);
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "New\nNew\nB\n");
        assert!(tool.prepare_file_change(&args).await.is_err());
        assert_eq!(fs::read_to_string(&path).await.unwrap(), "New\nNew\nB\n");
    }

    #[tokio::test]
    async fn intervening_edits_invalidate_both_write_and_edit() {
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(ExecutionEnv::new(dir.path()));
        let path = dir.path().join("f");
        fs::write(&path, "private-old").await.unwrap();
        let write = WriteTool::new(env.clone())
            .prepare_file_change(&json!({"path":"f","content":"proposal"}))
            .await
            .unwrap()
            .unwrap();
        let edit = EditTool::new(env)
            .prepare_file_change(&json!({"path":"f","old_string":"old","new_string":"new"}))
            .await
            .unwrap()
            .unwrap();
        assert!(!format!("{:?}", write.preview).contains("private-old"));
        fs::write(&path, "changed-old").await.unwrap();
        for request in [write, edit] {
            let output = request.apply.await;
            assert!(output.is_error && output.content.contains("Conflict"));
            assert!(!output.content.contains("changed-old"));
            assert_eq!(fs::read_to_string(&path).await.unwrap(), "changed-old");
        }
    }

    #[tokio::test]
    async fn concurrent_previews_cannot_both_replace_the_same_original() {
        let dir = tempfile::tempdir().unwrap();
        let tool = WriteTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let path = dir.path().join("f");
        fs::write(&path, "").await.unwrap();
        let a = tool
            .prepare_file_change(&json!({"path":"f","content":"A"}))
            .await
            .unwrap()
            .unwrap();
        let b = tool
            .prepare_file_change(&json!({"path":"f","content":"B"}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(a.preview.before.as_deref(), Some(""));
        let (a, b) = tokio::join!(a.apply, b.apply);
        assert_ne!(a.is_error, b.is_error);
        assert_eq!(
            fs::read_to_string(&path).await.unwrap(),
            if a.is_error { "B" } else { "A" }
        );
    }

    #[tokio::test]
    async fn preview_checks_policy_and_refuses_non_text_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = ExecutionEnv::new(dir.path());
        env.max_file_size = 8;
        let tool = WriteTool::new(Arc::new(env));
        let outside = tool
            .prepare_file_change(&json!({"path":"../outside","content":"new"}))
            .await
            .err()
            .unwrap();
        assert_eq!(outside.status, ToolStatus::DeniedByPolicy);
        for bytes in [&b"0123456789"[..], b"\xff", b"a\0b"] {
            let path = dir.path().join("bad");
            fs::write(&path, bytes).await.unwrap();
            assert!(
                tool.prepare_file_change(&json!({"path":"bad","content":"new"}))
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(path).await.unwrap(), bytes);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preview_follows_only_the_reviewed_symlink_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let tool = WriteTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let path = dir.path().join("link");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        for file in [&a, &b] {
            fs::write(file, "same").await.unwrap();
            fs::set_permissions(file, std::fs::Permissions::from_mode(0o750))
                .await
                .unwrap();
        }
        symlink(&a, &path).unwrap();
        let args = json!({"path":"link", "content":"approved"});
        let request = tool.prepare_file_change(&args).await.unwrap().unwrap();
        fs::remove_file(&path).await.unwrap();
        symlink(&b, &path).unwrap();
        assert!(request.apply.await.is_error);
        assert_eq!(fs::read_to_string(&b).await.unwrap(), "same");
        let request = tool.prepare_file_change(&args).await.unwrap().unwrap();
        assert!(!request.apply.await.is_error);
        assert!(path.is_symlink());
        assert_eq!(fs::read_to_string(&a).await.unwrap(), "same");
        assert_eq!(fs::read_to_string(&b).await.unwrap(), "approved");
        assert_eq!(b.metadata().unwrap().permissions().mode() & 0o777, 0o750);
    }
}
