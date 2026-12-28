use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchAction {
    Create,
    Switch,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BranchPlan {
    root: PathBuf,
    metadata: PathBuf,
    action: BranchAction,
    name: String,
    source: Option<String>,
    head: String,
    destination: String,
}

impl BranchPlan {
    pub fn action(&self) -> BranchAction {
        self.action
    }
    pub fn target(&self) -> &str {
        &self.name
    }
    pub fn source(&self) -> &str {
        self.source.as_deref().unwrap_or("(detached)")
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    pub fn destination(&self) -> &str {
        &self.destination
    }

    /// Consumes the exact plan shown by the UI. No implicit checkout,
    /// remote tracking, force, stash, hook invocation or branch deletion.
    pub fn apply(self) -> Result<Status> {
        let repo = Repository::open(&self.root)?;
        if repo.branch_plan(self.action, &self.name)? != self {
            return Err(Error::Stale);
        }
        match self.action {
            BranchAction::Create => {
                bytes(
                    &repo.dir,
                    &["branch", "--no-track", "--", &self.name, &self.head],
                )?;
            }
            BranchAction::Switch => {
                bytes(
                    &repo.dir,
                    &[
                        "switch",
                        "--no-guess",
                        "--no-overwrite-ignore",
                        "--no-recurse-submodules",
                        "--",
                        &self.name,
                    ],
                )?;
            }
        }
        repo.status()
    }
}

impl Repository {
    pub fn branches(&self) -> Result<Vec<(String, String)>> {
        let list = text(
            &self.dir,
            &[
                "for-each-ref",
                "--sort=refname",
                "--format=%(refname:strip=2)%09%(objectname)",
                "refs/heads/",
            ],
        )?;
        list.lines()
            .map(|line| {
                let (name, id) = line.split_once('\t').ok_or(Error::InvalidBranch)?;
                Ok((name.to_owned(), id.to_owned()))
            })
            .collect()
    }

    pub fn branch_plan(&self, action: BranchAction, name: &str) -> Result<BranchPlan> {
        if self.dir != self.root {
            return Err(Error::RootOnly);
        }
        if name.is_empty()
            || name.len() > 240
            || name.starts_with('-')
            || name.starts_with("refs/")
            || name == "HEAD"
            || name == "@"
            || name.chars().any(|c| c.is_control() || c.is_whitespace())
            || text(&self.dir, &["check-ref-format", "--branch", name]).as_deref() != Ok(name)
        {
            return Err(Error::InvalidBranch);
        }
        self.ensure_idle()?;
        let status = self.status()?;
        let head = status.head.ok_or(Error::NoCommit)?;
        let target = self
            .branches()?
            .into_iter()
            .find(|(branch, _)| branch == name);
        let destination = match (action, target) {
            (BranchAction::Create, None) => head.clone(),
            (BranchAction::Switch, Some((_, id))) if status.branch.as_deref() != Some(name) => {
                if !status.changes.is_empty() {
                    return Err(Error::Dirty);
                }
                id
            }
            _ => return Err(Error::InvalidBranch),
        };
        Ok(BranchPlan {
            root: self.root.clone(),
            metadata: self.metadata.clone(),
            action,
            name: name.to_owned(),
            source: status.branch,
            head,
            destination,
        })
    }

    pub(super) fn ensure_idle(&self) -> Result<()> {
        for marker in [
            "index.lock",
            "MERGE_HEAD",
            "REVERT_HEAD",
            "CHERRY_PICK_HEAD",
            "BISECT_LOG",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
        ] {
            if self
                .metadata
                .join(marker)
                .try_exists()
                .map_err(|_| Error::Failed)?
            {
                return Err(Error::Operation);
            }
        }
        Ok(())
    }
}
