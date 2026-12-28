use super::*;
use std::fs;
fn encoded(format: ImageFormat) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(6, 4, image::Rgb([80, 100, 200]));
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn four_formats_are_decoded_in_order_and_only_basename_persists() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("local")).unwrap();
    let mut files = vec![];
    let mut originals = vec![];
    for name in ["a.PNG", "b.jpg", "c.gif", "d.webp"] {
        let data = encoded(format(name).unwrap());
        files.push(format!("local/{name}"));
        fs::write(root.join(files.last().unwrap()), &data).unwrap();
        originals.push(baiji_ai::image::encode_base64(&data));
    }
    let mut batch = Batch::default()
        .with_files(root, &Selection::default(), &files)
        .unwrap();
    fs::write(root.join(&files[0]), "changed").unwrap();
    for (i, img) in batch.items().iter().enumerate() {
        assert_eq!(img.info.mime_type, IMAGE_TYPES[i]);
        assert_eq!((img.info.width, img.info.height), (6, 4));
        assert_eq!(img.part.data.as_ref(), originals[i]);
        assert!(img.dimensions().0 > 0);
    }
    let info = serde_json::to_string(&batch.metadata()).unwrap();
    assert!(!info.contains("local/") && !info.contains("base64"));
    batch.remove(1);
    let (prompt, parts) = batch.attach("ask".into());
    assert_eq!(prompt, "ask\n[图片：a.PNG]\n[图片：c.gif]\n[图片：d.webp]");
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].data.as_ref(), originals[0]);
}

#[test]
fn format_size_count_and_pixels_are_checked_before_upload() {
    let mut b = Batch::default();
    let data = encoded(ImageFormat::Png);
    assert_eq!(b.push("no.jpeg", &data), Err(Error::Format));
    assert_eq!(b.push("bad.png", &data[..18]), Err(Error::Decode));
    assert_eq!(b.push("secret.svg", b"<svg/>"), Err(Error::Format));
    assert_eq!(b.check(MAX_IMAGE_BYTES + 1), Err(Error::Size));
    let mut tall = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 16385)
        .write_to(&mut tall, ImageFormat::Png)
        .unwrap();
    assert!(matches!(
        b.push("oversize.png", tall.get_ref()),
        Err(Error::Dimensions | Error::Decode)
    ));
    b.push("one.png", &data).unwrap();
    b.0[0].info.bytes = MAX_IMAGE_BYTES;
    b.0.push(b.0[0].clone());
    assert_eq!(b.check(1), Err(Error::Total));
    b.0.clear();
    for _ in 0..8 {
        b.push("one.png", &data).unwrap();
    }
    assert_eq!(b.check(0), Err(Error::Count));
}

#[test]
fn paths_are_atomic_restricted_and_honor_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let data = encoded(ImageFormat::Png);
    fs::write(root.join("one.png"), &data).unwrap();
    let mut sel = Selection::default();
    let initial = Batch::default()
        .with_files(root, &sel, &["one.png".into()])
        .unwrap();
    for value in ["../outside.png", ".git/a.png", "missing.png", "~/foo.png"] {
        assert!(
            initial
                .with_files(root, &sel, &["one.png".into(), value.into()])
                .is_err()
        );
        assert_eq!(initial.items().len(), 1);
    }
    let huge = fs::File::create(root.join("huge.png")).unwrap();
    huge.set_len(MAX_IMAGE_BYTES + 1).unwrap();
    assert_eq!(
        initial.with_files(root, &sel, &["huge.png".into()]).err(),
        Some(Error::Size)
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("one.png"), root.join("link.png")).unwrap();
        assert_eq!(
            initial.with_files(root, &sel, &["link.png".into()]).err(),
            Some(Error::Path)
        );
    }
    sel.update(root, "exclude", "@one.png").unwrap();
    assert_eq!(
        initial.with_files(root, &sel, &["./one.png".into()]).err(),
        Some(Error::Path)
    );
}

#[test]
fn inline_mentions_respect_code_quotes_and_line_ranges() {
    let (text, paths) =
        references::split_images(r#"look @"assets/a b.png" @demo.JPG @src.txt"#).unwrap();
    assert_eq!(paths, ["assets/a b.png", "demo.JPG"]);
    assert!(text.contains("@src.txt") && !text.contains("assets/"));
    for value in ["a@b.png", "@@b.png", "`@b.png`", "@a.png#L2", "@git:diff"] {
        assert!(references::split_images(value).is_none());
    }
}

#[test]
fn temporary_model_restores_provider_and_limits_when_scope_is_dropped() {
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let cfg = baiji_ai::ProviderConfig::new(
        baiji_ai::Protocol::OpenAIChat,
        "https://example.invalid",
        "dummy",
        "text",
    );
    let original = baiji_ai::build_provider(cfg.clone()).unwrap();
    let runtime = Arc::new(baiji_agent::AgentRuntime::new(original.clone()));
    let mut harness = baiji_harness::AgentHarness::new(runtime.clone(), dir.path()).unwrap();
    let mut limits = baiji_ai::model_limits("text", None);
    limits.max_output_tokens = Some(333);
    limits.context_length = 92_000;
    harness.apply_model(original.clone(), cfg.clone(), limits);
    let budget = runtime.context_budget();
    let mut cfg = cfg;
    cfg.model = "vision".into();
    limits.context_length = 40_000;
    limits.max_output_tokens = Some(66);
    {
        let _temporary =
            harness.temporary_model(baiji_ai::build_provider(cfg.clone()).unwrap(), cfg, limits);
        assert_eq!(runtime.provider().model(), "vision");
        assert_eq!(runtime.max_tokens(), 66);
        assert_ne!(runtime.context_budget(), budget);
    }
    assert!(Arc::ptr_eq(&runtime.provider(), &original));
    assert_eq!(runtime.max_tokens(), 333);
    assert_eq!(runtime.context_budget(), budget);
}
