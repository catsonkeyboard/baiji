//! Publish a single explicitly approved group of *index blobs*. Never stage,
//! checkout or reset paths. The real index stays intact even for a partial file.
use super::{
    advice::{Draft, Snapshot},
    patch::{Delta, records},
    *,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct CommitPlan {
    root: PathBuf,
    metadata: PathBuf,
    branch: String,
    parent: Option<String>,
    index: [u8; 32],
    identity: String,
    message: String,
    files: Vec<Delta>,
}

fn oid(value: &str) -> Result<&str> {
    let value = value.trim();
    if matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(Error::Failed)
    }
}

impl Repository {
    pub(super) fn index_digest(&self) -> Result<[u8; 32]> {
        let data = bytes(&self.dir, &["ls-files", "--stage", "-z"])?;
        Ok(Sha256::digest(&data).into())
    }

    fn commit_identity(&self) -> Result<String> {
        // The isolated Git runner does not load global configuration or
        // execute hooks. Decline commits when a local policy needs either.
        let policy = bytes(
            &self.dir,
            &[
                "config",
                "--local",
                "--includes",
                "--null",
                "--name-only",
                "--list",
            ],
        )?;
        if policy.split(|b| *b == 0).any(|k| {
            k.eq_ignore_ascii_case(b"core.hookspath")
                || k.eq_ignore_ascii_case(b"commit.gpgsign")
                || k.eq_ignore_ascii_case(b"extensions.worktreeconfig")
        }) {
            return Err(Error::CommitPolicy);
        }
        let common = text(
            &self.dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let hooks = Path::new(&common).join("hooks");
        for name in [
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "reference-transaction",
        ] {
            if hooks
                .join(name)
                .try_exists()
                .map_err(|_| Error::CommitPolicy)?
            {
                return Err(Error::CommitPolicy);
            }
        }
        let identity = text(
            &self.dir,
            &["-c", "user.useConfigOnly=true", "var", "GIT_AUTHOR_IDENT"],
        )
        .map_err(|_| Error::CommitPolicy)?;
        let (user, _) = identity.rsplit_once('>').ok_or(Error::CommitPolicy)?;
        if user.chars().any(char::is_control) {
            return Err(Error::CommitPolicy);
        }
        Ok(format!("{user}>"))
    }
}

impl Snapshot {
    pub fn commit_plan(&self, group: &Draft, zh: bool) -> Result<CommitPlan> {
        if !self.can_commit() {
            return Err(Error::Incomplete);
        }
        let files = group
            .files()
            .iter()
            .map(|id| {
                let file = self
                    .files
                    .get(id.wrapping_sub(1))
                    .ok_or(Error::Incomplete)?;
                if file
                    .patch()
                    .lines()
                    .any(|s| s.starts_with("Binary files ") || s == "GIT binary patch")
                {
                    return Err(Error::Incomplete);
                }
                Ok(file.delta.clone())
            })
            .collect::<Result<Vec<_>>>()?;
        if files.is_empty() {
            return Err(Error::NoChanges);
        }
        let repo = Repository::open(&self.root)?;
        let plan = CommitPlan {
            root: self.root.clone(),
            metadata: self.metadata.clone(),
            branch: self.branch.clone().ok_or(Error::CommitPolicy)?,
            parent: self.head.clone(),
            index: self.index.ok_or(Error::Incomplete)?,
            identity: repo.commit_identity()?,
            message: group.message(zh),
            files,
        };
        plan.check(&repo)?;
        Ok(plan)
    }
}

impl CommitPlan {
    pub fn message(&self) -> &str {
        &self.message
    }
    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub fn branch(&self) -> &str {
        &self.branch
    }
    pub fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    fn check(&self, repo: &Repository) -> Result<()> {
        if repo.dir != repo.root || repo.dir != self.root || repo.metadata != self.metadata {
            return Err(Error::RootOnly);
        }
        repo.ensure_idle()?;
        let status = repo.status()?;
        let target = text(&self.root, &["symbolic-ref", "--no-recurse", "HEAD"])
            .map_err(|_| Error::Stale)?;
        if target != format!("refs/heads/{}", self.branch)
            || status.branch.as_ref() != Some(&self.branch)
            || status.head != self.parent
            || repo.index_digest()? != self.index
            || repo.commit_identity()? != self.identity
        {
            return Err(Error::Stale);
        }
        if status.changes.iter().any(|c| c.conflict) {
            return Err(Error::Operation);
        }
        Ok(())
    }

    fn build_tree(&self) -> Result<String> {
        let temp = tempfile::tempdir().map_err(|_| Error::Failed)?;
        let index = temp.path().join("index");
        let invoke = |args: &[&str], input: Option<&[u8]>| {
            runner::invoke(&self.root, args, runner::METADATA, Some(&index), input)?.complete()
        };
        let base = match &self.parent {
            Some(parent) => parent.clone(),
            None => text(&self.root, &["hash-object", "-t", "tree", "--stdin"])?,
        };
        invoke(&["read-tree", oid(&base)?], None)?;
        let mut entries = Vec::new();
        let mut expected = BTreeMap::new();
        for f in &self.files {
            entries
                .extend_from_slice(format!("{} {}\t{}\0", f.mode, oid(&f.oid)?, f.path).as_bytes());
            expected.insert(f.path.as_str(), (f.mode.as_str(), f.oid.as_str()));
        }
        invoke(&["update-index", "-z", "--index-info"], Some(&entries))?;
        let tree = invoke(&["write-tree"], None)?;
        let tree = oid(std::str::from_utf8(&tree).map_err(|_| Error::Failed)?)?;
        // Also catch implicit removals due to file/directory collisions.
        let raw = bytes(
            &self.root,
            &[
                "diff-tree",
                "-r",
                "--no-commit-id",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-abbrev",
                "--raw",
                "--ignore-submodules=none",
                &base,
                tree,
            ],
        )?;
        records(&raw, |name, regular, mode, id| {
            if !regular
                || expected.remove(std::str::from_utf8(name).map_err(|_| Error::Incomplete)?)
                    != Some((mode, id))
            {
                return Err(Error::Incomplete);
            }
            Ok(())
        })?;
        if !expected.is_empty() {
            return Err(Error::Incomplete);
        }
        Ok(tree.into())
    }

    /// Carry only our own successfully published parent forward. The index
    /// and every remaining proposal still refer to the original frozen blobs.
    pub fn apply_group(self, snapshot: &Snapshot) -> Result<(String, Snapshot)> {
        if self.root != snapshot.root
            || snapshot.head != self.parent
            || Some(self.index) != snapshot.index
            || snapshot.branch.as_deref() != Some(&self.branch)
        {
            return Err(Error::Stale);
        }
        let id = self.apply()?;
        let mut next = snapshot.clone();
        next.head = Some(id.clone());
        Ok((id, next))
    }

    /// A compare-and-swap on the reviewed branch prevents a concurrent
    /// commit from being lost. No ref is updated if earlier checks fail.
    pub fn apply(self) -> Result<String> {
        self.check(&Repository::open(&self.root)?)?;
        let tree = self.build_tree()?;
        let mut args = vec![
            "-c",
            "user.useConfigOnly=true",
            "commit-tree",
            &tree,
            "-F",
            "-",
        ];
        if let Some(parent) = &self.parent {
            args.extend(["-p", parent]);
        }
        let output = runner::invoke(
            &self.root,
            &args,
            128,
            None,
            Some(format!("{}\n", self.message).as_bytes()),
        )?
        .complete()?;
        let id = oid(std::str::from_utf8(&output).map_err(|_| Error::Failed)?)?;
        self.check(&Repository::open(&self.root)?)?;
        let expected = self.parent.unwrap_or_else(|| "0".repeat(id.len()));
        bytes(
            &self.root,
            &[
                "update-ref",
                "--no-deref",
                "-m",
                "baiji: approved local commit",
                &format!("refs/heads/{}", self.branch),
                id,
                &expected,
            ],
        )?;
        Ok(id.to_owned())
    }
}
