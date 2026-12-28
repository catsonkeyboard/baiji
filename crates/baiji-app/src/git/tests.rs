use super::*;
use crate::references::{Selection, prepare};
use std::{fs, process::Command};

struct Repo(tempfile::TempDir);
impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "Fixture"]);
        repo.git(&["config", "user.email", "fixture@example.invalid"]);
        repo
    }
    fn git(&self, args: &[&str]) {
        let result = Command::new("git")
            .current_dir(self.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn write(&self, path: &str, body: &str) {
        let p = self.path().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
    fn commit(&self, title: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "-m", title]);
    }
    fn open(&self) -> Repository {
        Repository::open(self.path()).unwrap()
    }
}

#[test]
fn stages_and_worktree_are_independent_even_on_an_unborn_branch() {
    let r = Repo::new();
    let repo = r.open();
    let status = repo.status().unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert!(status.head.is_none());
    assert!(matches!(repo.history(None), Err(Error::NoCommit)));
    assert!(prepare(r.path(), "@git:last").is_err());
    r.write("a b", "first\n");
    r.git(&["add", "a b"]);
    r.write("a b", "second\n");
    let refs = prepare(r.path(), "@git:staged @git:diff @git:staged").unwrap();
    assert_eq!(refs.items().len(), 2);
    assert!(refs.items()[0].content.contains("+first"));
    assert!(!refs.items()[0].content.contains("second"));
    assert!(refs.items()[1].content.contains("+second"));
    r.write("another file", "not tracked");
    let status = repo.status().unwrap();
    assert_eq!(status.changes.len(), 2);
    assert!(status.changes[0].staged() && status.changes[0].unstaged());
    assert!(status.changes[1].untracked());
    r.write("a b", "third");
    assert!(!refs.context().contains("third"));
}

#[test]
fn literal_paths_history_blame_and_root_commit_patch_are_scoped() {
    let r = Repo::new();
    r.write("子 目录/-n.txt", "first\nsecond\n");
    r.write("parent", "OUTSIDE");
    r.commit("root change");
    let inner = r.path().join("子 目录");
    let repo = Repository::open(&inner).unwrap();
    let id = repo.status().unwrap().head.unwrap();
    let patch = repo.show(&id[..10]).unwrap().content;
    assert!(
        patch.contains("+second") && !patch.contains("OUTSIDE"),
        "{patch}"
    );
    assert!(
        repo.history(Some("-n.txt"))
            .unwrap()
            .content
            .contains("root change")
    );
    let blame = repo
        .blame("-n.txt", Some(LineRange { start: 2, end: 2 }))
        .unwrap();
    assert!(!blame.content.contains("first") && blame.content.contains("second"));
    r.write("子 目录/-n.txt", "third\n");
    r.write("parent", "OTHER");
    let refs = prepare(&inner, "@git:diff @git:last").unwrap();
    assert!(
        refs.context().contains("+third")
            && !refs.context().contains("OUTSIDE")
            && !refs.context().contains("OTHER")
    );
    assert_eq!(repo.status().unwrap().changes[0].path, Path::new("-n.txt"));
    for path in ["../parent", "/etc/passwd", ".git/config", ".env"] {
        assert!(repo.blame(path, None).is_err());
        assert!(repo.patch(PatchKind::Diff, Some(path)).is_err());
    }
    assert!(repo.show("--all").is_err());
    assert_eq!(
        repo.branch_plan(BranchAction::Create, "other").unwrap_err(),
        Error::RootOnly
    );
}

#[test]
fn protected_and_excluded_entries_never_leak_into_git_references() {
    let r = Repo::new();
    r.write("open", "ordinary\n");
    r.write("private/a", "hidden\n");
    r.write(".env.local", "credential\n");
    r.write("credentials.json", "private-json\n");
    r.commit("base");
    for (name, s) in [
        ("open", "visible"),
        ("private/a", "hidden-new"),
        (".env.local", "secret"),
        ("credentials.json", "json-secret"),
    ] {
        r.write(name, s);
    }
    let mut selection = Selection::default();
    selection.update(r.path(), "exclude", "private").unwrap();
    let refs = selection.prepare(r.path(), "@git:diff @git:last").unwrap();
    assert_eq!(refs.items()[0].omitted, 3);
    assert!(refs.context().contains("visible"));
    for s in [
        "private-json",
        "secret",
        "credential",
        "hidden",
        ".env.local",
    ] {
        assert!(!refs.context().contains(s), "{s}");
    }
    selection.update(r.path(), "pin", "@git:diff").unwrap();
    selection.remember(&refs);
    assert!(selection.recent().is_empty());
    let mut preview = selection.prepare(r.path(), "@open").unwrap();
    selection.exclude_preview(&mut preview, 0).unwrap();
    assert!(preview.items().is_empty());
    assert!(selection.prepare(r.path(), "message").is_err());
    for s in ["@git:unknown", "@git:diff#L1", "@git:staged"] {
        assert!(prepare(r.path(), s).is_err());
    }
    let choices = crate::references::complete(r.path(), "@git:s", 6)
        .unwrap()
        .unwrap();
    assert_eq!(choices.choices, ["git:staged"]);
}

#[test]
fn branch_plans_revalidate_dirty_state_target_and_head_before_apply() {
    let r = Repo::new();
    r.write("a", "a");
    r.commit("starting point");
    let repo = r.open();
    let plan = repo
        .branch_plan(BranchAction::Create, "feature/one")
        .unwrap();
    assert_eq!(repo.branches().unwrap().len(), 1);
    assert_eq!(plan.apply().unwrap().branch.as_deref(), Some("main"));
    for name in [
        "-",
        "@{-1}",
        "foo..bar",
        "--orphan",
        "HEAD",
        "refs/heads/other",
        "feature/one",
    ] {
        assert!(
            repo.branch_plan(BranchAction::Create, name).is_err(),
            "{name}"
        );
    }
    let pending = repo
        .branch_plan(BranchAction::Switch, "feature/one")
        .unwrap();
    r.write("later", "untracked");
    assert_eq!(pending.apply().unwrap_err(), Error::Dirty);
    r.git(&["add", "later"]);
    assert_eq!(
        repo.branch_plan(BranchAction::Switch, "feature/one")
            .unwrap_err(),
        Error::Dirty
    );
    r.commit("more work");
    let pending = repo
        .branch_plan(BranchAction::Switch, "feature/one")
        .unwrap();
    r.git(&["branch", "-f", "feature/one", "HEAD"]);
    assert_eq!(pending.apply().unwrap_err(), Error::Stale);
    let branch = repo
        .branch_plan(BranchAction::Switch, "feature/one")
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(branch.branch.as_deref(), Some("feature/one"));
}

#[cfg(unix)]
#[test]
fn worktrees_renames_symlinks_and_external_filter_guards() {
    let r = Repo::new();
    r.write("original", "content\n");
    r.commit("file");
    let other = tempfile::tempdir().unwrap();
    r.git(&[
        "worktree",
        "add",
        "--detach",
        other.path().to_str().unwrap(),
    ]);
    let detached = Repository::open(other.path()).unwrap().status().unwrap();
    assert!(detached.branch.is_none() && detached.head.is_some());
    r.git(&["mv", "original", "new\nname"]);
    let status = r.open().status().unwrap();
    assert_eq!(status.changes.len(), 1);
    assert_eq!(
        status.changes[0].original.as_deref(),
        Some(Path::new("original"))
    );
    std::os::unix::fs::symlink("/tmp/never-include", r.path().join("linked")).unwrap();
    r.git(&["add", "linked"]);
    let refs = prepare(r.path(), "@git:staged").unwrap();
    assert!(!refs.context().contains("never-include"));
    assert!(!refs.context().contains("new\\nname"));
    r.git(&["config", "filter.local.clean", "unavailable"]);
    assert!(matches!(
        Repository::open(r.path()),
        Err(Error::UnsafeConfig)
    ));
}

#[test]
fn oversized_patches_truncate_on_utf8_boundaries_and_never_send_empty_results() {
    let r = Repo::new();
    r.write("file", "old");
    r.commit("base");
    assert!(prepare(r.path(), "@git:diff").is_err());
    r.write("file", &"界".repeat(30000));
    let refs = prepare(r.path(), "@git:diff").unwrap();
    assert!(refs.items()[0].truncated);
    assert!(refs.items()[0].content.len() <= 16 * 1024);
    assert!(refs.items()[0].content.contains("界界"));
    let empty = tempfile::tempdir().unwrap();
    assert!(prepare(empty.path(), "@git:diff").is_err());
}

#[test]
fn ignored_files_are_not_overwritten_and_in_progress_operations_block_switches() {
    let r = Repo::new();
    r.write(".gitignore", "local.txt\n");
    r.commit("ignore local");
    r.git(&["branch", "clean"]);
    r.write("local.txt", "tracked");
    r.git(&["add", "-f", "local.txt"]);
    r.commit("add file");
    r.git(&["switch", "clean"]);
    r.write("local.txt", "private local work");
    let repo = r.open();
    let plan = repo.branch_plan(BranchAction::Switch, "main").unwrap();
    assert!(plan.apply().is_err());
    assert_eq!(
        fs::read_to_string(r.path().join("local.txt")).unwrap(),
        "private local work"
    );
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("clean"));
    r.write(".git/CHERRY_PICK_HEAD", "operation in progress\n");
    assert_eq!(
        repo.branch_plan(BranchAction::Create, "another")
            .unwrap_err(),
        Error::Operation
    );
}

#[cfg(unix)]
#[test]
fn local_inspection_ignores_external_diff_and_filter_drivers_and_switch_skips_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new();
    r.write("file", "base\n");
    r.write(".gitattributes", "file diff=inspect\n");
    r.commit("initial");
    r.git(&["branch", "other"]);
    r.git(&["config", "diff.inspect.textconv", "printf unsafe"]);
    r.git(&["config", "diff.external", "missing-unsafe-driver"]);
    r.write("file", "changed\n");
    let repo = r.open();
    let diff = repo.patch(PatchKind::Diff, None).unwrap().content;
    assert!(diff.contains("+changed") && !diff.contains("unsafe"));
    assert!(
        repo.blame("file", None)
            .unwrap()
            .content
            .contains("changed")
    );
    r.commit("changes");
    r.write(
        ".git/hooks/post-checkout",
        "#!/bin/sh\nprintf ran > unexpected\n",
    );
    fs::set_permissions(
        r.path().join(".git/hooks/post-checkout"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    repo.branch_plan(BranchAction::Switch, "other")
        .unwrap()
        .apply()
        .unwrap();
    assert!(!r.path().join("unexpected").exists());
}

#[cfg(unix)]
#[test]
fn literal_git_filename_stays_a_file_through_selection_and_pinning() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("git:diff"), "literal contents").unwrap();
    let choice = crate::references::complete(root.path(), "@", 1)
        .unwrap()
        .unwrap();
    assert_eq!(choice.choices, ["./git:diff"]);
    let input = crate::references::mention(&choice.choices[0]);
    let mut selection = Selection::default();
    selection.update(root.path(), "pin", &input).unwrap();
    let refs = selection.prepare(root.path(), "read").unwrap();
    assert_eq!(refs.items()[0].content, "literal contents");
}

fn draft(s: &advice::Snapshot, n: usize) -> advice::Draft {
    let input = serde_json::json!({"groups":[{"files":[n],"type":"fix","scope":"parser",
        "zh":"处理空输入","en":"handle empty input","body_en":"Avoid a parse error.","body_zh":"避免解析失败。"}]});
    let advice::Answer::Drafts(mut groups) = s
        .parse(&[n].into_iter().collect(), &input.to_string())
        .unwrap()
    else {
        panic!()
    };
    groups.remove(0)
}

#[test]
fn review_targets_do_not_mix_the_index_and_working_tree() {
    use advice::Mode;
    let r = Repo::new();
    r.write("file", "original\n");
    r.commit("base");
    r.write("file", "staged\n");
    r.git(&["add", "file"]);
    r.write("file", "working\n");
    let repo = r.open();
    let source = repo.status().unwrap().head.unwrap();
    for (mode, contains, absent) in [
        (Mode::Working, "+working", "staged"),
        (Mode::Unstaged, "-staged", "original"),
        (Mode::Staged, "+staged", "working"),
        (Mode::Revision(source[..10].into()), "+original", "staged"),
    ] {
        let s = repo.advice(mode, &[]).unwrap();
        let patch = s.files()[0].patch();
        assert!(
            patch.contains(contains) && !patch.contains(absent),
            "{patch}"
        );
        assert!(!s.can_commit());
    }
    assert!(matches!(
        repo.advice(Mode::Staged, &["file".into()]),
        Err(Error::NoChanges)
    ));
    assert!(matches!(
        repo.advice(Mode::Working, &["git:staged".into()]),
        Err(Error::InvalidPath)
    ));
    assert!(matches!(
        repo.advice(Mode::Revision("--all".into()), &[]),
        Err(Error::InvalidRevision)
    ));
}

#[test]
fn commits_only_selected_index_blobs_and_keeps_every_other_byte() {
    let r = Repo::new();
    r.write("a note", "initial");
    r.write("b", "old");
    r.commit("base");
    r.write("a note", "approved");
    r.write("b", "unrelated");
    r.write(".env.local", "protected");
    r.git(&["add", "--all"]);
    r.write("a note", "unstaged");
    r.write("untracked", "user");
    let repo = r.open();
    let snapshot = repo
        .advice(advice::Mode::Commit { split: true }, &[])
        .unwrap();
    assert_eq!(snapshot.files().len(), 2);
    assert_eq!(snapshot.omitted(), 1);
    assert!(snapshot.can_commit());
    let idx = repo.index_digest().unwrap();
    let before = repo.status().unwrap();
    let plan = snapshot.commit_plan(&draft(&snapshot, 1), true).unwrap();
    assert_eq!(before, repo.status().unwrap());
    assert_eq!(plan.message(), "fix(parser): 处理空输入\n\n避免解析失败。");
    let id = plan.apply().unwrap();
    assert_eq!(repo.status().unwrap().head, Some(id));
    assert_eq!(idx, repo.index_digest().unwrap());
    assert_eq!(
        text(r.path(), &["show", "HEAD:a note"]).unwrap(),
        "approved"
    );
    assert_eq!(text(r.path(), &["show", "HEAD:b"]).unwrap(), "old");
    assert_eq!(
        fs::read_to_string(r.path().join("a note")).unwrap(),
        "unstaged"
    );
    assert_eq!(
        fs::read_to_string(r.path().join("untracked")).unwrap(),
        "user"
    );
    assert_eq!(
        text(r.path(), &["ls-tree", "--name-only", "HEAD"]).unwrap(),
        "a note\nb"
    );
    assert!(
        repo.history(None)
            .unwrap()
            .content
            .contains("fix(parser): 处理空输入")
    );
    assert!(snapshot.commit_plan(&draft(&snapshot, 2), false).is_err());
}

#[test]
fn stale_index_or_branch_and_non_staged_drafts_block_commit() {
    let r = Repo::new();
    let repo = r.open();
    r.write("a", "new");
    r.git(&["add", "a"]);
    let s = repo
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    let plan = s.commit_plan(&draft(&s, 1), false).unwrap();
    r.write("b", "new");
    r.git(&["add", "b"]);
    assert!(matches!(plan.apply(), Err(Error::Stale)));
    assert!(repo.status().unwrap().head.is_none());
    let fresh = repo
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    fresh
        .commit_plan(&draft(&fresh, 1), false)
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(
        text(r.path(), &["ls-tree", "--name-only", "HEAD"]).unwrap(),
        "a"
    );
    let s = repo
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    let plan = s.commit_plan(&draft(&s, 1), false).unwrap();
    r.git(&["switch", "-c", "different"]);
    assert!(matches!(plan.apply(), Err(Error::Stale)));
    r.commit("b");
    r.write("a", "unstaged");
    let s = repo
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    assert!(!s.can_commit());
    assert!(s.commit_plan(&draft(&s, 1), false).is_err());
}

#[test]
fn review_and_group_results_must_cite_exact_selected_ids_and_lines() {
    use advice::{Answer, Mode};
    let r = Repo::new();
    r.write("a", "unchanged\nold\n");
    r.commit("base");
    r.write("a", "unchanged\nnew\n");
    r.write("b", "other");
    r.git(&["add", "--all"]);
    let repo = r.open();
    let s = repo.advice(Mode::Working, &[]).unwrap();
    let selected = [1].into_iter().collect();
    let mut issue = serde_json::json!({"file":1,"anchor":"N2","severity":"high","category":"bug","title":"bad input","impact":"panic","fix":"guard"});
    for (id, anchor, ok) in [
        (1, "N2", true),
        (1, "O2", true),
        (1, "N1", false),
        (1, "N999", false),
        (2, "N1", false),
    ] {
        issue["file"] = id.into();
        issue["anchor"] = anchor.into();
        assert_eq!(
            matches!(
                s.parse(
                    &selected,
                    &serde_json::json!({"findings":[issue]}).to_string()
                ),
                Ok(Answer::Review(_))
            ),
            ok
        );
    }
    let s = repo.advice(Mode::Commit { split: true }, &[]).unwrap();
    let group = serde_json::json!({"files":[1],"type":"fix","scope":"parser","zh":"处理输入","en":"parse input","body_en":"why","body_zh":"原因"});
    let mut second = group.clone();
    second["files"] = serde_json::json!([2]);
    for (groups, ok) in [
        (vec![], false),
        (vec![group.clone()], false),
        (vec![group.clone(), group.clone()], false),
        (vec![group, second], true),
    ] {
        assert_eq!(
            s.parse(&s.all(), &serde_json::json!({"groups":groups}).to_string())
                .is_ok(),
            ok
        );
    }
}

#[test]
fn local_publication_refuses_hook_policy_and_handles_deleted_or_renamed_paths() {
    let r = Repo::new();
    r.write("old", "remove");
    r.commit("base");
    r.git(&["mv", "old", "new"]);
    let repo = r.open();
    let s = repo
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    let json = serde_json::json!({"groups":[{"type":"refactor","scope":"docs","files":[1,2],"en":"rename guide","zh":"调整指南名称","body_en":"Clarify the purpose","body_zh":"明确用途"}]});
    let advice::Answer::Drafts(groups) = s.parse(&s.all(), &json.to_string()).unwrap() else {
        panic!()
    };
    let plan = s.commit_plan(&groups[0], false).unwrap();
    r.git(&["config", "core.hooksPath", "local-hooks"]);
    assert!(matches!(plan.apply(), Err(Error::CommitPolicy)));
    r.git(&["config", "--unset", "core.hooksPath"]);
    let plan = s.commit_plan(&groups[0], false).unwrap();
    plan.apply().unwrap();
    assert!(repo.status().unwrap().changes.is_empty());
    assert_eq!(
        text(r.path(), &["ls-tree", "--name-only", "HEAD"]).unwrap(),
        "new"
    );
}

#[test]
fn truncated_advice_never_offers_a_commit_and_binary_content_is_not_approved() {
    let r = Repo::new();
    r.write("huge", &"x".repeat(52000));
    r.git(&["add", "huge"]);
    let s = r
        .open()
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    assert!(s.truncated() && !s.can_commit());
    assert!(s.commit_plan(&draft(&s, 1), true).is_err());
    r.write("huge", "foo\0bar");
    r.git(&["add", "huge"]);
    let b = r
        .open()
        .advice(advice::Mode::Commit { split: false }, &[])
        .unwrap();
    assert!(b.commit_plan(&draft(&b, 1), false).is_err());
}
