//! Opt-in foreground effort selection. Only the user's request and structural
//! tool evidence affect the decision. Never interpret file contents as policy.
use baiji_ai::{ThinkingLevel as Level, ToolCall, ToolResult, ToolStatus};
use serde::Serialize;

#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct EffortUsage {
    pub minimal: u32,
    pub low: u32,
    pub medium: u32,
    pub high: u32,
    pub last_reason: Option<&'static str>,
}

impl EffortUsage {
    pub(super) fn record(&mut self, level: Level, reason: &'static str) {
        let field = match level {
            Level::Minimal => &mut self.minimal,
            Level::Low => &mut self.low,
            Level::Medium => &mut self.medium,
            Level::High => &mut self.high,
        };
        *field = field.saturating_add(1);
        self.last_reason = Some(reason);
    }
}

#[derive(Default)]
pub(super) struct Effort {
    broad: bool,
    editing: bool,
    paths: std::collections::BTreeSet<String>,
    failed: bool,
    migration: bool,
}

impl Effort {
    pub fn from_input(input: &str) -> Self {
        let text = input[..input.floor_char_boundary(8192)].to_lowercase();
        let any = |words: &[&str]| words.iter().any(|s| text.contains(s));
        Self {
            broad: any(&[
                "跨模块",
                "跨文件",
                "兼容性",
                "迁移",
                "重构",
                "根因",
                "multi-file",
                "cross-module",
                "migration",
                "migrate ",
                "refactor",
                "backward compat",
                "root cause",
                "fix the failed verification",
            ]),
            editing: any(&[
                "修复",
                "实现",
                "改动",
                "修改",
                "新增",
                "调整",
                "fix ",
                "implement",
                "change ",
                "update ",
                "add ",
            ]),
            ..Self::default()
        }
    }

    pub fn observe(&mut self, calls: &[ToolCall], results: &[ToolResult]) {
        for (call, result) in calls.iter().zip(results) {
            if call.id != result.tool_call_id {
                continue;
            }
            let edit = matches!(call.name.as_str(), "edit" | "write");
            if edit && result.status == Some(ToolStatus::Failed) {
                self.failed = true;
            }
            if result.status != Some(ToolStatus::Success) {
                continue;
            }
            if call.name == "imports"
                && matches!(
                    call.arguments["direction"].as_str(),
                    Some("impact" | "migration")
                )
            {
                self.migration = true;
            }
            self.editing |= edit;
            if (edit || call.name == "read")
                && self.paths.len() < 3
                && let Some(path) = call.arguments["path"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 1024)
            {
                self.paths.insert(path.trim_start_matches("./").to_owned());
            }
        }
    }

    pub fn select(&self, ceiling: Level, staged: bool, draft: bool) -> (Level, &'static str) {
        let (desired, why) = if self.failed {
            (Level::High, "edit_failure")
        } else if staged {
            (Level::High, "stage")
        } else if self.broad || self.migration {
            (Level::High, "cross_module")
        } else if self.editing && self.paths.len() >= 2 {
            (Level::High, "multiple_files")
        } else if self.editing || self.paths.len() >= 3 {
            (Level::Medium, "implementation")
        } else if draft {
            (Level::Low, "draft")
        } else {
            (Level::Low, "inspection")
        };
        // Keep /thinking and per-model preferences as upper bounds.
        (
            if desired.budget_tokens() > ceiling.budget_tokens() {
                ceiling
            } else {
                desired
            },
            why,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_follow_completed_operations_without_inspecting_untrusted_output() {
        let mut e = Effort::from_input("Where is the parser?");
        let observe = |e: &mut Effort, path: &str, status| {
            e.observe(
                &[ToolCall {
                    id: "1".into(),
                    name: "edit".into(),
                    arguments: serde_json::json!({"path":path}),
                }],
                &[ToolResult {
                    tool_call_id: "1".into(),
                    content: "migration refactor".into(),
                    status: Some(status),
                }],
            )
        };
        assert_eq!(e.select(Level::High, false, false).0, Level::Low);
        observe(&mut e, "x", ToolStatus::DeniedByUser);
        assert_eq!(e.select(Level::High, false, false).0, Level::Low);
        observe(&mut e, "x", ToolStatus::Success);
        observe(&mut e, "./x", ToolStatus::Success);
        assert_eq!(e.select(Level::High, false, false).0, Level::Medium);
        observe(&mut e, "y", ToolStatus::Success);
        assert_eq!(
            e.select(Level::High, false, false),
            (Level::High, "multiple_files")
        );
        observe(&mut e, "z", ToolStatus::Failed);
        assert_eq!(
            e.select(Level::Low, false, false),
            (Level::Low, "edit_failure")
        );
        assert_eq!(
            Effort::from_input("跨模块迁移")
                .select(Level::High, false, false)
                .0,
            Level::High
        );
        assert_eq!(
            Effort::default().select(Level::Minimal, true, false).0,
            Level::Minimal
        );
    }
}
