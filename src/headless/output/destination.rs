use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Validate the directory up front, then atomically publish a *new* file.
/// No open destination, symlink following or truncation while a run is active.
pub(super) struct Destination {
    requested: PathBuf,
    target: PathBuf,
}

impl Destination {
    pub(super) fn prepare(name: &str) -> Result<Self> {
        let requested = Path::new(name).to_owned();
        let parent = requested.parent().context("invalid output file")?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let parent = parent
            .canonicalize()
            .context("output directory unavailable")?;
        let target = parent.join(requested.file_name().context("missing output file name")?);
        ensure!(
            !name.ends_with(std::path::MAIN_SEPARATOR)
                && !name.ends_with("/.")
                && parent.is_dir()
                && fs::symlink_metadata(&target)
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
            "output path already exists or is inaccessible"
        );
        tempfile::NamedTempFile::new_in(&parent).context("output directory is not writable")?;
        Ok(Self { requested, target })
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> Result<()> {
        let dir = self.requested.parent().unwrap();
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        let resolved = dir.canonicalize()?;
        ensure!(
            Some(resolved.as_path()) == self.target.parent(),
            "output directory changed"
        );
        let mut file = tempfile::NamedTempFile::new_in(resolved)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&self.target)
            .context("cannot publish output without overwriting a file")?;
        Ok(())
    }
}
