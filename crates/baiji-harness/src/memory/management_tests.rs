use super::*;
use baiji_agent::AgentTool;
use serde_json::json;
use std::{fs, sync::Arc};

fn fixture() -> (tempfile::TempDir, Arc<MemoryStore>, Book) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::open(dir.path().join("mem")));
    let book = Book::open(store.clone(), "local".into()).unwrap();
    (dir, store, book)
}

fn note(text: &str) -> Edit {
    Edit {
        fact: text.into(),
        kind: MemoryKind::Decision,
        expiry: Expiry::Keep,
        local_only: false,
        pinned: false,
    }
}
fn add(book: &mut Book, text: &str) -> String {
    let preview = book.edit(None, note(text)).unwrap();
    book.apply(&preview).unwrap();
    book.entries().last().unwrap().id.clone()
}

#[test]
fn old_files_gain_stable_ids_on_confirm_only_and_edits_are_exact() {
    let (_dir, store, mut book) = fixture();
    let first = r#"{"fact":"cargo test","kind":"fact","learned_at":"2024-01-01T00:00:00Z","source":"agent"}"#;
    let second = r#"{"fact":"cargo test -q","kind":"gotcha","learned_at":"2024-01-02T00:00:00Z","source":"agent"}"#;
    let path = store.file("local");
    let raw = format!("{first}\n{second}\n");
    fs::write(&path, &raw).unwrap();
    book.refresh().unwrap();
    let id = book.entries()[0].id.clone();
    let plan = book
        .edit(
            Some(&id[..10]),
            Edit {
                expiry: Expiry::Days(7),
                pinned: true,
                ..note("rust test")
            },
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    assert_eq!(book.apply(&plan), Ok(1));
    let changed = book.entry(&id).unwrap();
    assert_eq!(changed.learned_at, "2024-01-01T00:00:00Z");
    assert!(changed.updated_at.is_some() && changed.valid_until.is_some() && changed.pinned);
    assert_eq!(
        book.find("RUST", Some(MemoryKind::Decision), Filter::Pinned)
            .len(),
        1
    );
    assert_eq!(
        book.find("RUST", Some(MemoryKind::Fact), Filter::Active)
            .len(),
        0
    );
    let mut reopened = Book::open(store.clone(), "local".into()).unwrap();
    assert_eq!(reopened.entry(&id).unwrap().fact, "rust test");
    let delete = reopened.action(&id, Operation::Delete).unwrap();
    reopened.apply(&delete).unwrap();
    assert_eq!(reopened.entries()[0].fact, "cargo test -q");
    assert!(store.active("unrelated").is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn stale_book_busy_lock_and_changed_project_cannot_publish() {
    let (_dir, store, mut a) = fixture();
    let id = add(&mut a, "first");
    let stale = a.action(&id, Operation::Delete).unwrap();
    let mut b = Book::open(store.clone(), "local".into()).unwrap();
    let edit = b.action(&id, Operation::Pin).unwrap();
    let lock = store.writer("local", None).unwrap();
    assert_eq!(b.apply(&edit), Err(Error::Busy));
    drop(lock);
    b.apply(&edit).unwrap();
    let before = fs::read(store.file("local")).unwrap();
    assert_eq!(a.apply(&stale), Err(Error::Changed));
    assert_eq!(
        a.export(
            &a.preview_export().unwrap(),
            &store.dir.join("out.json"),
            false
        ),
        Err(Error::Changed)
    );
    assert!(!store.dir.join("out.json").exists());
    a.refresh().unwrap();
    assert!(a.entry(&id).unwrap().pinned);
    assert_eq!(a.apply(&stale), Err(Error::Changed));
    let mut third = Book::open(store.clone(), "other".into()).unwrap();
    assert_eq!(third.apply(&edit), Err(Error::Changed));
    assert_eq!(fs::read(store.file("local")).unwrap(), before);
}

#[tokio::test]
async fn local_only_and_pins_are_enforced_in_prompt_tool_and_exports() {
    let (dir, store, mut book) = fixture();
    let id = add(&mut book, "hidden-note");
    book.apply(&book.action(&id, Operation::Privacy).unwrap())
        .unwrap();
    let pinned = add(&mut book, "pinned-note");
    book.apply(&book.action(&pinned, Operation::Pin).unwrap())
        .unwrap();
    store
        .add("local", "agent-note", MemoryKind::Fact, None, "agent")
        .unwrap();
    book.refresh().unwrap();
    let tool = MemoryTool::new(store.clone(), "local");
    let shared = tool
        .execute(json!({"action":"list","query":"NOTE","kind":"decision"}))
        .await
        .unwrap();
    assert!(
        shared.content.contains("pinned-note")
            && !shared.content.contains("hidden-note")
            && !shared.content.contains("agent-note")
    );
    for fact in ["hidden-note", "pinned-note"] {
        let add = tool
            .execute(json!({"action":"add","kind":"decision","fact":fact}))
            .await
            .unwrap();
        assert!(add.is_error && !add.content.contains(fact));
    }
    let out = tool
        .execute(json!({"action":"forget","pattern":"-note"}))
        .await
        .unwrap();
    assert!(out.content.contains("Forgot 1"));
    book.refresh().unwrap();
    assert_eq!(book.entries().len(), 2);
    let prompt = memory_section(book.entries()).unwrap();
    assert!(prompt.contains("pinned-note") && !prompt.contains("hidden-note"));
    assert!(!format!("{:?}", book.entries()).contains("hidden-note"));
    let transfer = book.preview_export().unwrap();
    assert_eq!(transfer.skipped(), 1);
    for lines in [true, false] {
        let dest = dir.path().join(if lines { "m.jsonl" } else { "m.json" });
        assert_eq!(book.export(&transfer, &dest, lines), Ok(1));
        assert_eq!(book.export(&transfer, &dest, lines), Err(Error::Exists));
        let data = fs::read_to_string(&dest).unwrap();
        assert!(!data.contains("hidden-note"));
        let mut imported = Book::open(store.clone(), format!("other-{lines}")).unwrap();
        let review = imported.preview_import(data.as_bytes(), lines).unwrap();
        imported.apply(&review).unwrap();
        assert!(imported.entry(&pinned).unwrap().pinned);
        assert_eq!(
            imported.preview_import(data.as_bytes(), lines).err(),
            Some(Error::Empty)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

#[test]
fn expiry_is_reversible_pin_never_bypasses_expiration_and_purge_is_explicit() {
    let (_dir, store, mut book) = fixture();
    for fact in ["keep", "expired", "renew"] {
        store
            .add("local", fact, MemoryKind::Fact, Some(0), "agent")
            .unwrap();
    }
    book.refresh().unwrap();
    assert!(store.active("local").is_empty());
    let first = book.entries()[0].id.clone();
    let last = book.entries()[2].id.clone();
    book.apply(&book.action(&first, Operation::Pin).unwrap())
        .unwrap();
    assert_eq!(book.find("", None, Filter::Expired).len(), 3);
    assert!(memory_section(book.entries()).is_none());
    book.apply(
        &book
            .edit(
                Some(&last),
                Edit {
                    expiry: Expiry::parse("never").unwrap(),
                    ..note("renew")
                },
            )
            .unwrap(),
    )
    .unwrap();
    let purge = book.purge().unwrap();
    assert_eq!(purge.changes().len(), 1);
    assert_eq!(book.apply(&purge), Ok(1));
    assert!(book.entry(&first).unwrap().expired());
    assert_eq!(store.active("local")[0].fact, "renew");
    for invalid in [
        "-2",
        "0",
        "3.5",
        "99999999",
        "1990-01-01T00:00:00Z",
        "not a date",
    ] {
        assert_eq!(Expiry::parse(invalid).err(), Some(Error::Expiry));
    }
    assert!(Expiry::parse("2999-01-01T08:00:00+08:00").is_ok());
}

#[test]
fn merge_and_conflict_choices_never_silently_remove_protection() {
    let (_dir, store, mut book) = fixture();
    let id = add(&mut book, "cargo   build");
    for op in [Operation::Privacy, Operation::Pin] {
        book.apply(&book.action(&id, op).unwrap()).unwrap();
    }
    let mut edit = book
        .edit(
            None,
            Edit {
                kind: MemoryKind::Gotcha,
                expiry: Expiry::Days(2),
                ..note("cargo build")
            },
        )
        .unwrap();
    assert_eq!(book.apply(&edit), Err(Error::Unresolved));
    assert_eq!(edit.choose(0, Choice::Both), Err(Error::Ambiguous));
    edit.choose(0, Choice::Merge).unwrap();
    assert_eq!(book.apply(&edit), Ok(1));
    let merged = book.entry(&id).unwrap();
    assert!(merged.pinned && merged.local_only && merged.valid_until.is_some());
    assert_eq!(merged.kind, MemoryKind::Decision);
    let payload = json!([{"id":id,"kind":"fact","fact":"use make"}]).to_string();
    let mut conflict = book.preview_import(payload.as_bytes(), false).unwrap();
    conflict.choose(0, Choice::Keep).unwrap();
    assert_eq!(book.apply(&conflict), Ok(0));
    conflict.choose(0, Choice::Both).unwrap();
    assert_eq!(book.apply(&conflict), Ok(1));
    assert_eq!(book.entries().len(), 2);
    assert!(store.active("local").is_empty());
    let new = json!([{"id":id,"kind":"fact","fact":"use ninja"}]).to_string();
    let mut review = book.preview_import(new.as_bytes(), false).unwrap();
    review.choose(0, Choice::Replace).unwrap();
    book.apply(&review).unwrap();
    let updated = book.entry(&id).unwrap();
    assert_eq!(updated.fact, "use ninja");
    assert!(updated.pinned && updated.local_only);
}

#[test]
fn legacy_duplicate_merge_and_malformed_transfers_are_atomic() {
    let (_dir, store, mut book) = fixture();
    let a = json!({"fact":"use pnpm","kind":"fact","source":"agent","learned_at":"2025-01-01T00:00:00Z","pinned":true});
    let b = json!({"fact":"use   pnpm","kind":"gotcha","source":"agent","learned_at":"2026-01-01T00:00:00Z","local_only":true});
    fs::write(store.file("local"), format!("{a}\n{b}\n")).unwrap();
    book.refresh().unwrap();
    let preview = book.merge_duplicates().unwrap();
    assert_eq!(book.entries().len(), 2);
    book.apply(&preview).unwrap();
    assert_eq!(book.entries().len(), 1);
    assert!(book.entries()[0].local_only && book.entries()[0].pinned);
    let before = fs::read(store.file("local")).unwrap();
    for bad in [
        r#"{"version":2,"entries":[]}"#,
        r#"[{"fact":"ok","kind":"fact"},{"fact":"missing"}]"#,
        r#"[{"fact":"bad","kind":"fact","valid_until":"broken"}]"#,
        r#"[{"fact":"bad","kind":"fact","local_onyl":true}]"#,
        r#"[{"fact":"bad","kind":"fact","id":"../bad"}]"#,
        r#"[{"fact":"bad\u001b","kind":"fact"}]"#,
    ] {
        assert_eq!(
            book.preview_import(bad.as_bytes(), false).err(),
            Some(Error::Format)
        );
    }
    assert_eq!(
        book.preview_import(&vec![b'x'; MAX_FILE_BYTES as usize + 1], false)
            .err(),
        Some(Error::Limit)
    );
    assert_eq!(fs::read(store.file("local")).unwrap(), before);
}

#[test]
fn prompt_prefers_pins_then_recent_and_capacity_does_not_evict_protected_entries() {
    let (_dir, store, mut book) = fixture();
    let rows: Vec<_> = (0..MAX_ENTRIES)
        .map(|i| {
            json!({"kind":"fact","fact":format!("note-{i:03}"),
        "learned_at":format!("20{:02}-01-01T00:00:00Z",i%99),"pinned":i==0})
        })
        .collect();
    let data = serde_json::to_vec(&rows).unwrap();
    book.apply(&book.preview_import(&data, false).unwrap())
        .unwrap();
    let prompt = memory_section(book.entries()).unwrap();
    assert_eq!(prompt.matches("note-").count(), MAX_PROMPT_ENTRIES);
    assert!(prompt.find("note-000").unwrap() < prompt.find("note-098").unwrap());
    assert!(!prompt.contains("note-001"));
    assert!(
        store
            .add("local", "agent addition", MemoryKind::Fact, None, "agent")
            .is_err()
    );
    let review = book.edit(None, note("over capacity")).unwrap();
    assert_eq!(book.apply(&review), Err(Error::Full));
    assert_eq!(store.active("local").len(), 200);
}

#[test]
fn same_import_text_cannot_hide_a_conflicting_identity() {
    let (_dir, store, mut book) = fixture();
    let id = add(&mut book, "old content");
    let data = json!([
        {"fact":"revised","kind":"decision"},
        {"fact":"revised","kind":"decision","id":id}
    ]);
    let before = fs::read(store.file("local")).unwrap();
    assert_eq!(
        book.preview_import(&serde_json::to_vec(&data).unwrap(), false)
            .err(),
        Some(Error::Ambiguous)
    );
    assert_eq!(fs::read(store.file("local")).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn completed_review_releases_the_lock_even_if_a_descriptor_was_duplicated() {
    let (_dir, _, mut book) = fixture();
    add(&mut book, "example");
    let review = book.preview_export().unwrap();
    let writer = book.guard(&review).unwrap();
    let _inherited = writer._lock.try_clone().unwrap();
    assert!(matches!(book.guard(&review), Err(Error::Busy)));
    drop(writer);
    assert!(book.guard(&review).is_ok());
}
