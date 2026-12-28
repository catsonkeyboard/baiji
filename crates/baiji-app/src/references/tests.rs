use super::*;

#[test]
fn line_ranges_are_inclusive_exact_and_deduplicated_per_selection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("one file"), "outside\r\n你好\r\nthird\nlast").unwrap();
    fs::write(root.join("literal#L3"), "literal").unwrap();
    let refs = prepare(
        root,
        r##"@"one file"#L2-3 @"./one file"#L2-L3 @"one file"#L4. @"literal#L3""##,
    )
    .unwrap();
    assert_eq!(refs.items().len(), 3);
    assert_eq!(refs.items()[0].content, "你好\r\nthird\n");
    assert_eq!(refs.items()[0].mention(), "@\"one file\"#L2-3");
    assert_eq!(refs.items()[1].content, "last");
    assert_eq!(refs.items()[2].mention(), "@\"literal#L3\"");
    assert!(!refs.context().contains("outside"));
    assert!(refs.items().iter().all(|a| !a.truncated));
    let clipped = prepare(root, "@\"one file\"#L3-12").unwrap();
    assert!(clipped.items()[0].truncated);
    assert_eq!(clipped.items()[0].content, "third\nlast");
}

#[test]
fn selectors_fail_closed_and_read_limits_apply_after_skipping() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("file"),
        format!("{}\n{}\nlast\n", "a".repeat(18000), "测".repeat(20000)),
    )
    .unwrap();
    fs::write(
        root.join("large"),
        format!("{}\nlast", "x".repeat(4 * 1024 * 1024)),
    )
    .unwrap();
    fs::write(root.join("nul"), b"ab\0\nsafe").unwrap();
    fs::write(root.join(".env"), "secret").unwrap();
    let refs = prepare(root, "@file#L2").unwrap();
    let item = &refs.items()[0];
    assert!(item.truncated && item.content.len() <= MAX_FILE);
    assert_eq!(item.content, "测".repeat(MAX_FILE / 3));
    assert_eq!(
        prepare(root, "@file#L3").unwrap().items()[0].content,
        "last\n"
    );
    for input in [
        "@file#L",
        "@\"file\"#l3",
        "@file#L0",
        "@file#L4",
        "@file#L2-1",
        "@file#L1-2-3",
        "@file#Lx",
        "@file#L3-",
        "@file#L18446744073709551616",
        "@large#L2",
        "@nul#L2",
        "@.env#L1",
        "@.#L1",
        "@#L2",
        "@\"file\"#L0",
    ] {
        assert!(
            prepare(root, &format!("@file#L3 {input}")).is_err(),
            "{input}"
        );
    }
}

#[test]
fn subdirectory_fuzzy_matches_are_bounded_filtered_and_recent_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src/inner")).unwrap();
    fs::create_dir_all(root.join("credentials")).unwrap();
    fs::write(root.join(".gitignore"), "ignored*\n").unwrap();
    for name in [
        "src/inner/FileManager.rs",
        "src/inner/ignored-fmr.rs",
        "src/inner/fmr.key",
        "credentials/fmr.rs",
        "src/inner/说明.md",
        "src/inner/.env.fmr",
        "filemanager.rs",
    ] {
        fs::write(root.join(name), "data").unwrap();
    }
    let mut selection = Selection::default();
    let refs = selection
        .prepare(root, "@src/inner/FileManager.rs#L1")
        .unwrap();
    selection.remember(&refs);
    let matches = selection.complete(root, "@", 1).unwrap().unwrap();
    assert_eq!(matches.recent, 1);
    assert_eq!(matches.choices[0], "src/inner/FileManager.rs");
    let matches = selection.complete(root, "@fmr#L1", 4).unwrap().unwrap();
    assert_eq!(matches.suffix, "#L1");
    assert_eq!(
        matches.choices,
        ["filemanager.rs", "src/inner/FileManager.rs"]
    );
    assert_eq!(matches.span, 0..7);
    let request = "@src/说";
    assert_eq!(
        selection
            .complete(root, request, request.len())
            .unwrap()
            .unwrap()
            .choices,
        ["src/inner/说明.md"]
    );
    for i in 0..100 {
        fs::write(root.join(format!("search{i}.md")), "").unwrap();
    }
    assert_eq!(
        complete(root, "@search", 7).unwrap().unwrap().choices.len(),
        80
    );
}

#[test]
fn exclusions_cover_aliases_descendants_listings_pins_and_recent_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/note"), "one\ntwo").unwrap();
    fs::write(root.join("src2"), "unchanged").unwrap();
    let mut selection = Selection::default();
    selection.update(root, "pin", "@./src/note#L1").unwrap();
    let mut refs = selection
        .prepare(root, "@. @src/ @./src/note#L2 @src2")
        .unwrap();
    selection.remember(&refs);
    fs::write(root.join("src2"), "new bytes").unwrap();
    selection.exclude_preview(&mut refs, 1).unwrap();
    assert_eq!(refs.items().len(), 1);
    assert_eq!(refs.items()[0].content, "unchanged");
    assert!(!refs.context().contains("note"));
    assert!(selection.pins().is_empty());
    assert_eq!(selection.recent(), ["src2"]);
    assert!(selection.prepare(root, "@./src/note#L2").is_err());
    assert!(selection.update(root, "pin", "@src/note").is_err());
    assert!(
        !selection.prepare(root, "@.").unwrap().items()[0]
            .content
            .contains("src/")
    );
    assert!(
        selection
            .complete(root, "@note", 5)
            .unwrap()
            .unwrap()
            .choices
            .is_empty()
    );
    assert!(selection.complete(root, "@src/", 5).is_err());
    selection.update(root, "include", "./src").unwrap();
    assert_eq!(
        selection.prepare(root, "@src/note#L1").unwrap().items()[0].content,
        "one\n"
    );
    assert!(selection.update(root, "exclude", "@src/note#L1").is_err());
    assert!(selection.update(root, "exclude", "../invalid").is_err());
}

#[test]
fn toggling_pins_stores_only_selectors_and_revalidates_each_preview() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("my note"), "old").unwrap();
    let mut rules = Selection::default();
    rules.update(root, "pin", "@\"my note\"#L1").unwrap();
    let mut preview = rules.prepare(root, "@\"./my note\"#L1").unwrap();
    assert_eq!(preview.items().len(), 1);
    fs::write(root.join("my note"), "new").unwrap();
    assert!(preview.context().contains("old"));
    preview.remove(0);
    assert_eq!((preview.tokens(), preview.context()), (0, ""));
    assert_eq!(
        rules.prepare(root, "hello").unwrap().items()[0].content,
        "new"
    );
    fs::rename(root.join("my note"), root.join("moved")).unwrap();
    assert!(rules.prepare(root, "hello").is_err());
    rules.update(root, "unpin", "@\"my note\"#L1").unwrap();
    assert!(rules.pins().is_empty());
}
