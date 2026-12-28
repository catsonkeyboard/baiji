//! Select one edit or one contiguous line change. Reapply later changes only
//! when their input ranges can be mapped to unchanged lines without guessing.
use super::*;
use similar::{DiffTag, TextDiff};
use std::ops::Range;

pub struct Operation {
    pub task: u64,
    pub id: u64,
    pub path: String,
    pub created: bool,
    pub edit: bool,
}
pub struct Hunk {
    pub number: usize,
    pub old_line: usize,
    pub removed: usize,
    pub new_line: usize,
    pub added: usize,
}

impl ChangeHistory {
    pub fn operations(&self) -> Vec<Operation> {
        let j = self.journal().lock().unwrap();
        j.edits
            .iter()
            .rev()
            .map(|e| Operation {
                id: e.id,
                task: e.task,
                path: e.change.path.clone(),
                created: e.change.before.is_none(),
                edit: e.change.replacements.is_some(),
            })
            .collect()
    }

    pub fn hunks(&self, id: u64) -> Result<Vec<Hunk>> {
        let change = self
            .journal()
            .lock()
            .unwrap()
            .edits
            .iter()
            .find(|e| e.id == id)
            .context("unknown or expired operation")?
            .change
            .clone();
        let diff = diff(change.before.as_deref().unwrap_or_default(), &change.after);
        Ok(diff
            .ops()
            .iter()
            .filter(|op| op.tag() != DiffTag::Equal)
            .enumerate()
            .map(|(i, op)| Hunk {
                number: i + 1,
                old_line: op.old_range().start + 1,
                removed: op.old_range().len(),
                new_line: op.new_range().start + 1,
                added: op.new_range().len(),
            })
            .collect())
    }
}

fn diff<'a>(old: &'a str, new: &'a str) -> TextDiff<'a, 'a, 'a, str> {
    TextDiff::configure()
        .timeout(std::time::Duration::from_millis(100))
        .diff_lines(old, new)
}

fn restore_hunk(change: &FileChange, index: usize) -> Result<String> {
    let diff = diff(change.before.as_deref().unwrap_or_default(), &change.after);
    let op = diff
        .ops()
        .iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .nth(index.checked_sub(1).context("hunk numbers start at 1")?)
        .context("unknown hunk")?;
    let mut lines = diff.new_slices().to_vec();
    lines.splice(
        op.new_range(),
        diff.old_slices()[op.old_range()].iter().copied(),
    );
    Ok(lines.concat())
}

// A changed line in a later operation must still exist unchanged in the
// rebased input. Insertion points on a changed boundary are ambiguous.
fn replay(before: &str, after: &str, base: &str) -> Result<String> {
    if before == base {
        return Ok(after.to_owned());
    }
    let mapping = diff(before, base);
    let delta = diff(before, after);
    let mut lines = mapping.new_slices().to_vec();
    for op in delta
        .ops()
        .iter()
        .rev()
        .filter(|op| op.tag() != DiffTag::Equal)
    {
        let old = op.old_range();
        let Range { start, end } = old;
        let equal = mapping
            .ops()
            .iter()
            .find(|part| {
                let r = part.old_range();
                part.tag() == DiffTag::Equal
                    && r.start <= start
                    && end <= r.end
                    && (start != end
                        || ((start > r.start || (start == 0 && part.new_range().start == 0))
                            && (end < r.end
                                || (end == mapping.old_slices().len()
                                    && part.new_range().end == mapping.new_slices().len()))))
            })
            .context("later edit overlaps this selection; undo it first")?;
        let offset = equal.new_range().start + start - equal.old_range().start;
        lines.splice(
            offset..offset + old.len(),
            delta.new_slices()[op.new_range()].iter().copied(),
        );
    }
    Ok(lines.concat())
}

impl ChangedFile {
    pub(super) fn selective(&mut self, hunk: Option<usize>) -> Result<()> {
        ensure!(
            self.edits
                .windows(2)
                .all(|pair| continuous(&pair[0], &pair[1])),
            "external change between operations"
        );
        let first = &self.edits[0];
        let mut base = first.change.before.clone();
        let mut stamp = first.before.clone();
        if let Some(index) = hunk {
            let text = restore_hunk(&first.change, index)?;
            if text != first.change.before.as_deref().unwrap_or_default() {
                let mut partial = first.clone();
                partial.change = Arc::new(FileChange {
                    before: base,
                    after: text.clone(),
                    path: first.change.path.clone(),
                    replacements: first.change.replacements,
                });
                stamp = Some(first.after.clone());
                self.revised.push(partial);
                base = Some(text);
            }
        }
        for edit in &self.edits[1..] {
            let value = base.context("later edits depend on this file creation")?;
            let text = replay(
                edit.change.before.as_deref().context("file replaced")?,
                &edit.change.after,
                &value,
            )?;
            ensure!(text.len() <= 1024 * 1024, "rebased file exceeds 1 MiB");
            let mut revised = edit.clone();
            revised.before = stamp;
            revised.change = Arc::new(FileChange {
                before: Some(value),
                after: text.clone(),
                path: edit.change.path.clone(),
                replacements: edit.change.replacements,
            });
            self.revised.push(revised);
            base = Some(text);
            stamp = Some(edit.after.clone());
        }
        Ok(())
    }
}
