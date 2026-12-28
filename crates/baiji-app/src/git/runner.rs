//! Fixed Git invocations only. Do not inherit an ambient GIT_DIR, pager,
//! editor, network transport, replacement ref, global filters or hook path.
use super::{Error, Result};
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const METADATA: usize = 2 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(12);

pub(super) struct Output {
    pub data: Vec<u8>,
    pub truncated: bool,
}

impl Output {
    pub fn complete(self) -> Result<Vec<u8>> {
        if self.truncated {
            Err(Error::TooLarge)
        } else {
            Ok(self.data)
        }
    }
}

pub(super) fn run(dir: &Path, args: &[&str], limit: usize) -> Result<Output> {
    invoke(dir, args, limit, None, None)
}

/// Input is data, never a shell fragment. Temporary indexes are private to a
/// single approved operation and never replace the user's index.
pub(super) fn invoke(
    dir: &Path,
    args: &[&str],
    limit: usize,
    index: Option<&Path>,
    input: Option<&[u8]>,
) -> Result<Output> {
    // A cleared or relative PATH entry can otherwise select ./git from the
    // untrusted workspace. Resolve before changing the child's directory.
    let search = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let paths: Vec<_> = std::env::split_paths(&search)
        .filter(|p| p.is_absolute() && !p.starts_with(dir))
        .collect();
    let executable = paths
        .iter()
        .map(|p| p.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|p| p.is_file())
        .ok_or(Error::Unavailable)?;
    let mut cmd = Command::new(executable);
    cmd.current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            std::env::join_paths(&paths).map_err(|_| Error::Unavailable)?,
        )
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "log.showSignature=false",
            "-c",
            "color.ui=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    if let Some(input) = input {
        let mut file = tempfile::tempfile().map_err(|_| Error::Failed)?;
        file.write_all(input)
            .and_then(|_| file.rewind())
            .map_err(|_| Error::Failed)?;
        cmd.stdin(file);
    }
    let mut child = cmd.spawn().map_err(|_| Error::Unavailable)?;
    let mut pipe = child.stdout.take().ok_or(Error::Failed)?;
    let reader = std::thread::spawn(move || -> io::Result<Output> {
        let mut data = Vec::new();
        pipe.by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut data)?;
        let truncated = data.len() > limit;
        if truncated {
            data.truncate(limit);
            io::copy(&mut pipe, &mut io::sink())?;
        }
        Ok(Output { data, truncated })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < DEADLINE => std::thread::sleep(Duration::from_millis(4)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Timeout);
            }
        }
    };
    if !status.success() {
        return Err(Error::Failed);
    }
    reader
        .join()
        .map_err(|_| Error::Failed)?
        .map_err(|_| Error::Failed)
}

pub(super) fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run(dir, args, METADATA)?.complete()
}
pub(super) fn text(dir: &Path, args: &[&str]) -> Result<String> {
    let mut content = String::from_utf8(bytes(dir, args)?).map_err(|_| Error::Encoding)?;
    if content.ends_with('\n') {
        content.pop();
    }
    Ok(content)
}

pub(super) fn decode(data: &[u8], truncated: bool) -> Result<&str> {
    match std::str::from_utf8(data) {
        Ok(s) => Ok(s),
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&data[..e.valid_up_to()]).map_err(|_| Error::Encoding)
        }
        Err(_) => Err(Error::Encoding),
    }
}
