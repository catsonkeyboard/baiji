//! Prepare both directions before publishing. No await between the final
//! validation and journal update, including on the compensation path.
use super::*;

struct Staged {
    path: Option<tempfile::TempPath>,
    stamp: Option<Stamp>,
}

impl Staged {
    async fn prepare(target: &Path, text: Option<&str>, mode: Option<&Stamp>) -> Result<Self> {
        let Some(text) = text else {
            return Ok(Self {
                path: None,
                stamp: None,
            });
        };
        let path = stage_write(target, text.as_bytes()).await?;
        if let Some(stamp) = mode {
            fs::set_permissions(&path, stamp.permissions.clone())?;
        }
        let stamp = Stamp::read(&path)?;
        Ok(Self {
            path: Some(path),
            stamp: Some(stamp),
        })
    }
    fn publish(self, target: &Path, exists: bool) -> Result<Option<Stamp>> {
        match self.path {
            Some(tmp) if exists => tmp.persist(target).map_err(|e| e.error)?,
            Some(tmp) => tmp.persist_noclobber(target).map_err(|e| e.error)?,
            None => fs::remove_file(target)?,
        }
        Ok(self.stamp)
    }
}

impl ChangedFile {
    fn desired_stamp(&self) -> Option<&Stamp> {
        if self.redo {
            Some(&self.last().after)
        } else if let Some(last) = self.revised.last() {
            Some(&last.after)
        } else {
            self.edits[0].before.as_ref()
        }
    }
}

impl Journal {
    // Publishing a previously recorded state gives it a new inode. Refresh
    // only links to that exact version, including any stacked redo previews.
    fn rebind(&mut self, file: &ChangedFile, old: Option<&Stamp>, new: Option<&Stamp>) {
        let (Some(old), Some(new)) = (old, new) else {
            return;
        };
        let bind = |e: &mut Entry| {
            if e.target == file.target() {
                if &e.after == old {
                    e.after = new.clone();
                }
                if e.before.as_ref() == Some(old) {
                    e.before = Some(new.clone());
                }
            }
        };
        self.edits.iter_mut().for_each(bind);
        for item in self
            .redo
            .iter_mut()
            .flatten()
            .filter(|item| item.target() == file.target())
        {
            if item.expected.as_ref() == Some(old) {
                item.expected = Some(new.clone());
            }
            item.edits
                .iter_mut()
                .chain(&mut item.revised)
                .for_each(bind);
        }
    }

    fn finish_restore(&mut self, files: Vec<ChangedFile>, stamps: Vec<Option<Stamp>>) {
        let redo = files[0].redo;
        if redo {
            self.redo.pop_back();
        }
        let mut batch = Vec::new();
        for (mut file, stamp) in files.into_iter().zip(stamps) {
            if redo && file.revised.is_empty() {
                file.edits[0].before = file.expected.clone();
            }
            let start = file.edits[0].id;
            self.edits
                .retain(|e| e.target != file.target() || e.id < start);
            self.marks.retain(|_, mark| *mark < start);
            let old = file.desired_stamp().cloned();
            let entries = if redo { &file.edits } else { &file.revised };
            self.edits.extend(entries.iter().cloned());
            self.rebind(&file, old.as_ref(), stamp.as_ref());
            if !redo {
                file.redo = true;
                file.expected = stamp;
                batch.push(file);
            }
        }
        if !redo {
            self.redo.push_back(batch);
        }
        self.edits.make_contiguous().sort_by_key(|e| e.id);
        self.revision += 1;
        self.trim();
        self.flush();
    }
}

impl ChangeSet {
    pub async fn restore(self) -> Result<usize> {
        self.restore_checked(|_| Ok(())).await
    }

    pub(super) async fn restore_checked(
        self,
        mut check: impl FnMut(usize) -> Result<()>,
    ) -> Result<usize> {
        ensure!(
            self.can_restore(),
            "empty, incomplete or conflicting change set"
        );
        let _guard = PUBLISH.lock().await;
        self.validate()?;
        let mut staged = Vec::new();
        for file in &self.files {
            let target = file.target();
            let next = Staged::prepare(target, file.desired(), file.desired_stamp()).await?;
            let backup = Staged::prepare(target, file.current(), file.expected.as_ref()).await?;
            staged.push((next, backup));
        }
        self.validate()?;
        let mut j = self.history.journal().lock().unwrap();
        ensure!(j.revision == self.revision, "change history has moved");
        if let Some(storage) = &j.storage {
            storage.check_revision()?;
        }
        let mut published = Vec::new();
        for (i, (file, (next, backup))) in self.files.iter().zip(staged).enumerate() {
            let result = (|| {
                check(i)?;
                ensure!(file.matches(&self.history.env), "file changed");
                next.publish(file.target(), file.current().is_some())
            })();
            match result {
                Ok(stamp) => published.push((stamp, backup)),
                Err(error) => {
                    let mut conflicts = Vec::new();
                    for (prior, (stamp, backup)) in self.files[..i].iter().zip(published).rev() {
                        // Do not overwrite someone else's edit during compensation.
                        if prior.matches_state(&self.history.env, prior.desired(), stamp.as_ref())
                            && let Ok(restored) =
                                backup.publish(prior.target(), prior.desired().is_some())
                        {
                            j.rebind(prior, prior.expected.as_ref(), restored.as_ref());
                        } else {
                            conflicts.push(prior.path());
                        }
                    }
                    if i != 0 {
                        j.revision += 1;
                        j.flush();
                    }
                    if !conflicts.is_empty() {
                        bail!(
                            "{}: {error}; compensation incomplete, inspect {:?}",
                            file.path(),
                            conflicts
                        );
                    }
                    bail!("{}: {error}; rolled back {i} files", file.path());
                }
            }
        }
        let count = self.files.len();
        j.finish_restore(
            self.files,
            published.into_iter().map(|(stamp, _)| stamp).collect(),
        );
        Ok(count)
    }
}
