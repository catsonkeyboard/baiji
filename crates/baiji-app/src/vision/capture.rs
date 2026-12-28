//! Called only by a local user action. Never start a shell or silently
//! capture an entire screen if interactive region selection is unavailable.
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Clipboard,
    Region,
}

#[cfg(target_os = "macos")]
const CLIPBOARD: &str = r#"
ObjC.import('AppKit');
function copyImage(board) {
let png = board.dataForType($.NSPasteboardTypePNG);
if (png.isNil()) {
    const tiff = board.dataForType($.NSPasteboardTypeTIFF);
    if (tiff.isNil() || tiff.length > 134217728) throw Error('No image');
    const bitmap = $.NSBitmapImageRep.imageRepWithData(tiff);
    if (bitmap.isNil() || bitmap.pixelsWide * bitmap.pixelsHigh > 24000000) throw Error('No bitmap');
    png = bitmap.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
}
if (png.isNil()) throw Error('Conversion failed');
$.NSFileHandle.fileHandleWithStandardOutput.writeData(png);
}
"#;

#[cfg(target_os = "macos")]
fn command(source: Source, path: &Path) -> Result<Command> {
    let mut cmd = match source {
        Source::Clipboard => Command::new("/usr/bin/osascript"),
        Source::Region => Command::new("/usr/sbin/screencapture"),
    };
    match source {
        Source::Clipboard => {
            cmd.args(["-l", "JavaScript", "-e"]).arg(format!(
                "{CLIPBOARD}\ncopyImage($.NSPasteboard.generalPasteboard);"
            ));
        }
        Source::Region => {
            cmd.args(["-i", "-x", "-t", "png"]).arg(path);
        }
    }
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn command(source: Source, path: &Path) -> Result<Command> {
    let (exe, args): (&str, &[&str]) = match source {
        Source::Clipboard
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                && Path::new("/usr/bin/wl-paste").is_file() =>
        {
            (
                "/usr/bin/wl-paste",
                &["--no-newline", "--type", "image/png"],
            )
        }
        Source::Clipboard => (
            "/usr/bin/xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
        Source::Region if Path::new("/usr/bin/gnome-screenshot").is_file() => {
            ("/usr/bin/gnome-screenshot", &["-a", "-f"])
        }
        Source::Region => ("/usr/bin/maim", &["-s"]),
    };
    let mut cmd = Command::new(exe);
    cmd.args(args);
    if source == Source::Region {
        cmd.arg(path);
    }
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn command(_: Source, _: &Path) -> Result<Command> {
    Err(Error::Unavailable)
}

async fn read(source: Source) -> Result<Vec<u8>> {
    let dir = if source == Source::Region {
        let mut temp = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(std::fs::Permissions::from_mode(0o700));
        }
        Some(temp.tempdir().map_err(|_| Error::Unavailable)?)
    } else {
        None
    };
    let path = dir
        .as_ref()
        .map(|d| d.path().join("region.png"))
        .unwrap_or_default();
    let mut child = command(source, &path)?
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Error::Unavailable)?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or(Error::Unavailable)?
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(Error::Size);
    }
    if !child
        .wait()
        .await
        .map_err(|_| Error::Unavailable)?
        .success()
    {
        return Err(Error::Cancelled);
    }
    if source == Source::Region {
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|_| Error::Cancelled)?;
        bytes.clear();
        file.take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Unavailable)?;
    }
    if bytes.is_empty() {
        return Err(Error::Cancelled);
    }
    Ok(bytes)
}

pub async fn capture(mut batch: Batch, source: Source) -> Result<Batch> {
    batch.check(0)?;
    let bytes = tokio::time::timeout(Duration::from_secs(90), read(source))
        .await
        .map_err(|_| Error::Cancelled)??;
    tokio::task::spawn_blocking(move || {
        batch.push(
            match source {
                Source::Clipboard => "clipboard.png",
                Source::Region => "screenshot.png",
            },
            &bytes,
        )?;
        Ok(batch)
    })
    .await
    .map_err(|_| Error::Decode)?
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn clipboard_bridge_converts_png_and_tiff_without_accessing_the_system_board() {
    // Supply a synthetic in-memory board to the actual JXA conversion code.
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(5, 4)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    let data = baiji_ai::image::encode_base64(png.get_ref());
    for board in [
        "const board={dataForType:t=>data};",
        "const src=$.NSBitmapImageRep.imageRepWithData(data);let i=0;const board={dataForType:t=>i++?src.TIFFRepresentation:$()};",
    ] {
        let script = format!(
            "{CLIPBOARD}\nconst data=$.NSData.alloc.initWithBase64EncodedStringOptions('{data}',0);\n{board}\ncopyImage(board);"
        );
        let result = std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .output()
            .unwrap();
        assert!(result.status.success());
        let image = image::load_from_memory_with_format(&result.stdout, ImageFormat::Png).unwrap();
        assert_eq!((image.width(), image.height()), (5, 4));
    }
}
