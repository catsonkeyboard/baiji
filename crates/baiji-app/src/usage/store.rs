//! UTC day files. Serialize short appends across processes, repair only
//! a missing line boundary and never overwrite damaged records.
use super::{Entry, Error, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use time::Date;

const MAX_LINE: u64 = 16 * 1024;
fn directory(home: &Path, create: bool) -> io::Result<Option<PathBuf>> {
    let root = home.join("usage");
    if create {
        fs::create_dir_all(&root)?;
    }
    match root.symlink_metadata() {
        Ok(m) if m.is_dir() => Ok(Some(root)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(io::Error::other("invalid usage directory")),
    }
}
fn open(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    if write {
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
    }
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => {}
        Err(e) if write && e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(io::Error::other("invalid ledger file")),
    }
    let file = options.open(path)?;
    if !path.symlink_metadata()?.is_file() || !file.metadata()?.is_file() {
        return Err(io::Error::other("invalid ledger file"));
    }
    Ok(file)
}

pub(super) fn append(home: &Path, date: Date, entry: &Entry) -> io::Result<()> {
    let root = directory(home, true)?.ok_or_else(|| io::Error::other("usage directory missing"))?;
    let mut bytes = serde_json::to_vec(entry)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_LINE {
        return Err(io::Error::other("entry too large"));
    }
    // Avoid competing against other requests in the same process.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = open(&root.join(format!("{date}.jsonl")), true)?;
    // A stuck writer must not interrupt model output or block indefinitely.
    let mut tries = 0;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if tries < 8 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let result = (|| {
        if file.metadata()?.len() != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                bytes.insert(0, b'\n');
            }
        }
        file.write_all(&bytes)
    })();
    let _ = file.unlock();
    result
}

pub(super) fn visit(
    home: &Path,
    first: Option<Date>,
    last: Date,
    mut add: impl FnMut(Date, Entry),
) -> Result<u64> {
    let Some(dir) = directory(home, false).map_err(|_| Error::Storage)? else {
        return Ok(0);
    };
    let mut skipped = 0;
    for item in fs::read_dir(dir).map_err(|_| Error::Storage)? {
        let item = item.map_err(|_| Error::Storage)?;
        let name = item.file_name();
        let Some(day) = name.to_str().and_then(|s| s.strip_suffix(".jsonl")) else {
            continue;
        };
        let Ok(date) = super::report::date(day) else {
            skipped += 1;
            continue;
        };
        if date > last || first.is_some_and(|start| date < start) {
            continue;
        }
        let Ok(f) = open(&item.path(), false) else {
            skipped += 1;
            continue;
        };
        let size = f.metadata().map_err(|_| Error::Storage)?.len();
        let mut reader = BufReader::new(f.take(size));
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader
                .by_ref()
                .take(MAX_LINE)
                .read_until(b'\n', &mut line)
                .map_err(|_| Error::Storage)?;
            if n == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                reader.skip_until(b'\n').map_err(|_| Error::Storage)?;
                skipped += 1;
                continue;
            }
            match serde_json::from_slice::<Entry>(&line) {
                Ok(row) if row.valid() => add(date, row),
                _ => skipped += 1,
            }
        }
    }
    Ok(skipped)
}
