//! Discover without executing anything. The public report contains only
//! display metadata, never absolute roots, filesystem errors or file bodies.
use super::{Skill, parse_skill};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 2048;
const MAX_TOTAL: u64 = 16 * 1024 * 1024;
const MAX_DOCUMENT: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    User,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    Unavailable,
    Missing,
    Unsafe,
    TooLarge,
    Invalid,
    Shadowed,
    Limit,
}

#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub source: Source,
    pub directory: String,
    pub problem: Problem,
}

pub(super) struct Entry {
    pub skill: Skill,
    pub directory: String,
    pub source: Source,
}

#[derive(Default)]
pub struct Catalog {
    pub(super) entries: BTreeMap<String, Entry>,
    pub(super) issues: Vec<Issue>,
}

pub(super) fn printable(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn read(path: &Path, remaining: &mut u64) -> Result<Skill, Problem> {
    let meta = path.symlink_metadata().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Problem::Missing
        } else {
            Problem::Unavailable
        }
    })?;
    if !meta.is_file() {
        return Err(Problem::Unsafe);
    }
    if meta.len() > MAX_DOCUMENT {
        return Err(Problem::TooLarge);
    }
    if meta.len() > *remaining {
        return Err(Problem::Limit);
    }
    let mut content = String::new();
    let size = fs::File::open(path)
        .map_err(|_| Problem::Unavailable)?
        .take(MAX_DOCUMENT.min(*remaining) + 1)
        .read_to_string(&mut content)
        .map_err(|_| Problem::Invalid)?;
    if size as u64 > MAX_DOCUMENT.min(*remaining) {
        return Err(Problem::TooLarge);
    }
    *remaining -= size as u64;
    if content.contains('\0') {
        return Err(Problem::Invalid);
    }
    let skill = parse_skill(path, &content).ok_or(Problem::Invalid)?;
    if skill.body.is_empty()
        || !printable(&skill.name)
        || skill.name.chars().count() > 128
        || !printable(&skill.description)
        || skill.description.chars().count() > 2048
    {
        return Err(Problem::Invalid);
    }
    Ok(skill)
}

impl Catalog {
    pub fn discover(dirs: &[PathBuf]) -> Self {
        let mut result = Self::default();
        for (i, root) in dirs.iter().enumerate() {
            let source = if i == 0 {
                Source::User
            } else {
                Source::Project
            };
            if let Err(problem) = result.scan(root, source) {
                result.issues.push(Issue {
                    source,
                    directory: String::new(),
                    problem,
                });
            }
        }
        result
    }
    fn scan(&mut self, root: &Path, source: Source) -> Result<(), Problem> {
        // Reject a redirected project .baiji as well as a linked skills root.
        if source == Source::Project && root.parent().is_some_and(Path::is_symlink) {
            return Err(Problem::Unsafe);
        }
        let meta = match root.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(Problem::Unavailable),
        };
        if !meta.is_dir() {
            return Err(Problem::Unsafe);
        }
        let root = root.canonicalize().map_err(|_| Problem::Unavailable)?;
        let mut dirs = fs::read_dir(&root)
            .map_err(|_| Problem::Unavailable)?
            .take(MAX_ENTRIES + 1)
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|_| Problem::Unavailable)?;
        if dirs.len() > MAX_ENTRIES {
            return Err(Problem::Limit);
        }
        // Compatibility: descending traversal with replacement means the
        // lexicographically smallest folder wins a tie within one root.
        dirs.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
        let mut remaining = MAX_TOTAL;
        for dir in dirs {
            let filetype = dir.file_type().map_err(|_| Problem::Unavailable)?;
            if filetype.is_file() {
                continue;
            }
            let name = dir.file_name().to_string_lossy().into_owned();
            let valid = printable(&name);
            let directory = if valid { name } else { "?".into() };
            let candidate = if !filetype.is_dir() || !valid {
                Err(Problem::Unsafe)
            } else {
                read(&dir.path().join("SKILL.md"), &mut remaining)
            };
            match candidate {
                Ok(skill) => {
                    let entry = Entry {
                        skill,
                        directory,
                        source,
                    };
                    if let Some(old) = self.entries.insert(entry.skill.name.clone(), entry) {
                        self.issues.push(Issue {
                            source: old.source,
                            directory: old.directory,
                            problem: Problem::Shadowed,
                        });
                    }
                }
                Err(problem) => self.issues.push(Issue {
                    source,
                    directory,
                    problem,
                }),
            }
        }
        Ok(())
    }

    pub(crate) fn from_skills(skills: Vec<Skill>) -> Self {
        let mut result = Self::default();
        for mut skill in skills {
            if let Ok(dir) = skill.dir.canonicalize() {
                skill.dir = dir;
            }
            let directory = skill
                .dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            result.entries.insert(
                skill.name.clone(),
                Entry {
                    skill,
                    directory,
                    source: Source::User,
                },
            );
        }
        result
    }
    pub(super) fn into_skills(self) -> Vec<Skill> {
        self.entries.into_values().map(|e| e.skill).collect()
    }
}
