//! Portable, versioned JSON or one record per line. All input is validated
//! and snapshotted before confirmation. A file never chooses its destination.
use super::{manage::*, *};
use std::collections::{HashMap, HashSet};
type Checked<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    #[serde(rename = "project", default)]
    _project: Option<String>,
    entries: Vec<serde_json::Value>,
}

fn parse(bytes: &[u8], lines: bool) -> Checked<Vec<serde_json::Value>> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::Limit);
    }
    let entries = if lines {
        std::str::from_utf8(bytes)
            .map_err(|_| Error::Format)?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(MAX_ENTRIES + 1)
            .map(|s| serde_json::from_str(s).map_err(|_| Error::Format))
            .collect::<Checked<Vec<_>>>()?
    } else {
        let data: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Error::Format)?;
        if let serde_json::Value::Array(items) = data {
            items
        } else {
            let bundle: Bundle = serde_json::from_value(data).map_err(|_| Error::Format)?;
            if bundle.version != 1 {
                return Err(Error::Format);
            }
            bundle.entries
        }
    };
    if entries.len() > MAX_ENTRIES {
        return Err(Error::Limit);
    }
    Ok(entries)
}

fn decode(
    mut raw: serde_json::Value,
    project: &str,
    i: usize,
    now: OffsetDateTime,
) -> Checked<MemoryEntry> {
    let obj = raw.as_object_mut().ok_or(Error::Format)?;
    if !obj.keys().all(|k| {
        matches!(
            k.as_str(),
            "id" | "fact"
                | "kind"
                | "learned_at"
                | "updated_at"
                | "valid_until"
                | "pinned"
                | "local_only"
                | "source"
        )
    }) {
        return Err(Error::Format);
    }
    obj.entry("learned_at")
        .or_insert_with(|| crate::utc_timestamp(now).into());
    obj.insert("source".into(), "import".into());
    let mut e: MemoryEntry = serde_json::from_value(raw).map_err(|_| Error::Format)?;
    validate_fact(&e.fact).map_err(|_| Error::Format)?;
    e.fact = e.fact.trim().into();
    e.identify(project, i);
    e.id.make_ascii_lowercase();
    e.validate().map_err(|_| Error::Format)?;
    Ok(e)
}

impl Book {
    pub fn preview_import(&self, bytes: &[u8], lines: bool) -> Checked<Review> {
        let mut skipped = 0;
        let now = OffsetDateTime::now_utc();
        // Match every record against the unmodified book before collapsing
        // duplicates. Otherwise an earlier line without an ID could conceal
        // a later update to another entry with the same incoming text.
        let mut local_id = HashMap::new();
        let mut local_text = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            local_id.insert(entry.id.as_str(), index);
            local_text
                .entry(entry.label())
                .and_modify(|v| *v = None)
                .or_insert(Some(index));
        }
        let mut incoming: Vec<(MemoryEntry, Option<usize>)> = Vec::new();
        let mut ids = HashMap::new();
        let mut labels: HashMap<String, usize> = HashMap::new();
        for (index, item) in parse(bytes, lines)?.into_iter().enumerate() {
            let entry = decode(item, &self.project, index, now)?;
            let label = entry.label();
            let by_id = local_id.get(entry.id.as_str()).copied();
            let by_text = match local_text.get(&label) {
                Some(None) => return Err(Error::Ambiguous),
                other => other.copied().flatten(),
            };
            if matches!((by_id,by_text),(Some(a),Some(b)) if a!=b) {
                return Err(Error::Ambiguous);
            }
            let owner = by_id.or(by_text);
            if let Some(previous) = ids.insert(entry.id.clone(), label.clone())
                && previous != label
            {
                return Err(Error::Ambiguous);
            }
            if let Some(&n) = labels.get(&label) {
                let (prior, previous_owner) = &mut incoming[n];
                if prior.kind != entry.kind || *previous_owner != owner {
                    return Err(Error::Ambiguous);
                }
                *prior = merge(prior.clone(), &entry);
                skipped += 1;
            } else {
                labels.insert(label, incoming.len());
                incoming.push((entry, owner));
            }
        }
        let mut affected = HashSet::new();
        let mut changes = Vec::new();
        for (entry, owner) in incoming {
            let before = owner.map(|i| &self.entries[i]);
            let choice = if let Some(old) = before {
                if !affected.insert(old.id.clone()) {
                    return Err(Error::Ambiguous);
                }
                if old.label() == entry.label()
                    && old.kind == entry.kind
                    && old.pinned == entry.pinned
                    && old.local_only == entry.local_only
                    && old.valid_until == entry.valid_until
                {
                    skipped += 1;
                    continue;
                }
                Choice::Pending
            } else {
                Choice::Apply
            };
            changes.push(Change {
                before: before.cloned(),
                after: Some(entry),
                choice,
            });
        }
        self.review(Operation::Import, changes, skipped)
    }

    pub fn preview_export(&self) -> Checked<Review> {
        let changes: Vec<_> = self
            .entries
            .iter()
            .filter(|e| !e.local_only && !e.expired())
            .map(|e| Change {
                before: Some(e.clone()),
                after: None,
                choice: Choice::Apply,
            })
            .collect();
        let skipped = self.entries.len() - changes.len();
        self.review(Operation::Export, changes, skipped)
    }

    pub fn export(&self, review: &Review, dest: &Path, lines: bool) -> Checked<usize> {
        if review.operation != Operation::Export {
            return Err(Error::Invalid);
        }
        let _writer = self.guard(review)?;
        let entries = review
            .changes
            .iter()
            .filter_map(|c| c.before())
            .collect::<Vec<_>>();
        if entries.iter().any(|e| e.expired() || e.local_only) {
            return Err(Error::Changed);
        }
        let mut temp = tempfile::NamedTempFile::new_in(dest.parent().ok_or(Error::Path)?)
            .map_err(|_| Error::Write)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|_| Error::Write)?;
        }
        {
            let mut w = std::io::BufWriter::new(&mut temp);
            if lines {
                for e in &entries {
                    serde_json::to_writer(&mut w, e).map_err(|_| Error::Write)?;
                    w.write_all(b"\n").map_err(|_| Error::Write)?;
                }
            } else {
                let bundle =
                    serde_json::json!({"version":1,"project":self.project,"entries":entries});
                serde_json::to_writer_pretty(&mut w, &bundle).map_err(|_| Error::Write)?;
                w.write_all(b"\n").map_err(|_| Error::Write)?;
            }
            w.flush().map_err(|_| Error::Write)?;
        }
        let size = temp.as_file().metadata().map_err(|_| Error::Write)?.len();
        if size > MAX_FILE_BYTES {
            return Err(Error::Limit);
        }
        temp.as_file().sync_all().map_err(|_| Error::Write)?;
        temp.persist_noclobber(dest).map_err(|err| {
            if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::Exists
            } else {
                Error::Write
            }
        })?;
        Ok(entries.len())
    }
}
