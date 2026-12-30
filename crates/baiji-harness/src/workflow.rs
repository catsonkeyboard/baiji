//! 规格草稿、任务清单、目标和专家模式。工作流按会话隔离，规格文件属于工作目录。
use crate::{AgentHarness, TaskStatus, TodoItem, TodoStatus};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;

/// Recoverable fields only. A spec path is always derived from the current workspace.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) spec: Option<ActiveSpec>,
    #[serde(skip_serializing_if = "HashSet::is_empty")]
    pub(crate) spec_tasks: HashSet<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) goal: Option<String>,
    pub(crate) experts: bool,
    pub(crate) status: TaskStatus,
    pub(crate) last_todo_id: usize,
    pub(crate) turns: u32,
    pub(crate) tokens: u64,
    pub(crate) estimated: bool,
    pub(crate) stagnant_runs: u32,
    /// Fingerprints of requested targets, never paths, arguments or diagnostics.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) unresolved_edits: std::collections::BTreeSet<String>,
    #[serde(skip)]
    pub(crate) resuming: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<crate::TaskBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification: Option<crate::VerificationSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) verification_history: Vec<crate::VerificationSummary>,
    #[serde(skip)]
    pub(crate) paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSpec {
    pub slug: String,
    pub phase: SpecPhase,
    #[serde(skip)]
    pub path: PathBuf,
    pub description: String,
    #[serde(default)]
    pub structured: bool,
    #[serde(default)]
    pub staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) delivery: Option<crate::delivery::Delivery>,
    /// Last reviewed bytes in the current interactive session only.
    #[serde(skip)]
    reviewed: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecPhase {
    Draft,
    Implement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecApproval {
    NoDraft,
    NoTasks,
    AlreadyComplete,
    AlreadyApproved,
    Approved(String),
}

/// 保留原有前三个词规则，也支持没有空格的中文。超长或纯标点描述追加稳定摘要。
fn spec_slug(description: &str) -> String {
    let mut name = String::new();
    let mut separator = false;
    for word in description.split_whitespace().take(3) {
        for c in word.chars() {
            if c.is_alphanumeric() {
                if separator && !name.is_empty() {
                    name.push('-');
                }
                name.push(c.to_ascii_lowercase());
                separator = false;
            } else {
                separator = true;
            }
        }
        separator = true;
    }
    if name.is_empty() || name.len() > 240 {
        name.truncate(name.floor_char_boundary(220));
        let prefix = if name.is_empty() {
            "spec"
        } else {
            name.as_str()
        };
        let digest = format!("{:x}", Sha256::digest(description.as_bytes()));
        return format!("{prefix}-{}", &digest[..12]);
    }
    name
}

pub(crate) fn valid_slug(slug: &str) -> bool {
    !slug.trim().is_empty()
        && !matches!(slug, "." | "..")
        && !slug.contains(['/', '\\', ':'])
        && !slug.chars().any(char::is_control)
        && slug.len() <= 252
}

impl ActiveSpec {
    pub(crate) fn approved_document(
        &self,
        root: &std::path::Path,
    ) -> Result<crate::design::Document> {
        anyhow::ensure!(
            valid_slug(&self.slug)
                && self.phase == SpecPhase::Implement
                && self.structured
                && self.staged,
            "invalid delivery specification"
        );
        let path = root.join(".baiji/specs").join(format!("{}.md", self.slug));
        anyhow::ensure!(path.canonicalize()? == path, "linked design");
        let content = read_spec(&path)?;
        anyhow::ensure!(
            self.digest.as_ref() == Some(&digest(&content)),
            "approved design changed"
        );
        crate::design::parse(&content, true)
    }
}

pub(crate) fn digest(content: &str) -> String {
    format!("{:x}", Sha256::digest(content.as_bytes()))
}

pub(crate) fn read_spec(path: &std::path::Path) -> Result<String> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path)?;
    const LIMIT: u64 = 1024 * 1024;
    anyhow::ensure!(meta.is_file() && meta.len() <= LIMIT, "invalid spec file");
    let mut content = String::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut content)?;
    anyhow::ensure!(
        content.len() as u64 <= LIMIT && !content.contains('\0'),
        "invalid spec content"
    );
    Ok(content)
}

impl AgentHarness {
    // ---- 工作流模式（spec / goal / experts）----

    /// spec 目录（默认项目 .baiji/specs）
    pub fn set_spec_dir(&mut self, dir: impl Into<PathBuf>) {
        self.spec_dir = Some(dir.into());
        self.rebind_spec();
    }

    pub(crate) fn rebind_spec(&mut self) {
        let dir = self.spec_directory();
        if let Some(spec) = &mut self.workflow.spec {
            spec.path = match dir {
                Ok(root) if valid_slug(&spec.slug) => root.join(format!("{}.md", spec.slug)),
                _ => PathBuf::new(),
            };
        }
    }

    pub fn spec_content(&self) -> Result<String> {
        let spec = self
            .workflow
            .spec
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no active spec"))?;
        anyhow::ensure!(valid_slug(&spec.slug), "invalid spec name");
        let dir = self.spec_directory()?;
        let path = dir.join(format!("{}.md", spec.slug));
        if let Some(workdir) = self.workdir() {
            let root = workdir.canonicalize()?;
            let actual = dir.canonicalize()?;
            anyhow::ensure!(
                actual.starts_with(&root)
                    && (!spec.structured || actual == root.join(".baiji/specs")),
                "invalid workspace spec directory"
            );
        }
        read_spec(&path)
    }

    pub fn preview_spec(&mut self) -> Result<String> {
        let content = self.spec_content()?;
        if let Some(spec) = self.workflow.spec.as_mut().filter(|s| s.structured) {
            spec.reviewed = Some(digest(&content));
        }
        Ok(content)
    }

    /// Explicitly resume only a structured draft that still needs a decision.
    pub fn clarify_spec(&mut self, answer: &str) -> Result<String> {
        self.ensure_writable()?;
        self.session
            .meta
            .check_project(self.workspace_project.as_deref())?;
        anyhow::ensure!(
            !self.plan_mode()
                && !answer.trim().is_empty()
                && self.workflow.status != TaskStatus::Cancelled
                && self
                    .spec_active()
                    .is_some_and(|s| s.structured && s.phase == SpecPhase::Draft),
            "choose an open structured draft and provide an answer"
        );
        let text = self.spec_content()?;
        anyhow::ensure!(
            crate::design::parse(&text, true)
                .is_err_and(|e| e.is::<crate::design::PendingQuestions>()),
            "no open design questions"
        );
        let _lock = self
            .store
            .lock(&self.session.meta.id, Some(self.log_revision))?;
        let spec = self.workflow.spec.as_mut().unwrap();
        spec.reviewed = None;
        let slug = &spec.slug;
        self.workflow.paused = false;
        self.workflow.status = TaskStatus::Pending;
        self.workflow.blocker = None;
        Ok(format!(
            "Revise only the existing design draft. Read and update the relative path .baiji/specs/{slug}.md. Use available context first and inspect only what remains necessary. User clarification:\n{}",
            answer.trim()
        ))
    }

    pub fn review_spec(&mut self) -> Result<crate::design::Review> {
        let content = self.spec_content()?;
        let spec = self
            .workflow
            .spec
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no active spec"))?;
        let review = crate::design::parse(&content, spec.structured)?.review;
        anyhow::ensure!(
            !spec.staged || !review.stages.is_empty(),
            "missing required Stages section"
        );
        if spec.structured {
            spec.reviewed = Some(review.digest.clone());
        }
        Ok(review)
    }

    pub fn workflow_paused(&self) -> bool {
        self.workflow.paused
    }

    /// Only the digest-checked implementation can supply test inputs.
    pub fn approved_cases(&self) -> Result<Vec<crate::design::Case>> {
        if !self
            .spec_active()
            .is_some_and(|s| s.structured && s.phase == SpecPhase::Implement)
        {
            return Ok(Vec::new());
        }
        Ok(crate::design::parse(&self.checked_spec()?, true)?.cases)
    }

    pub(crate) fn checked_spec(&self) -> Result<String> {
        let content = self.spec_content()?;
        anyhow::ensure!(
            self.workflow.spec.as_ref().and_then(|s| s.digest.as_ref()) == Some(&digest(&content)),
            "approved specification changed; review with /spec show before reapproving"
        );
        Ok(content)
    }

    fn spec_directory(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.spec_dir {
            return Ok(dir.clone());
        }
        let root = match self.workdir() {
            Some(dir) => dir.to_owned(),
            None => std::env::current_dir()?,
        };
        Ok(root.join(".baiji/specs"))
    }

    pub fn draft_spec(&mut self, description: &str) -> Result<String> {
        anyhow::ensure!(!description.trim().is_empty(), "missing spec description");
        let slug = spec_slug(description);
        self.spec_start(&slug, description)?;
        Ok(slug)
    }

    /// 开始 spec 草稿阶段：`<slug>.md` 由模型起草（软约束：只写这个文件）
    pub fn spec_start(&mut self, slug: &str, description: &str) -> Result<PathBuf> {
        self.start_spec_mode(slug, description, false, false)
    }

    pub fn draft_design(&mut self, description: &str) -> Result<String> {
        self.draft_delivery(description, false)
    }

    pub fn draft_delivery(&mut self, description: &str, staged: bool) -> Result<String> {
        anyhow::ensure!(!description.trim().is_empty(), "missing design description");
        let base = spec_slug(description);
        let mut slug = base.clone();
        let dir = self.spec_directory()?;
        for n in 2..=1000 {
            if !dir.join(format!("{slug}.md")).try_exists()? {
                break;
            }
            slug = format!("{base}-{n}");
        }
        anyhow::ensure!(
            !dir.join(format!("{slug}.md")).try_exists()?,
            "design name already taken"
        );
        self.start_spec_mode(&slug, description, true, staged)?;
        Ok(slug)
    }

    fn start_spec_mode(
        &mut self,
        slug: &str,
        description: &str,
        structured: bool,
        staged: bool,
    ) -> Result<PathBuf> {
        self.ensure_writable()?;
        anyhow::ensure!(valid_slug(slug), "invalid spec name");
        let dir = self.spec_directory()?;
        if let Some(workdir) = self.workdir() {
            let ancestor = dir
                .ancestors()
                .find(|d| d.exists())
                .ok_or_else(|| anyhow::anyhow!("missing spec parent"))?;
            anyhow::ensure!(
                ancestor
                    .canonicalize()?
                    .starts_with(workdir.canonicalize()?),
                "spec directory outside workspace"
            );
        }
        if structured && let Some(root) = self.workdir() {
            anyhow::ensure!(
                !root.join(".baiji").is_symlink() && !dir.is_symlink(),
                "linked design directory"
            );
        }
        std::fs::create_dir_all(&dir)?;
        if structured && let Some(root) = self.workdir() {
            anyhow::ensure!(
                dir.canonicalize()? == root.canonicalize()?.join(".baiji/specs"),
                "structured designs require the workspace spec directory"
            );
        }
        let path = dir.join(format!("{slug}.md"));
        if structured {
            anyhow::ensure!(!path.is_symlink(), "linked design draft");
        }
        let mut next = self.workflow.clone();
        next.spec_tasks.clear();
        if next.status == TaskStatus::Cancelled {
            next.goal = None;
        }
        next.unresolved_edits.clear();
        next.spec = Some(ActiveSpec {
            slug: slug.into(),
            phase: SpecPhase::Draft,
            path: path.clone(),
            description: description.into(),
            structured,
            staged,
            delivery: None,
            reviewed: None,
            digest: None,
        });
        next.status = TaskStatus::Pending;
        next.blocker = None;
        next.paused = false;
        next.retire_verification();
        self.save_workflow(next, None)?;
        Ok(path)
    }

    pub fn spec_active(&self) -> Option<&ActiveSpec> {
        self.workflow.spec.as_ref()
    }

    /// 批准 spec：进入实施阶段；Tasks 复选框种子进 todo 清单
    pub fn spec_approve(&mut self) -> Result<bool> {
        Ok(matches!(self.spec_approval()?, SpecApproval::Approved(_)))
    }

    /// 只允许草稿进入实施阶段。重复批准不能重建待办，也不能重复触发实施。
    pub fn spec_approval(&mut self) -> Result<SpecApproval> {
        self.approve_checked(None)
    }

    pub fn approve_checked(&mut self, reviewed: Option<&str>) -> Result<SpecApproval> {
        self.ensure_writable()?;
        anyhow::ensure!(
            !self.plan_mode(),
            "cannot approve a specification in read-only mode"
        );
        anyhow::ensure!(
            self.workflow.status != TaskStatus::Cancelled,
            "task cancelled; start a new specification"
        );
        let Some(spec) = self.workflow.spec.as_ref() else {
            return Ok(SpecApproval::NoDraft);
        };
        let content = match self.spec_content() {
            Ok(text) => text,
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(SpecApproval::NoTasks);
            }
            Err(err) => return Err(err),
        };
        let hash = digest(&content);
        if let Some(expected) = reviewed.or(spec.reviewed.as_deref()) {
            anyhow::ensure!(
                spec.structured && hash == expected,
                "design changed or not structured; review the current file again"
            );
        }
        if spec.phase == SpecPhase::Implement && spec.digest.as_ref() == Some(&hash) {
            return Ok(SpecApproval::AlreadyApproved);
        }
        let slug = spec.slug.clone();
        // 读实时清单，保留尚未写入上一份快照的进度。新任务先在副本中合并。
        let mut items = self
            .todos
            .as_ref()
            .map(|todos| todos.items())
            .unwrap_or_else(|| self.session.todos.clone());
        let existing: HashSet<String> = items
            .iter()
            .map(|item| item.content.trim().to_owned())
            .collect();
        let mut last_id = items
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap_or(0)
            .max(self.workflow.last_todo_id);
        let document = crate::design::parse(&content, spec.structured)?;
        anyhow::ensure!(
            !spec.staged || !document.review.stages.is_empty(),
            "missing required Stages section"
        );
        let names = document
            .tasks
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let initial_id = last_id;
        for task in &document.tasks {
            if !spec.structured && existing.contains(task.as_str()) {
                continue;
            }
            last_id = last_id
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("todo ID overflow"))?;
            items.push(TodoItem {
                parent_id: None,
                id: last_id,
                content: task.to_owned(),
                status: TodoStatus::Pending,
                note: None,
            });
        }
        if names.is_empty() {
            return Ok(SpecApproval::NoTasks);
        }
        let ids: HashSet<_> = items
            .iter()
            .filter(|item| {
                if spec.structured {
                    item.id > initial_id
                } else {
                    names.contains(item.content.trim())
                }
            })
            .map(|item| item.id)
            .collect();
        anyhow::ensure!(
            !items
                .iter()
                .any(|t| t.parent_id.is_some_and(|parent| ids.contains(&parent))
                    && t.status != TodoStatus::Done
                    && !ids.contains(&t.id)),
            "an approved task has unfinished children outside the spec; resolve them before approving"
        );
        if !items
            .iter()
            .any(|item| ids.contains(&item.id) && item.status != TodoStatus::Done)
        {
            return Ok(SpecApproval::AlreadyComplete);
        }
        let mut next = self.workflow.clone();
        let approved = next.spec.as_mut().unwrap();
        approved.phase = SpecPhase::Implement;
        approved.digest = Some(hash);
        let mut ordered = ids.iter().copied().collect::<Vec<_>>();
        ordered.sort_unstable();
        approved.delivery = crate::delivery::Delivery::new(&document, &ordered);
        approved.staged = approved.delivery.is_some();
        next.spec_tasks = ids;
        next.last_todo_id = last_id;
        next.status = TaskStatus::Pending;
        next.paused = false;
        next.retire_verification();
        next.blocker = None;
        self.save_workflow(next, Some(items))?;
        Ok(SpecApproval::Approved(slug))
    }

    /// 起草阶段停下来等待批准。实施阶段不能因不属于当前规格的旧待办而继续执行。
    pub fn has_continuation_work(&self) -> bool {
        if self.workflow.paused {
            return false;
        }
        match self.spec_active() {
            None => self.has_open_todos(),
            Some(spec) => {
                spec.phase == SpecPhase::Implement
                    && self.todos_snapshot().iter().any(|item| {
                        item.status != TodoStatus::Done
                            && self.workflow.spec_tasks.contains(&item.id)
                    })
            }
        }
    }

    /// 结束 spec（done/off 均清除活跃状态；文件保留）
    pub fn spec_end(&mut self) -> Result<()> {
        let mut next = self.workflow.clone();
        next.spec = None;
        next.spec_tasks.clear();
        if next.status == TaskStatus::Cancelled {
            return self.save_workflow(next, None);
        }
        next.paused &= next.goal.is_some();
        next.status = if next.goal.is_some() {
            TaskStatus::Pending
        } else {
            TaskStatus::Idle
        };
        next.blocker = None;
        self.save_workflow(next, None)
    }

    /// 列出 spec 目录的文件名
    pub fn spec_list(&self) -> Vec<String> {
        let Ok(dir) = self.spec_directory() else {
            return Vec::new();
        };
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }

    /// goal 模式：目标注入系统提示 + 自动接力持续到目标完成
    pub fn goal_set(&mut self, objective: &str) -> Result<()> {
        anyhow::ensure!(!objective.trim().is_empty(), "missing goal");
        let mut next = self.workflow.clone();
        if next.status == TaskStatus::Cancelled {
            next.spec = None;
            next.spec_tasks.clear();
        }
        next.unresolved_edits.clear();
        next.goal = Some(objective.to_owned());
        next.status = TaskStatus::Pending;
        next.paused = false;
        next.retire_verification();
        next.blocker = None;
        self.save_workflow(next, None)
    }

    pub fn goal_active(&self) -> bool {
        self.workflow.goal.is_some()
    }

    pub fn goal_end(&mut self) -> Result<()> {
        let mut next = self.workflow.clone();
        next.goal = None;
        if next.status == TaskStatus::Cancelled {
            return self.save_workflow(next, None);
        }
        if next.spec.is_none() {
            next.paused = false;
            next.status = TaskStatus::Idle;
            next.blocker = None;
        }
        self.save_workflow(next, None)
    }

    pub fn goal_objective(&self) -> Option<&str> {
        self.workflow.goal.as_deref()
    }

    /// experts 编排模式：主代理作为 orchestrator 委派专家子代理
    pub fn experts_set(&mut self, on: bool) -> Result<()> {
        let mut next = self.workflow.clone();
        next.experts = on;
        self.save_workflow(next, None)
    }

    pub fn experts_active(&self) -> bool {
        self.workflow.experts
    }

    /// 工作流概览（/status 用）
    pub fn workflow_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(spec) = &self.workflow.spec {
            parts.push(format!(
                "spec:{}:{}",
                spec.slug,
                match spec.phase {
                    SpecPhase::Draft => "draft",
                    SpecPhase::Implement => "implement",
                }
            ));
        }
        if self.workflow.goal.is_some() {
            parts.push("goal".to_string());
        }
        if self.workflow.experts {
            parts.push("experts".to_string());
        }
        parts.join(" · ")
    }

    pub(super) fn append_workflow_prompt(&self, prompt: &mut String) {
        if self.workflow.paused {
            return;
        }
        // 工作流模式段：spec 草稿 / spec 实施 / goal / experts
        if let Some(spec) = &self.workflow.spec {
            match spec.phase {
                SpecPhase::Draft if spec.structured => {
                    prompt.push_str(&format!(
                        "\n\n## Design request\n{}\nDraft file: .baiji/specs/{}.md\nThis exact relative path is the only write target. Use only the available tools. Do not start implementation, run commands or update todos in this phase.\n{}",
                        spec.description,
                        spec.slug,
                        crate::design::INSTRUCTIONS
                    ));
                    if spec.staged {
                        prompt.push('\n');
                        prompt.push_str(crate::delivery::INSTRUCTIONS);
                    }
                }
                SpecPhase::Draft => {
                    prompt.push_str(&format!(
                        "\n\n## Spec drafting: {}\nWrite the specification for: {}. The ONLY \
                         file you may create or modify is {}. Structure it as:\n# Spec: <title>\n## \
                         Requirements\n- ...\n## Design\n...\n## Tasks\n- [ ] concrete, verifiable \
                         task per line (these merge into the todo list on approval)\nEnd your turn by \
                         summarizing the spec and asking the user to review it (/spec approve).",
                        spec.slug, spec.description, spec.path.display()
                    ));
                }
                SpecPhase::Implement => {
                    let Ok(content) = self.checked_spec() else {
                        return;
                    };
                    if spec.structured {
                        prompt.push_str("\n\nFor each requirement, inspect existing tests and callers before changing the implementation. Add regression tests using the project test framework. Cover invalid input and boundary cases. Record which files and checks support each requirement in todo notes. Preserve the approved specification and verification settings. Passing generated cases does not by itself prove correctness.");
                    }
                    prompt.push_str(&format!(
                        "\n\n## Active spec: {}\nImplement this specification exactly. Track \
                         progress using the merged todo list. Keep completed tasks, notes, and \
                         unrelated work intact. Only implement outstanding tasks for this spec.\n{}",
                        spec.slug, content
                    ));
                }
            }
        }
        if let Some(goal) = &self.workflow.goal {
            prompt.push_str(&format!(
                "\n\n## Goal\nDrive autonomously toward this objective: {}. First break it \
                 into a todo list (use todo action=plan for new work with ordered steps and a final check). \
                 If a plan already exists, inspect its progress and continue the next open step. Execute items one \
                 by one, marking them done as you go. The run chain continues automatically \
                 until every todo is done — do not stop to ask unless truly blocked. Stay \
                 faithful to the objective: do not swap in a narrower or easier-to-test solution. \
                 Before declaring it done, audit the result: the evidence must prove completion, \
                 not merely fail to find remaining work, and a narrow check cannot support a \
                 broad claim. Never stop as blocked merely because the work is hard. End with \
                 the status, the evidence, any remaining gaps, and your confidence.",
                goal
            ));
        }
        if self.workflow.experts {
            prompt.push_str(
                "\n\n## Experts mode (orchestrator)\nYou orchestrate expert \
             subagents instead of doing everything yourself: decompose the work, dispatch \
             self-contained subtasks with the task tool (use matching `agent` roles when \
             available — e.g. architect for design, developer for implementation, reviewer \
             for verification; issue multiple task calls in one turn to run them in \
             parallel), then synthesize their results. Do direct work only for trivial steps; \
             always have a reviewer pass over non-trivial changes.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spec_names_are_readable_and_bounded() {
        assert_eq!(spec_slug("Add dark mode toggle"), "add-dark-mode");
        assert_eq!(spec_slug("优化会话管理"), "优化会话管理");
        assert_eq!(spec_slug("会话 / Replay"), "会话-replay");
        assert_ne!(spec_slug("!!!"), spec_slug("???"));
        let long = spec_slug(&"测".repeat(500));
        assert!(long.starts_with('测') && long.len() <= 240);
    }
}
