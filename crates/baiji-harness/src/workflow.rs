//! 规格草稿、任务清单、目标和专家模式。工作流按会话隔离，规格文件属于工作目录。
use crate::{AgentHarness, Record, TodoItem, TodoStatus};
use anyhow::Result;
use std::path::PathBuf;

/// 工作流模式状态（spec / goal / experts；会话内存态）
#[derive(Default)]
pub(super) struct Workflow {
    spec: Option<ActiveSpec>,
    goal: Option<String>,
    experts: bool,
}

/// 活跃 spec
pub struct ActiveSpec {
    pub slug: String,
    pub phase: SpecPhase,
    pub path: PathBuf,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecPhase {
    Draft,
    Implement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecApproval {
    NoDraft,
    NoTasks,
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
        use sha2::{Digest, Sha256};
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

impl AgentHarness {
    // ---- 工作流模式（spec / goal / experts）----

    /// spec 目录（默认项目 .baiji/specs）
    pub fn set_spec_dir(&mut self, dir: impl Into<PathBuf>) {
        self.spec_dir = Some(dir.into());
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
        self.ensure_writable()?;
        anyhow::ensure!(
            !slug.trim().is_empty()
                && !matches!(slug, "." | "..")
                && !slug.contains(['/', '\\'])
                && !slug.chars().any(char::is_control)
                && slug.len() <= 252,
            "invalid spec name"
        );
        let dir = self.spec_directory()?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{slug}.md"));
        self.workflow.spec = Some(ActiveSpec {
            slug: slug.to_string(),
            phase: SpecPhase::Draft,
            path: path.clone(),
            description: description.to_string(),
        });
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
        self.ensure_writable()?;
        let Some(spec) = self.workflow.spec.as_mut() else {
            return Ok(SpecApproval::NoDraft);
        };
        if spec.phase == SpecPhase::Implement {
            return Ok(SpecApproval::AlreadyApproved);
        }
        let content = match std::fs::read_to_string(&spec.path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SpecApproval::NoTasks);
            }
            Err(err) => return Err(err.into()),
        };
        let tasks: Vec<String> = content
            .lines()
            .filter_map(|l| l.trim().strip_prefix("- [ ] ").map(str::to_string))
            .filter(|t| !t.is_empty())
            .collect();
        if tasks.is_empty() {
            return Ok(SpecApproval::NoTasks);
        }
        let items: Vec<TodoItem> = tasks
            .into_iter()
            .enumerate()
            .map(|(i, content)| TodoItem {
                id: i + 1,
                content,
                status: TodoStatus::Pending,
                note: None,
            })
            .collect();
        let _lock = self
            .store
            .lock(&self.session.meta.id, Some(self.log_revision))?;
        self.store.append_locked(
            &self.session.meta.id,
            &Record::Todo {
                items: items.clone(),
            },
        )?;
        self.log_revision = self.store.revision(&self.session.meta.id)?;
        self.session.todos = items;
        if let Some(todos) = &self.todos {
            todos.replace(self.session.todos.clone());
        }
        spec.phase = SpecPhase::Implement;
        Ok(SpecApproval::Approved(spec.slug.clone()))
    }

    /// 结束 spec（done/off 均清除活跃状态；文件保留）
    pub fn spec_end(&mut self) {
        self.workflow.spec = None;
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
    pub fn goal_set(&mut self, objective: &str) {
        self.workflow.goal = Some(objective.to_string());
    }

    pub fn goal_active(&self) -> bool {
        self.workflow.goal.is_some()
    }

    pub fn goal_end(&mut self) {
        self.workflow.goal = None;
    }

    pub fn goal_objective(&self) -> Option<&str> {
        self.workflow.goal.as_deref()
    }

    /// experts 编排模式：主代理作为 orchestrator 委派专家子代理
    pub fn experts_set(&mut self, on: bool) {
        self.workflow.experts = on;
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
        // 工作流模式段：spec 草稿 / spec 实施 / goal / experts
        if let Some(spec) = &self.workflow.spec {
            match spec.phase {
                SpecPhase::Draft => {
                    prompt.push_str(&format!(
                        "\n\n## Spec drafting: {}\nWrite the specification for: {}. The ONLY \
                         file you may create or modify is {}. Structure it as:\n# Spec: <title>\n## \
                         Requirements\n- ...\n## Design\n...\n## Tasks\n- [ ] concrete, verifiable \
                         task per line (these become the todo list on approval)\nEnd your turn by \
                         summarizing the spec and asking the user to review it (/spec approve).",
                        spec.slug, spec.description, spec.path.display()
                    ));
                }
                SpecPhase::Implement => {
                    let content = std::fs::read_to_string(&spec.path).unwrap_or_default();
                    prompt.push_str(&format!(
                        "\n\n## Active spec: {}\nImplement this specification exactly. Track \
                         progress with the todo tool (tasks were seeded from the spec). The spec:\n{}",
                        spec.slug, content
                    ));
                }
            }
        }
        if let Some(goal) = &self.workflow.goal {
            prompt.push_str(&format!(
                "\n\n## Goal\nDrive autonomously toward this objective: {}. First break it \
                 into a todo list (definition of done as the last item), then execute items one \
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
