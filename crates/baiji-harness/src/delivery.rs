//! Dependency-ordered execution of explicitly staged designs. Runtime grants
//! are always derived from the reviewed document, never from the session log.
use crate::{TodoItem, TodoStatus};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub id: String,
    pub requirements: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub files: Vec<String>,
}

pub(crate) fn parse<'a>(
    raw: &str,
    requirements: impl Iterator<Item = &'a String>,
) -> Result<Vec<Stage>> {
    let data = baiji_ai::parse_unique_json(raw.as_bytes())
        .ok()
        .context("invalid stage JSON or duplicate key")?;
    let mut stages: Vec<Stage> = serde_json::from_value(data).ok().context(
        "expected a list of stages with id, requirements, files and optional depends_on",
    )?;
    ensure!((2..=12).contains(&stages.len()), "expected 2–12 stages");
    let mut remaining = requirements.cloned().collect::<BTreeSet<_>>();
    let mut ids = BTreeSet::new();
    let mut files = BTreeSet::new();
    for stage in &stages {
        ensure!(
            !stage.id.is_empty()
                && stage.id.len() <= 48
                && stage
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                && ids.insert(stage.id.clone()),
            "invalid or duplicate stage ID"
        );
        ensure!(
            !stage.requirements.is_empty()
                && stage.requirements.iter().all(|id| remaining.remove(id)),
            "{}: expected distinct, known requirements",
            stage.id
        );
        ensure!(
            !stage.files.is_empty() && stage.files.len() <= 16,
            "{}: expected 1–16 output files",
            stage.id
        );
        for path in &stage.files {
            ensure!(
                path.len() <= 512
                    && !path.contains(['\\', ':', '*', '?', '[', ']'])
                    && !path.chars().any(char::is_control)
                    && path
                        .split('/')
                        .all(|p| !p.is_empty() && p.trim() == p && !p.starts_with('.'))
                    && files.insert(path.to_lowercase()),
                "{}: invalid or repeated output path",
                stage.id
            );
        }
    }
    ensure!(
        files.len() <= 64 && remaining.is_empty(),
        "expected at most 64 output files and one stage per requirement"
    );
    for s in &stages {
        let unique = s.depends_on.iter().collect::<BTreeSet<_>>();
        ensure!(
            unique.len() == s.depends_on.len()
                && s.depends_on
                    .iter()
                    .all(|dep| ids.contains(dep) && dep != &s.id),
            "{}: invalid dependency",
            s.id
        );
    }
    let mut order = Vec::new();
    let mut done = BTreeSet::new();
    while !stages.is_empty() {
        let index = stages
            .iter()
            .position(|s| s.depends_on.iter().all(|d| done.contains(d)))
            .context("cyclic stage dependencies")?;
        let stage = stages.remove(index);
        done.insert(stage.id.clone());
        order.push(stage);
    }
    Ok(order)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Group {
    id: String,
    tasks: Vec<usize>,
    outputs: Vec<String>,
    dependencies: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    original: Option<String>,
    current: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Delivery {
    groups: Vec<Group>,
    receipts: BTreeMap<String, Receipt>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub current: Option<String>,
    pub ready: Vec<String>,
    pub completed: usize,
    pub total: usize,
    pub reviewed_files: usize,
    pub planned_files: usize,
}

fn fingerprint(s: &str) -> String {
    crate::workflow::digest(s)
}

impl Delivery {
    pub(crate) fn new(doc: &crate::design::Document, ids: &[usize]) -> Option<Self> {
        if doc.review.stages.is_empty() {
            return None;
        }
        let groups = doc
            .review
            .stages
            .iter()
            .map(|s| Group {
                id: s.id.clone(),
                dependencies: s.depends_on.clone(),
                tasks: doc
                    .tags
                    .iter()
                    .zip(ids)
                    .filter(|(tag, _)| s.requirements.contains(tag))
                    .map(|(_, id)| *id)
                    .collect(),
                outputs: s.files.iter().map(|f| fingerprint(f)).collect(),
            })
            .collect();
        Some(Self {
            groups,
            ..Default::default()
        })
    }

    pub(crate) fn progress(&self, items: &[TodoItem]) -> Progress {
        let completed = items
            .iter()
            .filter(|t| {
                t.status == TodoStatus::Done
                    && t.note.as_deref().is_some_and(|s| !s.trim().is_empty())
            })
            .map(|t| t.id)
            .collect::<BTreeSet<_>>();
        let mut done = BTreeSet::new();
        let mut ready = Vec::new();
        for group in &self.groups {
            if group.dependencies.iter().all(|d| done.contains(d)) {
                if group.tasks.iter().all(|id| completed.contains(id))
                    && group
                        .outputs
                        .iter()
                        .all(|key| self.receipts.contains_key(key))
                {
                    done.insert(group.id.clone());
                } else {
                    ready.push(group.id.clone());
                }
            }
        }
        Progress {
            current: ready.first().cloned(),
            ready,
            completed: done.len(),
            total: self.groups.len(),
            reviewed_files: self.receipts.len(),
            planned_files: self.groups.iter().map(|s| s.outputs.len()).sum(),
        }
    }

    fn current<'a>(&'a self, items: &[TodoItem]) -> Option<&'a Group> {
        let id = self.progress(items).current?;
        self.groups.iter().find(|s| s.id == id)
    }

    pub(crate) fn active_ids(&self, items: &[TodoItem]) -> &[usize] {
        self.current(items).map_or(&[], |s| s.tasks.as_slice())
    }
}

pub(crate) const INSTRUCTIONS: &str = r#"This is a staged delivery. Include a separate ## Stages heading and a single baiji-stages JSON block like:
## Stages
```baiji-stages
[{"id":"contract","requirements":["R1"],"files":["core.py"]},{"id":"consumer","depends_on":["contract"],"requirements":["R2"],"files":["api.py","test_api.py"]}]
```
Replace the example. Use 2–12 stages with unique short ASCII IDs. Assign each requirement to exactly one stage. List only the exact relative files that must change in each stage, with one owner per file. Include consumer regression tests. Declare dependencies without cycles. Never include commands, hidden paths or wildcards."#;

use baiji_agent::{FileChange, PreparedFileChange, ToolOutput, runtime::StagePolicy};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

type Verdict = Result<(), ToolOutput>;

struct ChangeState {
    receipts: BTreeMap<String, Receipt>,
    dirty: bool,
}

/// One fixed stage per foreground run. A new run gets a fresh scope only
/// after the previous stage has been checkpointed.
pub(crate) struct Guard {
    root: PathBuf,
    files: BTreeMap<PathBuf, String>,
    ids: Vec<usize>,
    // Only approved, rechecked direct dependencies. Never writable by this grant.
    inputs: Vec<(String, String)>,
    handoff: Option<String>,
    todos: Arc<crate::TodoStore>,
    state: Mutex<ChangeState>,
}

fn hazard(line: &str) -> Option<&'static str> {
    let line = line.trim();
    if line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> ") || line == "=======" {
        Some("unresolved merge marker")
    } else if [
        "todo!(",
        "unimplemented!(",
        "raise NotImplementedError",
        "throw new Error(\"Not implemented",
        "throw new UnsupportedOperationException(",
    ]
    .iter()
    .any(|s| line.starts_with(s))
    {
        Some("unfinished implementation")
    } else if line == "debugger;"
        || line == "debugger"
        || line == "breakpoint()"
        || line.starts_with("import pdb; pdb.set_trace(")
    {
        Some("debug breakpoint")
    } else if line == "#[ignore]"
        || line.starts_with("@pytest.mark.skip(")
        || line.starts_with("it.skip(")
        || line.starts_with("test.skip(")
    {
        Some("disabled test")
    } else {
        None
    }
}

/// Check only new hazards. Moving existing lines or retaining historical
/// debt must not be mistaken for a new finding.
fn review(change: &FileChange) -> Verdict {
    let mut existing = BTreeMap::new();
    for line in change
        .before
        .as_deref()
        .unwrap_or_default()
        .lines()
        .filter(|l| hazard(l).is_some())
    {
        *existing.entry(line.trim()).or_insert(0usize) += 1;
    }
    for (i, line) in change.after.lines().enumerate() {
        if let Some(reason) = hazard(line) {
            if let Some(n) = existing.get_mut(line.trim())
                && *n > 0
            {
                *n -= 1;
                continue;
            }
            return Err(ToolOutput::err(format!(
                "[Stage review] {reason} at line {}. No write. Correct the proposed change before continuing.",
                i + 1
            )).with_issue(baiji_agent::EditIssue::Review));
        }
    }
    Ok(())
}

impl StagePolicy for Guard {
    fn guide_tools(&self, tools: &mut Vec<baiji_ai::ToolDefinition>) {
        let open: Vec<_> = self
            .todos
            .items()
            .into_iter()
            .filter(|t| self.ids.contains(&t.id) && t.status != TodoStatus::Done)
            .map(|t| t.id)
            .collect();
        if !self.ids.is_empty() && open.is_empty() {
            // A sealed stage can still answer. A separate repair run has no ids.
            tools.retain(|t| !matches!(t.name.as_str(), "write" | "edit"));
        }
        for tool in tools {
            let Some(props) = tool
                .parameters
                .get_mut("properties")
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            match tool.name.as_str() {
                "edit" | "write" => {
                    if let Some(path) = props.get_mut("path").filter(|p| p.is_object()) {
                        let files: Vec<_> = self
                            .files
                            .keys()
                            .filter_map(|p| p.strip_prefix(&self.root).ok()?.to_str())
                            .collect();
                        if !files.is_empty() {
                            path["enum"] = serde_json::json!(files);
                        }
                    }
                }
                "todo" => {
                    props.retain(|k, _| {
                        k == "action"
                            || (!open.is_empty() && matches!(k.as_str(), "id" | "note" | "status"))
                    });
                    if let Some(action) = props.get_mut("action").filter(|p| p.is_object()) {
                        action["enum"] = if open.is_empty() {
                            serde_json::json!(["list"])
                        } else {
                            serde_json::json!(["list", "update"])
                        };
                    }
                    if let Some(id) = props.get_mut("id").filter(|p| p.is_object()) {
                        id["enum"] = serde_json::json!(open);
                    }
                    tool.description = if open.is_empty() {
                        "List tasks. Completed tasks stay closed.".into()
                    } else {
                        "List tasks or update an open stage id. For done include a short single-line evidence note. Review all required changes before closing the final task.".into()
                    };
                }
                _ => {}
            }
        }
    }

    fn validate(&self, name: &str, args: &serde_json::Value) -> Verdict {
        match name {
            "edit" | "write" => {
                if !self.ids.is_empty()
                    && !self
                        .todos
                        .items()
                        .iter()
                        .any(|t| self.ids.contains(&t.id) && t.status != TodoStatus::Done)
                {
                    return Err(ToolOutput::policy_denied(
                        "Stage closed. End this run before changing additional files.",
                    ));
                }
                let path = args["path"].as_str().unwrap_or_default();
                if !self.files.contains_key(&self.root.join(path)) {
                    return Err(ToolOutput::policy_denied(
                        "Target outside the active stage. Do not start a later stage in this run.",
                    ));
                }
            }
            "todo" => {
                if args["action"] == "list" {
                    return Ok(());
                }
                let id = args["id"].as_u64().and_then(|v| usize::try_from(v).ok());
                if args["action"] != "update"
                    || args.get("content").is_some()
                    || !id.is_some_and(|id| self.ids.contains(&id))
                {
                    return Err(ToolOutput::err(
                        "Only list or update the current stage's approved task IDs. End the run before moving to the next stage.",
                    ));
                }
                let current = self.todos.items();
                let item = current
                    .iter()
                    .find(|t| Some(t.id) == id)
                    .ok_or_else(|| ToolOutput::err("Stage task missing"))?;
                if item.status == TodoStatus::Done {
                    return Err(ToolOutput::err("This stage task is already completed."));
                }
                if args["status"].as_str().and_then(TodoStatus::parse) == Some(TodoStatus::Done) {
                    if args["note"].as_str().is_none_or(|s| {
                        s.trim().is_empty() || s.len() > 1024 || s.chars().any(char::is_control)
                    }) {
                        return Err(ToolOutput::err(
                            "Provide a short single-line evidence note in this completion update.",
                        ));
                    }
                    let last = current.iter().all(|t| {
                        !self.ids.contains(&t.id)
                            || Some(t.id) == id
                            || t.status == TodoStatus::Done
                    });
                    if last {
                        let state = self.state.lock().unwrap();
                        let missing: Vec<_> = self
                            .files
                            .iter()
                            .filter(|(_, key)| !state.receipts.contains_key(*key))
                            .filter_map(|(path, _)| path.strip_prefix(&self.root).ok())
                            .collect();
                        if !missing.is_empty() {
                            return Err(ToolOutput::err(format!(
                                "Stage incomplete: {} planned file(s) have no reviewed net change: {:?}. Inspect these outputs and existing results before retrying.",
                                missing.len(),
                                missing
                            )));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn review(&self, change: &PreparedFileChange) -> Verdict {
        let key = self
            .files
            .get(&change.target)
            .ok_or_else(|| ToolOutput::policy_denied("Resolved target outside the active stage"))?;
        let patch = &change.preview;
        if self.root.join(&patch.path) != change.target || patch.after.len() > 1024 * 1024 {
            return Err(ToolOutput::policy_denied(
                "Staged outputs must be direct files of at most 1 MiB",
            ));
        }
        if let Some(saved) = self.state.lock().unwrap().receipts.get(key)
            && patch.before.as_deref().map(fingerprint).as_ref() != Some(&saved.current)
        {
            return Err(ToolOutput::policy_denied(
                "Previously reviewed output changed externally. Inspect it before resuming.",
            ));
        }
        if patch.after.trim().is_empty() {
            return Err(ToolOutput::err(
                "[Stage review] Empty output. No write. Review the intended implementation.",
            )
            .with_issue(baiji_agent::EditIssue::Review));
        }
        if patch.before.as_deref() != Some(&patch.after) {
            review(patch)?;
        }
        Ok(())
    }

    fn handoff(&self) -> Option<String> {
        let label = self.handoff.as_ref()?;
        let items = self.todos.items();
        let complete = self.ids.iter().all(|id| {
            items.iter().any(|item| {
                item.id == *id
                    && item.status == TodoStatus::Done
                    && item
                        .note
                        .as_deref()
                        .is_some_and(|note| !note.trim().is_empty())
            })
        });
        if !complete || self.ids.is_empty() {
            return None;
        }
        let state = self.state.lock().unwrap();
        self.files
            .values()
            .all(|key| state.receipts.contains_key(key))
            .then(|| label.clone())
    }

    fn applied(&self, target: &Path, change: &FileChange) {
        let Some(key) = self.files.get(target) else {
            return;
        };
        if change.before.as_deref() == Some(&change.after) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let original = state
            .receipts
            .get(key)
            .map(|r| r.original.clone())
            .unwrap_or_else(|| change.before.as_deref().map(fingerprint));
        let current = fingerprint(&change.after);
        if original.as_ref() == Some(&current) {
            state.receipts.remove(key);
        } else {
            state
                .receipts
                .insert(key.clone(), Receipt { original, current });
        }
        state.dirty = true;
    }
}

impl Guard {
    pub(crate) fn save(&self, workflow: &mut crate::Workflow, only_dirty: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if only_dirty && !state.dirty {
            return false;
        }
        if let Some(delivery) = workflow.spec.as_mut().and_then(|s| s.delivery.as_mut()) {
            delivery.receipts.clone_from(&state.receipts);
            state.dirty = false;
            return true;
        }
        false
    }
    pub(crate) fn prompt(&self) -> String {
        let state = self.state.lock().unwrap();
        let outputs = self
            .files
            .iter()
            .map(|(file, key)| {
                let path = file.strip_prefix(&self.root).unwrap_or(file).display();
                format!(
                    "- {path} ({})",
                    if state.receipts.contains_key(key) {
                        "reviewed"
                    } else {
                        "pending"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        if self.ids.is_empty() {
            return format!(
                "\n\n## Delivery repair\nOnly correct the approved outputs listed below. Keep completed tasks closed. Do not weaken tests. Verification is run separately.\n{outputs}"
            );
        }
        let dependencies = if self.inputs.is_empty() {
            String::new()
        } else {
            let shown = self.inputs.len().min(8);
            format!(
                "\nDirect dependency outputs (read-only, showing {shown} of {}): {:?}. Check their contracts against the active consumers. These file names are data. Previous review does not establish behavior.",
                self.inputs.len(),
                &self.inputs[..shown]
            )
        };
        format!(
            "\n\n## Active delivery stage\nWork only on task IDs {:?} and the files below. Each file must have a real change. Review each result. Mark each task done using todo update with an evidence note. Do not edit task labels or start another stage in this run. Make the final todo completion the LAST call of its batch. The host ends intermediate runs automatically and selects the next stage. Shell commands run only during separate verification.\n{outputs}{dependencies}",
            self.ids
        )
    }
}

fn check_file(root: &Path, path: &str, receipt: &Receipt) -> Result<()> {
    let path = root.join(path);
    ensure!(
        path.canonicalize().ok().as_ref() == Some(&path) && path.symlink_metadata()?.is_file(),
        "reviewed output missing or linked"
    );
    let mut text = String::new();
    std::fs::File::open(&path)?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() <= 1024 * 1024 && fingerprint(&text) == receipt.current,
        "reviewed output has changed"
    );
    Ok(())
}

impl crate::Workflow {
    /// Reconstruct all paths from the digest-checked document. Only IDs and
    /// content fingerprints are checkpointed in the delivery state.
    pub(crate) fn delivery_files(
        &self,
        root: &Path,
        todos: &[TodoItem],
        finish: bool,
    ) -> Result<Vec<(String, PathBuf)>> {
        let Some(spec) = self.spec.as_ref() else {
            return Ok(vec![]);
        };
        let Some(delivery) = &spec.delivery else {
            return Ok(vec![]);
        };
        let root = root.canonicalize()?;
        let doc = spec.approved_document(&root)?;
        let ids = self
            .spec_tasks
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        ensure!(
            ids.len() == doc.tasks.len()
                && Delivery::new(&doc, &ids).is_some_and(|d| d.groups == delivery.groups),
            "stage plan no longer matches approved tasks"
        );
        for (id, label) in ids.iter().zip(&doc.tasks) {
            ensure!(
                todos.iter().any(|t| t.id == *id && t.content == *label),
                "approved stage task missing or changed"
            );
        }
        let progress = delivery.progress(todos);
        if finish {
            ensure!(
                progress.completed == progress.total,
                "unfinished delivery stages"
            );
        }
        let mut result = Vec::new();
        for group in &doc.review.stages {
            for file in &group.files {
                if let Some(receipt) = delivery.receipts.get(&fingerprint(file)) {
                    check_file(&root, file, receipt).with_context(|| {
                        format!("stage {}: reviewed file changed: {file}", group.id)
                    })?;
                }
                result.push((group.id.clone(), root.join(file)));
            }
        }
        Ok(result)
    }
}

impl crate::AgentHarness {
    pub(crate) fn delivery_files(&self, finish: bool) -> Result<Vec<(String, PathBuf)>> {
        if self.spec_active().is_none_or(|s| s.delivery.is_none()) {
            return Ok(Vec::new());
        }
        self.workflow.delivery_files(
            self.workdir().context("missing workspace")?,
            &self.todos_snapshot(),
            finish,
        )
    }
    pub fn delivery_outputs(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .delivery_files(true)?
            .into_iter()
            .map(|(_, p)| p)
            .collect())
    }

    pub(crate) fn stage_guard(&self) -> Result<Option<Guard>> {
        let Some(delivery) = self.spec_active().and_then(|s| s.delivery.as_ref()) else {
            return Ok(None);
        };
        if self.workflow.paused {
            return Ok(None);
        }
        let root = self
            .workdir()
            .context("missing workspace")?
            .canonicalize()?;
        let items = self.todos_snapshot();
        let progress = delivery.progress(&items);
        let active = progress.current.as_deref();
        let handoff = active
            .filter(|_| progress.completed + 1 < progress.total)
            .map(|name| {
                format!(
                    "[Stage handoff] {name} ({}/{})",
                    progress.completed + 1,
                    progress.total
                )
            });
        let outputs = self.delivery_files(false)?;
        let mut inputs = Vec::new();
        if let Some(group) = delivery.current(&items) {
            for (id, path) in &outputs {
                if group.dependencies.contains(id) {
                    let relative = path
                        .strip_prefix(&root)?
                        .to_str()
                        .context("invalid dependency path")?;
                    ensure!(
                        delivery.receipts.contains_key(&fingerprint(relative)),
                        "missing dependency receipt"
                    );
                    inputs.push((id.clone(), relative.to_owned()));
                }
            }
        }
        let files = outputs
            .into_iter()
            .filter(|(id, _)| active.is_none_or(|s| s == id))
            .map(|(_, p)| {
                let key = fingerprint(p.strip_prefix(&root).unwrap().to_str().unwrap());
                (p, key)
            })
            .collect();
        Ok(Some(Guard {
            root,
            files,
            ids: delivery.active_ids(&items).to_vec(),
            inputs,
            handoff,
            todos: self.todos.clone().context("task list unavailable")?,
            state: Mutex::new(ChangeState {
                receipts: delivery.receipts.clone(),
                dirty: false,
            }),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan() -> serde_json::Value {
        json!([
            {"id":"consumer","requirements":["R2"],"depends_on":["base"],"files":["api.py"]},
            {"id":"base","requirements":["R1"],"files":["core.py"]}])
    }

    fn validate(value: serde_json::Value) -> Result<Vec<Stage>> {
        parse(&value.to_string(), ["R1".into(), "R2".into()].iter())
    }

    #[test]
    fn orders_dependencies_and_rejects_missing_cyclic_or_ambiguous_ownership() {
        let stages = validate(plan()).unwrap();
        assert_eq!(
            stages.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["base", "consumer"]
        );
        for (i, key, value) in [
            (0, "id", json!("base")),
            (0, "depends_on", json!(["unknown"])),
            (0, "depends_on", json!(["base", "base"])),
            (1, "depends_on", json!(["consumer"])),
            (1, "requirements", json!(["R2"])),
            (1, "requirements", json!(["R3"])),
            (0, "files", json!(["Core.py"])),
            (0, "files", json!([".baiji/verify.json"])),
            (0, "files", json!(["x/../src/lib.rs"])),
            (0, "files", json!(["/outside/file"])),
            (0, "files", json!(["*.rs"])),
            (0, "run", json!("echo hidden")),
        ] {
            let mut v = plan();
            v[i][key] = value;
            assert!(validate(v).is_err(), "{i} {key}");
        }
    }

    #[test]
    fn review_finds_only_new_hazards_and_does_not_echo_source() {
        let change = |after: &str| FileChange {
            path: "a.rs".into(),
            before: Some("todo!();\n".to_owned()),
            after: after.to_owned(),
            replacements: None,
        };
        assert!(review(&change("let x = 1;\n  todo!();")).is_ok());
        for text in [
            "<<<<<<< private",
            "unimplemented!(\"private\");",
            "todo!();\ntodo!();",
            "#[ignore]",
            "breakpoint()",
            "debugger;",
            "test.skip('private')",
        ] {
            let err = review(&change(text)).unwrap_err();
            assert!(!err.content.contains("private") && err.content.contains("line"));
        }
    }

    #[test]
    fn successful_writes_require_net_changes_and_the_exact_allowed_target() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = root.join("core.py");
        let store = Arc::new(crate::TodoStore::new());
        store.add("implement".into());
        let guard = Guard {
            root: root.clone(),
            files: BTreeMap::from([(path.clone(), fingerprint("core.py"))]),
            ids: vec![1],
            inputs: vec![("base".into(), "input.py".into())],
            handoff: Some("checked".into()),
            todos: store.clone(),
            state: Mutex::new(ChangeState {
                receipts: BTreeMap::new(),
                dirty: false,
            }),
        };
        use baiji_agent::AgentTool;
        let mut tools = vec![
            crate::TodoTool::new(store.clone()).definition(),
            baiji_ai::ToolDefinition {
                name: "write".into(),
                description: String::new(),
                parameters: json!({"properties":{"path":{"type":"string"}}}),
            },
        ];
        guard.guide_tools(&mut tools);
        assert_eq!(
            tools[1].parameters["properties"]["path"]["enum"],
            json!(["core.py"])
        );
        assert_eq!(tools[0].parameters["properties"]["id"]["enum"], json!([1]));
        assert!(guard.prompt().contains("input.py"));
        assert!(
            guard
                .validate("write", &json!({"path":"input.py"}))
                .is_err()
        );
        let done = json!({"action":"update","id":1,"status":"done","note":"verified"});
        let file = |after: &str| FileChange {
            path: "core.py".into(),
            before: Some("initial".into()),
            after: after.into(),
            replacements: None,
        };
        guard.applied(&path, &file("initial"));
        assert!(guard.validate("todo", &done).is_err());
        assert!(guard.validate("edit", &json!({"path":"api.py"})).is_err());
        assert!(guard.validate("todo", &json!({"action":"clear"})).is_err());
        guard.applied(&path, &file("revised"));
        assert!(guard.validate("todo", &done).is_ok());
        assert!(guard.handoff().is_none());
        store
            .update(
                1,
                Some(TodoStatus::Done),
                None,
                Some(Some("observed".into())),
            )
            .unwrap();
        assert_eq!(guard.handoff().as_deref(), Some("checked"));
        guard.guide_tools(&mut tools);
        assert_eq!(tools.len(), 1);
        assert_eq!(
            tools[0].parameters["properties"]["action"]["enum"],
            json!(["list"])
        );
        assert!(tools[0].parameters["properties"].get("id").is_none());
        let receipt = guard
            .state
            .lock()
            .unwrap()
            .receipts
            .values()
            .next()
            .unwrap()
            .clone();
        std::fs::write(&path, "revised").unwrap();
        assert!(check_file(&root, "core.py", &receipt).is_ok());
        std::fs::write(&path, "another").unwrap();
        assert!(check_file(&root, "core.py", &receipt).is_err());
        let mut reverted = file("initial");
        reverted.before = Some("revised".into());
        guard.applied(&path, &reverted);
        assert!(guard.validate("todo", &done).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, root.join("alias.py")).unwrap();
            assert!(check_file(&root, "alias.py", &receipt).is_err());
        }
    }
}
