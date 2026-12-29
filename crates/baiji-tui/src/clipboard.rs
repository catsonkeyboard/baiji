//! Copy only after an explicit local confirmation. No shell or PATH lookup.
use crate::i18n::reader::Word;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

pub(crate) fn safe(s: &str, terminal: bool) -> bool {
    !s.is_empty()
        && s.len() <= if terminal { 64 * 1024 } else { 256 * 1024 }
        && !s.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t'))
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

#[cfg(target_os = "macos")]
fn command() -> Option<Command> {
    let cmd = Command::new("/usr/bin/pbcopy");

    Some(cmd)
}
#[cfg(target_os = "linux")]
fn command() -> Option<Command> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::path::Path::new("/usr/bin/wl-copy").is_file()
    {
        let mut cmd = Command::new("/usr/bin/wl-copy");
        cmd.args(["--type", "text/plain;charset=utf-8"]);
        return Some(cmd);
    }
    if std::env::var_os("DISPLAY").is_some() {
        if std::path::Path::new("/usr/bin/xclip").is_file() {
            let mut cmd = Command::new("/usr/bin/xclip");
            cmd.args(["-selection", "clipboard", "-in"]);
            return Some(cmd);
        }
        if std::path::Path::new("/usr/bin/xsel").is_file() {
            let mut cmd = Command::new("/usr/bin/xsel");
            cmd.args(["--clipboard", "--input"]);
            return Some(cmd);
        }
    }
    None
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn command() -> Option<Command> {
    None
}

async fn pipe(mut cmd: Command, text: &str) -> std::io::Result<bool> {
    cmd.env_clear();
    for name in [
        "HOME",
        "LANG",
        "USER",
        "TMPDIR",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(target_os = "macos")]
    cmd.env("LC_CTYPE", "UTF-8");
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("clipboard input unavailable"))?;
    input.write_all(text.as_bytes()).await?;
    drop(input);
    Ok(child.wait().await?.success())
}
pub(crate) async fn system(text: String) -> Word {
    if !safe(&text, false) {
        return Word::Unsafe;
    }
    let Some(cmd) = command() else {
        return Word::Unavailable;
    };
    if matches!(
        tokio::time::timeout(Duration::from_secs(4), pipe(cmd, &text)).await,
        Ok(Ok(true))
    ) {
        Word::Copied
    } else {
        Word::Unavailable
    }
}
pub(crate) fn terminal(out: &mut impl std::io::Write, text: &str) -> Word {
    if !safe(text, true) {
        return Word::Unsafe;
    }
    let encoded = baiji_ai::image::encode_base64(text.as_bytes());
    if write!(out, "\x1b]52;c;{encoded}\x07")
        .and_then(|_| out.flush())
        .is_ok()
    {
        Word::Requested
    } else {
        Word::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn clipboard_pipe_supplies_exact_utf8_without_a_shell() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let code = "let message = \"中文\";\n\t// $(not-a-command)\n";
        std::fs::write(file.path(), code).unwrap();
        let mut cmp = Command::new("/usr/bin/cmp");
        cmp.arg("-").arg(file.path());
        assert!(pipe(cmp, code).await.unwrap());
    }

    #[test]
    fn clipboard_only_encodes_confirmed_plain_text() {
        let mut out = Vec::new();
        for s in ["", "\x1b[31m", "abc\0", "x\u{202e}", "ab\r"] {
            assert_eq!(terminal(&mut out, s), Word::Unsafe);
        }
        assert!(out.is_empty());
        assert!(!safe(&"a".repeat(65537), true));
        assert_eq!(terminal(&mut out, "foo\n"), Word::Requested);
        assert_eq!(out, b"\x1b]52;c;Zm9vCg==\x07");
    }
}
