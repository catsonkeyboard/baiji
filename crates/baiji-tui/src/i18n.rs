//! TUI 文案双语（en 默认 / zh）：`ui.language` 配置选择。
//!
//! Strings 持有全部用户可见文案（模板用位置 `{}`，调用点 `format!` 填参）；
//! 斜杠命令用法在 [`crate::app::SLASH_COMMANDS`] 三元组（name, en, zh）里。

mod advice;
mod git;
mod history;
pub(crate) mod images;
pub(crate) mod knowledge;
pub(crate) mod lsp;
pub(crate) mod memory;
pub(crate) mod permissions;
pub(crate) mod preferences;
pub(crate) mod profiles;
pub(crate) mod projects;
pub(crate) mod reader;
mod routing;
mod run;
pub(crate) mod skills;
pub(crate) mod subagents;
pub(crate) mod usage;
use serde::{Deserialize, Serialize};

/// 界面语言
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Zh,
}

impl Lang {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "english" => Some(Self::En),
            "zh" | "cn" | "chinese" | "中文" => Some(Self::Zh),
            _ => None,
        }
    }
}

impl Lang {
    pub(crate) fn subscription_hint(self) -> &'static str {
        match self {
            Self::Zh => {
                "使用 Codex 的 ChatGPT 登录。未登录时先在终端执行 codex login。无需 API Key。"
            }
            Self::En => {
                "Uses ChatGPT through Codex. Run codex login in a terminal if needed. No API key required."
            }
        }
    }
    pub(crate) fn continue_usage(self) -> &'static str {
        match self {
            Self::Zh => "用法 /continue",
            Self::En => "Use /continue without arguments.",
        }
    }
    pub(crate) fn task_error(self) -> &'static str {
        match self {
            Self::Zh => "任务操作未完成 · {}",
            Self::En => "Task action failed · {}",
        }
    }
    pub(crate) fn stages_locked(self) -> &'static str {
        if self == Self::Zh {
            "已批准的阶段清单不能直接修改。用 /progress 查看进度，调整范围前先结束当前规格。"
        } else {
            "Approved stages are locked. Check /progress and end the spec before changing scope."
        }
    }
    pub(crate) fn rule_coverage(self, c: baiji_app::verification::RuleCoverage) -> String {
        let label = match (self, c.blocked()) {
            (Self::Zh, true) => "路径未覆盖，验证受阻",
            (Self::Zh, false) => "路径规则覆盖",
            (_, true) => "Uncovered paths block verification",
            (_, false) => "Path coverage",
        };
        format!("{label} {}/{}", c.matched, c.changed)
    }

    pub(crate) fn repair_strategy(
        self,
        strategy: baiji_app::verification::Strategy,
    ) -> &'static str {
        use baiji_app::verification::Strategy::*;
        let (en, zh) = match strategy {
            Compile => ("Check declarations and callers", "核对声明和调用方"),
            Boundary => ("Trace inputs and boundary conditions", "追踪输入与边界条件"),
            Reproduce => ("Isolate the failing assertion", "定位失败断言的最小用例"),
            Trace => ("Trace the failing value upstream", "向上追踪异常值来源"),
            Lint => ("Check the reported rule", "核对具体代码规范"),
            Inspect => ("Inspect check inputs", "检查验证输入"),
            Reconsider => (
                "Failure persists · test a different cause",
                "问题仍在 · 重新检查变更和其他可能原因",
            ),
            Regression => (
                "A passing check regressed · inspect the last change",
                "已通过的检查出现退化 · 复查最近修改",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn mutation_summary(self, detected: usize, total: usize) -> String {
        if self == Self::Zh {
            format!("识别错误实现 {detected}/{total}")
        } else {
            format!("Faults detected {detected}/{total}")
        }
    }
    pub(crate) fn design_questions(self, questions: &[String]) -> String {
        let hint = if self == Self::Zh {
            "请先确认下列问题，用 /spec answer <回答> 更新草稿。"
        } else {
            "Resolve the open questions with /spec answer <reply>."
        };
        format!("{hint}\n- {}", questions.join("\n- "))
    }
    pub(crate) fn design_report(self, r: &baiji_harness::design::Review, runner: bool) -> String {
        let mut text = match self {
            Self::Zh => format!(
                "规格检查 · {} 条需求 · {} 项任务 · {} 个用例",
                r.coverage.len(),
                r.tasks,
                r.cases
            ),
            Self::En => format!(
                "Spec check · {} requirements · {} tasks · {} cases",
                r.coverage.len(),
                r.tasks,
                r.cases
            ),
        };
        for row in &r.coverage {
            let counts = if self == Self::Zh {
                format!("{} 项任务 / {} 个用例", row.tasks, row.cases)
            } else {
                format!("{} tasks / {} cases", row.tasks, row.cases)
            };
            text.push_str(&format!("\n{}  {counts}", row.id));
        }
        for stage in &r.stages {
            let label = if self == Self::Zh { "阶段" } else { "Stage" };
            text.push_str(&format!(
                "\n{label} {} ← [{}] · {}",
                stage.id,
                stage.depends_on.join(", "),
                stage.files.join(", ")
            ));
        }
        if r.structured && !runner {
            text.push_str(self.runner_hint());
        }
        text.push_str(&format!("\nSHA-256  {}", r.digest));
        text
    }

    pub(crate) fn spec_truncated(self) -> &'static str {
        if self == Self::Zh {
            "仅显示前 60 行。请打开完整规格文件审阅后再批准。"
        } else {
            "Showing the first 60 lines. Review the complete file before approval."
        }
    }
    pub(crate) fn runner_hint(self) -> &'static str {
        if self == Self::Zh {
            "\n尚未配置 spec_runner，用例未运行。请检查 .baiji/verify.json 并重新打开会话。"
        } else {
            "\nCases have no runner. Configure spec_runner in .baiji/verify.json and reopen the session."
        }
    }
    pub(crate) fn case_counts(self, passed: usize, planned: usize) -> String {
        let label = if self == Self::Zh {
            "规格用例"
        } else {
            "Design cases"
        };
        format!("{label} {passed}/{planned}")
    }
    pub(crate) fn saved_check(self, check: &baiji_harness::VerificationSummary) -> String {
        use baiji_harness::VerificationStatus as V;
        let s = self.verification();
        let label = match check.status {
            V::Passed => s.passed,
            V::Blocked => s.blocked,
            V::Unverified => s.unverified,
            V::Failed => s.failed,
            V::Checking | V::Interrupted => s.interrupted,
        };
        let prefix = if self == Self::Zh {
            "上次验证"
        } else {
            "Last verification"
        };
        let mut line = format!("{prefix} · {label} · {}/{}", check.passed, check.planned);
        if check.cases_planned > 0 {
            line.push_str(&format!(
                " · {}",
                self.case_counts(check.cases_passed, check.cases_planned)
            ));
        }
        if check.behavior_planned > 0 {
            let behavior = if self == Self::Zh {
                "行为断言"
            } else {
                "Behavior checks"
            };
            line.push_str(&format!(
                " · {behavior} {}/{}",
                check.behavior_passed, check.behavior_planned
            ));
        }
        if let Some((added, removed)) = check.lines {
            line.push_str(&format!(" · +{added} -{removed}"));
        }
        line
    }

    pub(crate) fn task_summary(self, task: &baiji_harness::TaskProgress) -> String {
        use baiji_harness::{SpecPhase, TaskBlock as B, TaskStatus as S};
        let text = |en: &'static str, zh: &'static str| if self == Self::Zh { zh } else { en };
        let label = match task.status {
            S::Idle => text("Idle", "空闲"),
            S::Pending => text("Pending", "待继续"),
            S::Running => text("Running", "运行中"),
            S::Paused => text("Paused", "已暂停"),
            S::Cancelled => text("Cancelled", "已终止"),
            S::Verifying => text("Verifying", "验证中"),
            S::AwaitingApproval if task.open_questions > 0 => text(
                "Needs clarification · /spec check",
                "待确认需求 · /spec check",
            ),
            S::AwaitingApproval => text("Awaiting approval", "等待批准"),
            S::Blocked => text("Blocked", "受阻"),
            S::Interrupted => text("Interrupted", "已中断"),
            S::Failed => text("Failed", "失败"),
            S::Completed if task.assessment().0 == "verified" => {
                text("Completed · verified", "已完成 · 验证通过")
            }
            S::Completed => text("Completed · unverified", "已完成 · 尚未验证"),
        };
        let mut parts = vec![format!("{} · {label}", text("Task", "任务"))];
        let short = |v: &str| crate::markdown::sanitize(&v.chars().take(180).collect::<String>());
        if let Some(goal) = &task.goal {
            parts.push(format!("{}  {}", text("Goal", "目标"), short(goal)));
        }
        if let Some(slug) = &task.spec {
            let phase = if task.phase == Some(SpecPhase::Draft) {
                text("draft", "草稿")
            } else {
                text("implementation", "实施")
            };
            parts.push(format!("Spec  {} · {phase}", short(slug)));
        }
        if let Some(d) = &task.delivery {
            parts.push(format!(
                "{} {}/{} · {} · {} {}/{}",
                text("Stages", "交付阶段"),
                d.completed,
                d.total,
                d.current.as_deref().unwrap_or(text("Complete", "已完成")),
                text("Reviewed files", "已审查文件"),
                d.reviewed_files,
                d.planned_files
            ));
            if !d.ready.is_empty() {
                parts.push(format!(
                    "{}  {}",
                    text("Ready", "可执行"),
                    d.ready.join(", ")
                ));
            }
        }
        if task.experts {
            parts.push(text("Experts on", "专家模式开启").into());
        }
        if task.total > 0 {
            parts.push(format!(
                "{}  {}/{}",
                text("Progress", "进度"),
                task.done,
                task.total
            ));
        }
        if let Some(next) = &task.next {
            let id = task.next_id.map(|n| format!(" #{n}")).unwrap_or_default();
            let parent = task
                .next_parent_id
                .map(|n| format!(" · {} #{n}", text("Parent", "父任务")))
                .unwrap_or_default();
            parts.push(format!(
                "{}{id}  {}{parent}",
                text("Next", "下一项"),
                short(next)
            ));
        }
        if let Some(note) = &task.next_note {
            parts.push(format!("{}  {}", text("Note", "备注"), short(note)));
        }
        if task.turns > 0 || task.tokens > 0 {
            parts.push(format!(
                "{} {} · {}{} {}",
                text("Turns", "轮次"),
                task.turns,
                if task.estimated { "~" } else { "" },
                task.tokens,
                text("tokens", "Token")
            ));
        }
        if task.stagnant_runs > 0 {
            parts.push(format!(
                "{} {}",
                text("Stalled follow-ups", "无进展接力次数"),
                task.stagnant_runs
            ));
        }
        if let Some(reason) = task.blocker {
            parts.push(
                match reason {
                    B::Denied => text("Approval declined", "用户拒绝了操作"),
                    B::Policy => text("Blocked by policy", "策略阻止了操作"),
                    B::Hook => text("Blocked by hook", "钩子阻止了操作"),
                    B::TokenLimit => text("Token budget exhausted", "Token 预算耗尽"),
                    B::RepeatedTools => {
                        text("Repeated tool calls and results", "工具调用及结果连续重复")
                    }
                    B::NoProgress => text(
                        "No progress across consecutive steps",
                        "连续多步没有实质进展",
                    ),
                    B::TurnLimit => text("Turn budget exhausted", "已用完轮次预算"),
                    B::InvalidDraft => text(
                        "Incomplete draft. Use /continue to repair it.",
                        "草稿不完整，用 /continue 修订。",
                    ),
                    B::ModelTimeout => text(
                        "Model timed out. Check saved progress before continuing.",
                        "模型响应超时，请先核对已保存进度再继续。",
                    ),
                    B::RunError => text("The last run failed", "上次运行失败"),
                    B::SpecChanged => text(
                        "Spec missing or changed. Review with /spec show before /spec approve.",
                        "规格文件缺失或变化，请先用 /spec show 复核，再用 /spec approve 批准。",
                    ),
                    B::OutputChanged => text(
                        "Reviewed files changed. Inspect the workspace before continuing.",
                        "已审查的文件发生变化，请核对工作区后再继续。",
                    ),
                    B::MissingTodo => text("Spec task IDs are missing", "规格关联的待办已缺失"),
                    B::UnresolvedEdits => {
                        text("File changes still need correction", "文件修改尚未修正")
                    }
                    B::Verification => text("Review /verify last", "请查看 /verify last"),
                }
                .into(),
            );
        }
        if task.unresolved_edits > 0 {
            parts.push(format!(
                "{}  {}",
                text("Unresolved file edits", "未修正文件数"),
                task.unresolved_edits
            ));
        }
        if let Some(v) = &task.verification {
            parts.push(self.saved_check(v));
        } else {
            parts.push(self.verification().unverified.into());
        }
        if let Some(hint) = self.recovery_hint(task) {
            parts.push(hint.into());
        } else if task.can_continue {
            parts.push(
                text(
                    "Review existing work, then use /continue to proceed.",
                    "检查已有改动后，输入 /continue 继续执行。",
                )
                .into(),
            );
        } else if task.status == S::AwaitingApproval && task.phase == Some(SpecPhase::Draft) {
            parts.push(
                text(
                    "Review /spec show before /spec approve.",
                    "请先用 /spec show 审阅，再用 /spec approve 批准。",
                )
                .into(),
            );
        }
        parts.join("\n")
    }
}

pub(crate) struct CommandStrings {
    pub groups: [&'static str; 10],
    pub arguments: &'static str,
    pub search: &'static str,
    pub empty: &'static str,
    pub navigation: &'static str,
    pub arg_keys: &'static str,
    pub suggest: &'static str,
    pub bad_args: &'static str,
    pub search_help: &'static str,
    pub checkpoint: &'static str,
    pub all_changes: &'static str,
    pub tracked: &'static str,
    pub btw_title: &'static str,
    pub btw_usage: &'static str,
    pub btw_loading: &'static str,
    pub btw_close: &'static str,
    pub failed: &'static str,
    pub timeout: &'static str,
    pub truncated: &'static str,
    pub approval: &'static str,
}

impl Lang {
    pub(crate) fn commands(self) -> CommandStrings {
        match self {
            Self::En => CommandStrings {
                groups: [
                    "All",
                    "Task",
                    "Session",
                    "Files",
                    "Model",
                    "Tools",
                    "Git",
                    "General",
                    "Templates",
                    "External",
                ],
                arguments: "Arguments",
                search: "Search",
                empty: "No matches · Ctrl+U clears the search",
                navigation: "Type to filter · ←→ category · ↑↓ select · Enter/Tab insert · Esc close",
                arg_keys: "↑↓ select · Enter/Tab insert · Esc cancel",
                suggest: "Did you mean /{}?",
                bad_args: "Invalid arguments · {}",
                search_help: "Use /help to search commands.",
                checkpoint: "Saved checkpoint",
                all_changes: "All tracked files in the last editing task",
                tracked: "File from the last editing task",
                btw_title: "Side question · {} recent messages · not saved",
                btw_usage: "/btw [--no-context] <question> · up to 8 KiB",
                btw_loading: "Answering · Esc cancels this question",
                btw_close: "↑↓ PgUp/PgDn scroll · Esc close",
                failed: "No answer available. Check your connection or model settings.",
                timeout: "Side question timed out.",
                truncated: "Answer truncated",
                approval: "The main task needs approval · Esc to return",
            },
            Self::Zh => CommandStrings {
                groups: [
                    "全部",
                    "任务",
                    "会话",
                    "文件",
                    "模型",
                    "工具",
                    "Git",
                    "通用",
                    "模板",
                    "外部代理",
                ],
                arguments: "参数补全",
                search: "搜索",
                empty: "没有匹配项，按 Ctrl+U 清空搜索",
                navigation: "输入搜索 · ←→ 分类 · ↑↓ 选择 · Enter/Tab 填入 · Esc 关闭",
                arg_keys: "↑↓ 选择 · Enter/Tab 填入 · Esc 取消",
                suggest: "是否想用 /{}？",
                bad_args: "参数错误 · {}",
                search_help: "输入 /help 搜索命令。",
                checkpoint: "已保存的检查点",
                all_changes: "最近一次编辑任务的全部文件",
                tracked: "最近编辑任务中的文件",
                btw_title: "临时问答 · 引用最近 {} 条消息 · 不写入会话",
                btw_usage: "用法 /btw [--no-context] <问题>，问题最多 8 KiB",
                btw_loading: "正在回答 · Esc 仅取消本次临时问答",
                btw_close: "↑↓ PgUp/PgDn 滚动 · Esc 关闭",
                failed: "未取得回答，请检查网络或模型设置。",
                timeout: "临时问答超时。",
                truncated: "回答已截断",
                approval: "主任务等待审批 · 按 Esc 返回",
            },
        }
    }
}

pub(crate) struct LifecycleStrings {
    pub idle: &'static str,
    pub limit: &'static str,
    pub run_limit: &'static str,
    pub model_wait: &'static str,
    pub effort: &'static str,
    pub coding_stats: &'static str,
    pub chain_limit: &'static str,
    pub waiting: &'static str,
    pub todo_usage: &'static str,
    pub usage: &'static str,
    pub invalid: &'static str,
    pub retained: &'static str,
    pub no_todos: &'static str,
}
impl Lang {
    pub(crate) fn lifecycle(self) -> LifecycleStrings {
        match self {
            Self::En => LifecycleStrings {
                idle: "No current task",
                limit: "Token budget",
                run_limit: "Run turn limit",
                chain_limit: "Continuation cap",
                model_wait: "Model wait {} ms · before first output {} ms · reasoning {} ms · longest gap {} ms",
                effort: "Reasoning turns · minimal {} · low {} · medium {} · high {}",
                coding_stats: "Reads {} · repeated {} · edits {} succeeded, {} failed · ~{} tokens omitted",
                waiting: "Stopping current work… waiting for the checkpoint.",
                todo_usage: "/todo add <text> · edit <id> <text> · split <id> step A | step B · next <id> · done <id> · remove <id>",
                usage: "/progress · /pause · /stop · /todo",
                invalid: "Task change rejected",
                retained: "Unsent instructions moved back to the draft.",
                no_todos: "No todos left.",
            },
            Self::Zh => LifecycleStrings {
                idle: "暂无任务",
                limit: "Token 预算",
                run_limit: "单次轮次上限",
                chain_limit: "接力轮次上限",
                model_wait: "模型等待 {} ms · 首次输出前 {} ms · 推理 {} ms · 最长间隔 {} ms",
                effort: "推理轮数 · 最小 {} · 低 {} · 中 {} · 高 {}",
                coding_stats: "读取 {} 次 · 重复 {} 次 · 编辑成功 {} 次，失败 {} 次 · 约省去 {} Token",
                waiting: "正在停止当前操作，等待进度保存。",
                todo_usage: "/todo add <内容> · edit <编号> <内容> · split <编号> 步骤一 | 步骤二 · next <编号> · done <编号> · remove <编号>",
                usage: "/progress · /pause · /stop · /todo",
                invalid: "任务调整失败",
                retained: "未发送的补充指令已放回草稿。",
                no_todos: "待办清单已空。",
            },
        }
    }
}

pub(crate) struct VerificationStrings {
    pub passed: &'static str,
    pub failed: &'static str,
    pub unverified: &'static str,
    pub blocked: &'static str,
    pub interrupted: &'static str,
    pub running: &'static str,
    pub approve: &'static str,
    pub files: &'static str,
    pub repair: &'static str,
    pub empty: &'static str,
    pub on: &'static str,
    pub off: &'static str,
    pub plan: &'static str,
    pub usage: &'static str,
}

impl Lang {
    pub(crate) fn verification(self) -> VerificationStrings {
        match self {
            Self::En => VerificationStrings {
                passed: "Verification passed",
                failed: "Verification failed",
                unverified: "Not verified",
                blocked: "Verification needs attention",
                interrupted: "Verification interrupted",
                running: "Verifying · Esc cancel",
                approve: "y allow this check · n deny · Esc cancel",
                files: "Files changed {}",
                repair: "Repair {}/{} · sending failure diagnostics to the model",
                empty: "No verification report in this session.",
                on: "Automatic verification on",
                off: "Automatic verification off",
                plan: "Leave plan mode with /plan off before running checks.",
                usage: "Use /verify [plan|scope|affected|last|history|compare|budget|on|off].",
            },
            Self::Zh => VerificationStrings {
                passed: "验证通过",
                failed: "验证失败",
                unverified: "尚未验证",
                blocked: "验证待处理",
                interrupted: "验证已中断",
                running: "正在验证 · Esc 取消",
                approve: "y 允许本项检查 · n 拒绝 · Esc 取消",
                files: "变更 {} 个文件",
                repair: "自动修复 {}/{} · 将失败诊断交给模型",
                empty: "当前会话暂无验证报告。",
                on: "自动验证已开启",
                off: "自动验证已关闭",
                plan: "请先用 /plan off 退出计划模式再执行验证。",
                usage: "用法 /verify [plan|scope|affected|last|history|compare|budget|on|off]。",
            },
        }
    }
}

/// Local workspace review and explicit undo. These strings never enter a model request.
pub(crate) struct ChangeStrings {
    pub title: &'static str,
    pub undo: &'static str,
    pub restore: &'static str,
    pub created: &'static str,
    pub remove: &'static str,
    pub edited: &'static str,
    pub conflict: &'static str,
    pub expired: &'static str,
    pub empty: &'static str,
    pub unavailable: &'static str,
    pub review_keys: &'static str,
    pub confirm_keys: &'static str,
    pub blocked_keys: &'static str,
    pub plan: &'static str,
    pub saved: &'static str,
    pub marks: &'static str,
    pub no_marks: &'static str,
    pub done: &'static str,
    pub error: &'static str,
    pub hint: &'static str,
    pub usage: &'static str,
}

impl Lang {
    pub(crate) fn changes(self) -> ChangeStrings {
        match self {
            Self::En => ChangeStrings {
                title: "Task changes · Files {}",
                undo: "Undo · Files {} · Removals {}",
                restore: "Restore {} · Files {} · Removals {}",
                created: "Created",
                remove: "Remove",
                edited: "Modified",
                conflict: "Conflict · files changed outside Baiji. Restore blocked.",
                expired: "History limit reached. Full restore unavailable.",
                empty: "No matching write or edit operations in this task.",
                unavailable: "Change tracking is unavailable in this client.",
                review_keys: "↑↓ file · PgUp/PgDn scroll · u undo file · Esc close",
                confirm_keys: "↑↓ file · PgUp/PgDn scroll · y confirm all · n/Esc cancel",
                blocked_keys: "↑↓ file · PgUp/PgDn scroll · Esc close",
                plan: "Undo and restore are disabled in plan mode. Leave it with /plan off.",
                saved: "Checkpoint {} saved in this session. Use /restore {} to review later edits.",
                marks: "Checkpoints · {}",
                no_marks: "No checkpoints. Use /checkpoint [name] before a task.",
                done: "Files restored {} · /changes to review remaining edits",
                error: "Workspace changes · {}",
                hint: "Files changed {} · /changes review · /undo revert last edit",
                usage: "/changes [history|task-id|op ID] · /undo [path|all|task ID|op ID|hunk ID N] · /redo · /checkpoint [name|list|storage|persist on/off|limit MiB|drop name] · /restore <name>",
            },
            Self::Zh => ChangeStrings {
                title: "任务变更 · {} 个文件",
                undo: "撤销 · {} 个文件 · 将删除 {} 个新文件",
                restore: "恢复 {} · {} 个文件 · 将删除 {} 个新文件",
                created: "新增",
                remove: "删除",
                edited: "修改",
                conflict: "存在外部改动或路径冲突，已阻止恢复。",
                expired: "历史记录达到上限，无法完整恢复。",
                empty: "本次任务没有匹配的 write 或 edit 变更。",
                unavailable: "当前客户端没有启用文件变更记录。",
                review_keys: "↑↓ 选文件 · PgUp/PgDn 滚动 · u 撤销此文件 · Esc 关闭",
                confirm_keys: "↑↓ 选文件 · PgUp/PgDn 滚动 · y 确认全部 · n/Esc 取消",
                blocked_keys: "↑↓ 选文件 · PgUp/PgDn 滚动 · Esc 关闭",
                plan: "计划模式下禁止撤销或恢复，使用 /plan off 退出计划模式。",
                saved: "已保存会话检查点 {}，可用 /restore {} 预览此后的变更。",
                marks: "检查点 · {}",
                no_marks: "暂无检查点，可在任务开始前使用 /checkpoint [名称] 创建。",
                done: "已恢复 {} 个文件，使用 /changes 查看剩余变更。",
                error: "文件变更 · {}",
                hint: "write/edit 涉及 {} 个文件 · /changes 审查 · /undo 撤销最近一次编辑",
                usage: "/changes [history|任务号|op 操作号] · /undo [路径|all|task 任务号|op 操作号|hunk 操作号 块号] · /redo · /checkpoint [名称|list|storage|persist on/off|limit MiB|drop 名称] · /restore <名称>",
            },
        }
    }
}

/// 首次配置在会话和聊天 UI 创建之前运行。
pub(crate) struct SetupStrings {
    pub steps: [&'static str; 6],
    pub navigate: &'static str,
    pub input: &'static str,
    pub review: &'static str,
    pub global: &'static str,
    pub custom: &'static str,
    pub restricted: &'static str,
    pub key_hint: &'static str,
    pub reuse: &'static str,
    pub invalid_key: &'static str,
    pub check: &'static str,
    pub failed: &'static str,
    pub select: &'static str,
    pub invalid_model: &'static str,
    pub listed: &'static str,
    pub manual: &'static str,
    pub literal: &'static str,
    pub reference: &'static str,
    pub kept: &'static str,
    pub conflict: &'static str,
    pub cannot_save: &'static str,
    pub saved: &'static str,
}

impl Lang {
    pub fn setup_saved(self) -> &'static str {
        self.setup().saved
    }

    pub(crate) fn setup(self) -> SetupStrings {
        match self {
            Self::En => SetupStrings {
                steps: [
                    "Language / 语言",
                    "Provider",
                    "Endpoint",
                    "API key",
                    "Model",
                    "Review",
                ],
                navigate: "↑↓ Select   Enter Continue   Shift+Tab Back   Esc Cancel",
                input: "Enter Continue   Shift+Tab Back   Esc Cancel",
                review: "S Save   Shift+Tab Back   Esc Cancel",
                global: "Global settings · ~/.baiji/config.json",
                custom: "Global gateway or protocol override is active. Check its destination before connecting.",
                restricted: "To change providers, first review base_url and protocol in the global file.",
                key_hint: "Paste a key or type {}. Leave blank to use this environment variable.",
                reuse: "Leave blank to keep the saved key, or enter a key or {}.",
                invalid_key: "Check the key, environment variable and endpoint settings.",
                check: "Check connection and list models (no chat request)",
                failed: "Could not list models. Retry or enter a name manually.",
                select: "Choose a model or enter a name. M opens manual input.",
                invalid_model: "Enter a valid model name.",
                listed: "Model listing succeeded",
                manual: "Model availability has not been verified",
                literal: "Store the typed key in the global file",
                reference: "Store only an environment variable reference",
                kept: "Keep the existing credential setting",
                conflict: "Configuration changed. Cancel and reopen setup.",
                cannot_save: "Could not save. Check access to ~/.baiji and retry.",
                saved: "Saved ~/.baiji/config.json. Run baiji --doctor to check your settings.",
            },
            Self::Zh => SetupStrings {
                steps: [
                    "语言 / Language",
                    "厂商",
                    "端点",
                    "API 密钥",
                    "模型",
                    "确认配置",
                ],
                navigate: "↑↓ 选择   Enter 继续   Shift+Tab 返回   Esc 取消",
                input: "Enter 继续   Shift+Tab 返回   Esc 取消",
                review: "S 保存   Shift+Tab 返回   Esc 取消",
                global: "全局配置 · ~/.baiji/config.json",
                custom: "全局配置指定了网关或协议，连接前请核对实际地址。",
                restricted: "切换厂商前请先核对全局配置中的 base_url 和 protocol。",
                key_hint: "粘贴密钥或输入 {}。留空时使用该环境变量。",
                reuse: "留空保留已有密钥设置，也可输入新密钥或 {}。",
                invalid_key: "请检查密钥、环境变量和端点设置。",
                check: "测试连接并获取模型列表（不发送对话）",
                failed: "未能获取模型列表，可重试或手动输入模型名。",
                select: "选择模型或手动输入。按 M 可直接输入模型名。",
                invalid_model: "请输入有效的模型名称。",
                listed: "已成功获取模型列表",
                manual: "尚未验证模型可用性",
                literal: "将输入的密钥明文保存到全局配置",
                reference: "只保存环境变量引用",
                kept: "保留已有密钥设置",
                conflict: "配置已被其他进程修改，请取消后重新打开向导。",
                cannot_save: "保存失败，请检查 ~/.baiji 访问权限后重试。",
                saved: "已保存 ~/.baiji/config.json，可运行 baiji --doctor 检查配置。",
            },
        }
    }
}

/// 全部界面文案（按区域分组；字段都是静态模板）。
/// `lang` 冗余存放选择的语言（调用点取用法时免再传参）
#[derive(Debug, Clone, Copy)]
pub struct Strings {
    pub lang: Lang,
    // ---- 输入框 ----
    pub input_placeholder: &'static str,
    pub refs_title: &'static str,
    pub refs_paths: &'static str,
    pub refs_loading: &'static str,
    pub refs_keys: &'static str,
    pub refs_truncated: &'static str,
    pub refs_empty: &'static str,
    pub refs_error: &'static str,
    pub refs_busy: &'static str,
    pub input_running_title: &'static str,
    pub input_plan_title: &'static str,
    pub input_plan_await_title: &'static str,
    /// "[pasted {lines} lines]" — ≥5 行粘贴在输入框内的占位符（提交时展开）
    pub input_paste_placeholder_tpl: &'static str,
    /// 输入框 footer 行右端的发送提示（"⏎ send"）
    pub input_send_hint: &'static str,
    /// run 结束时补发未被消费的 steering 的提示行
    pub steering_resubmit: &'static str,
    /// /help 末尾的按键速查
    pub cmd_help_keys: &'static str,
    // ---- 状态栏 ----
    pub status_ready: &'static str,
    pub status_plan_readonly: &'static str,
    pub status_plan_await: &'static str,
    /// "saved {bytes} (~{tokens} tok)"
    pub status_saved_tpl: &'static str,
    /// "auto {used}/{max}"
    pub status_auto_tpl: &'static str,
    /// "session {id}"
    pub status_session_tpl: &'static str,
    // ---- 欢迎屏 ----
    pub welcome_tagline: &'static str,
    pub welcome_hint1: &'static str,
    pub welcome_hint2: &'static str,
    // ---- todo 悬浮面板 ----
    /// 面板边框标题（"Todos" / "任务清单"）；右侧另有 完成数/总数 计数
    pub todo_title: &'static str,
    /// "… +{extra} more"
    pub todo_overflow_tpl: &'static str,
    // ---- HITL 确认弹窗 ----
    pub confirm_title: &'static str,
    /// "⚠ Run tool {name}"
    pub confirm_warn_tpl: &'static str,
    /// 当前显示的行号范围和总数
    pub confirm_hidden_tpl: &'static str,
    pub file_proposed: &'static str,
    pub file_create: &'static str,
    pub file_overwrite: &'static str,
    pub file_edit: &'static str,
    pub confirm_keys: &'static str,
    /// 后台 bash 的确认附注："runs in background (no timeout)"
    pub confirm_bg_note: &'static str,
    pub confirm_reason_title: &'static str,
    // ---- 聊天区工具摘要 / 内联 diff ----
    /// "(+{n} lines)"：多行命令 / 多行结果的余量提示
    pub tool_more_lines_tpl: &'static str,
    /// "({n} edits)"：edit 的 edits 数组
    pub tool_edits_tpl: &'static str,
    /// "… {n} more changes …"：diff 截断标记
    pub diff_more_tpl: &'static str,
    /// 工具失败时 diff 尾注："✗ not applied"
    pub diff_failed: &'static str,
    // ---- 会话选择器 ----
    pub picker_title: &'static str,
    pub picker_archived: &'static str,
    pub picker_all: &'static str,
    pub picker_project: &'static str,
    pub picker_keys: &'static str,
    pub picker_rename: &'static str,
    pub picker_search: &'static str,
    pub picker_searching: &'static str,
    pub picker_export: &'static str,
    pub picker_exported: &'static str,
    pub picker_summary: &'static str,
    pub picker_empty: &'static str,
    pub picker_no_title: &'static str,
    // ---- 子代理面板 ----
    pub subagents_title: &'static str,
    pub subagents_inherit: &'static str,
    pub subagents_default: &'static str,
    pub subagents_all: &'static str,
    /// "Role dirs: {dirs} (edit then press r to hot-reload)"
    pub subagents_dirs_tpl: &'static str,
    pub subagents_empty1: &'static str,
    pub subagents_empty2: &'static str,
    /// "Reloaded {count} subagent role(s) (effective on the next task call)"
    pub subagents_reloaded_tpl: &'static str,
    /// "    prompt: {p}…"
    pub subagents_prompt_preview_tpl: &'static str,
    // ---- 运行事件 ----
    pub run_cancelled: &'static str,
    pub run_internal_error: &'static str,
    /// "✗ error: {error}"
    pub run_error_tpl: &'static str,
    pub run_cancel_requested: &'static str,
    /// "（steering）{text}" — 前缀模板
    pub steering_prefix_tpl: &'static str,
    // ---- 自动接力 ----
    /// "⏹ auto-continue stopped: turn limit {max} reached (todos still open; continue manually)"
    pub auto_stopped_tpl: &'static str,
    /// "⏩ auto-continue ({used}/{max}): todos open, continuing (Esc stops)"
    pub auto_continue_tpl: &'static str,
    // ---- 计划模式 ----
    pub plan_on: &'static str,
    pub plan_off: &'static str,
    pub plan_awaiting: &'static str,
    pub plan_not_ready: &'static str,
    /// "⏩ executing plan: {prompt}"
    pub plan_execute_tpl: &'static str,
    pub plan_confirm_cancelled: &'static str,
    /// "（steering·plan）{goal}"
    pub plan_steering_tpl: &'static str,
    pub plan_on_label: &'static str,
    pub plan_off_label: &'static str,
    // ---- 命令输出 ----
    /// "Commands · {group}"
    pub cmd_help_tpl: &'static str,
    /// "Unknown command /{cmd} · {hint}"
    pub cmd_unknown_tpl: &'static str,
    pub cmd_blocked_config: &'static str,
    pub cmd_blocked_running: &'static str,
    /// "usage: /fork or /fork `<turns-to-rewind>`"
    pub cmd_fork_usage: &'static str,
    /// "branched → {id} (rewound {turns} turns; original kept, switch back via the picker)"
    pub cmd_fork_done_tpl: &'static str,
    /// "✗ fork failed: {err}"
    pub cmd_fork_fail_tpl: &'static str,
    /// "switched session {id} · {title}"
    pub cmd_session_switched_tpl: &'static str,
    /// "✗ switch failed: {err}"
    pub cmd_session_fail_tpl: &'static str,
    pub preview_hint: &'static str,
    /// "branched → {id} (history inherited)"
    pub cmd_branch_done_tpl: &'static str,
    /// "new session {id} started (original kept; Ctrl+O to switch back)"
    pub cmd_new_done_tpl: &'static str,
    /// "✗ failed to start a new session: {err}"
    pub cmd_new_fail_tpl: &'static str,
    /// "compacted: {chars}-char summary · {stubbed} old tool result(s) stubbed (recover via expand)"
    pub cmd_compact_done_tpl: &'static str,
    pub cmd_compact_fail_tpl: &'static str,
    /// "compacted: {stubbed} old tool result(s) stubbed (no summary needed)"
    pub cmd_compact_stubbed_tpl: &'static str,
    pub cmd_compact_nothing: &'static str,
    /// "session busy (running), try again later"
    pub cmd_busy: &'static str,
    /// "session {id}\ncreated: {created}\ntitle: {title}\nproject: {project}\nfrom: {parent}\nmessages: {msgs} · todos: {todos}"
    pub cmd_session_info_tpl: &'static str,
    pub cmd_todos_empty: &'static str,
    /// "todos:\n{rows}"
    pub cmd_todos_tpl: &'static str,
    /// "context: {ctx} tokens · tool calls: {calls}\nsaved by compression: {saved} · auto-continue: {used}/{max}\nhistory: {messages} msgs · model: {model}"
    pub cmd_usage_tpl: &'static str,
    pub cmd_no_data: &'static str,
    pub cmd_tasks_disabled: &'static str,
    pub cmd_tasks_empty: &'static str,
    /// "background jobs:\n{rows}"
    pub cmd_tasks_tpl: &'static str,
    /// "stopped job #{id}"
    pub cmd_kill_done_tpl: &'static str,
    /// "no running job #{id} (see /tasks)"
    pub cmd_kill_missing_tpl: &'static str,
    /// "usage: /kill `<id>` (see /tasks)"
    pub cmd_kill_usage: &'static str,
    /// "current thinking level: {level}\nusage: /thinking <minimal|low|medium|high> or /thinking off\nAnthropic maps to thinking.budget_tokens; OpenAI to reasoning_effort / reasoning.effort"
    pub cmd_thinking_status_tpl: &'static str,
    /// "thinking set to {level} (effective on the next request, saved to config)"
    pub cmd_thinking_set_tpl: &'static str,
    pub cmd_thinking_usage: &'static str,
    /// "✗ failed to save config: {err}"
    pub cmd_config_save_fail_tpl: &'static str,
    pub cmd_config_busy: &'static str,
    pub cmd_config_changed: &'static str,
    /// spec 驱动：用法
    pub cmd_spec_usage: &'static str,
    /// "spec '{slug}' approved — tasks seeded into the todo list, implementing (the run chain auto-continues)"
    pub cmd_spec_approved_tpl: &'static str,
    pub cmd_spec_already_approved: &'static str,
    /// "the spec has no '- [ ] task' lines yet — draft them first (/spec show)"
    pub cmd_spec_no_tasks: &'static str,
    pub cmd_spec_complete: &'static str,
    pub cmd_spec_read_only: &'static str,
    /// "✗ spec approve failed: {err}"
    pub cmd_spec_approve_fail_tpl: &'static str,
    /// "spec:\n{head}"
    pub cmd_spec_show_tpl: &'static str,
    /// "no active spec (/spec `<feature>` to start)"
    pub cmd_spec_none: &'static str,
    pub cmd_spec_list_empty: &'static str,
    pub cmd_spec_cleared: &'static str,
    /// "spec '{slug}' drafting — the agent writes .baiji/specs/{slug}.md; review it, then /spec approve"
    pub cmd_spec_drafting_tpl: &'static str,
    /// "✗ spec start failed: {err}"
    pub cmd_spec_start_fail_tpl: &'static str,
    /// goal 驱动
    /// "active goal: {goal}"
    pub cmd_goal_active_tpl: &'static str,
    /// "usage: /goal `<objective>` | /goal off"
    pub cmd_goal_usage: &'static str,
    pub cmd_goal_cleared: &'static str,
    /// experts 编排
    pub cmd_experts_on: &'static str,
    pub cmd_experts_off: &'static str,
    /// "✗ switch failed: {err}"
    pub cmd_swap_fail_tpl: &'static str,
    pub cmd_custom_url_vendor: &'static str,
    /// "✓ config applied: {vendor} · endpoint={endpoint} · model={model} (written to config)"
    pub cmd_applied_tpl: &'static str,
    /// "usage: /{name} `<task>` (delegate to the external {name} agent CLI)"
    pub cmd_external_usage_tpl: &'static str,
    // ---- 外部 agent ----
    /// "Delegate a task to the external {name} agent: /{name} `<task>`"
    pub external_usage_tpl: &'static str,
    pub external_interrupted: &'static str,
    // ---- 运行中不可用 ----
    pub busy_picker: &'static str,
    // ---- 向导 ----
    pub wizard_vendor_title: &'static str,
    /// "Choose an endpoint · {vendor} (Enter=select Esc=back)"
    pub wizard_endpoint_title_tpl: &'static str,
    /// "Enter the API key ({hint}; empty keeps the current one) · confirm in the input box"
    pub wizard_key_title_tpl: &'static str,
    pub wizard_model_title: &'static str,
    pub wizard_fetching: &'static str,
    pub wizard_model_manual_title: &'static str,
    /// "API key (recommended env var {env}; paste & Enter, empty keeps the current)"
    pub wizard_key_prompt_tpl: &'static str,
    pub wizard_manual_entry: &'static str,
    /// "model name (e.g. glm-4.7)"
    pub wizard_manual_prompt: &'static str,
    /// "→ pick the last entry “{manual}” to type it directly (Coding Plan endpoints often expose no model list)"
    pub wizard_fallback_hint_tpl: &'static str,
    /// "api — default endpoint (pay-as-you-go) · {note}"
    pub wizard_api_endpoint_tpl: &'static str,
    /// "failed to fetch models: {err}"
    pub wizard_models_error_tpl: &'static str,
}

/// 位置 {} 模板填充（format! 宏只接受字面量，动态模板走这里）
pub fn fill(tpl: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = tpl.to_string();
    for a in args {
        if let Some(pos) = out.find("{}") {
            out.replace_range(pos..pos + 2, &a.to_string());
        }
    }
    out
}

impl Strings {
    pub fn for_lang(lang: Lang) -> Self {
        match lang {
            Lang::En => Self::en(),
            Lang::Zh => Self::zh(),
        }
    }

    pub fn en() -> Self {
        Self {
            lang: Lang::En,
            input_placeholder: "Message · / commands · @path + Tab for files…",
            refs_title: "Review {} references · ~{} tokens",
            refs_paths: "↑↓ choose · Space mark · Tab insert · Esc cancel",
            refs_loading: "Reading references… Esc cancel",
            refs_keys: "y send once · Esc edit · ←→ pick · p pin · d drop · x exclude · c context",
            refs_truncated: "truncated",
            refs_empty: "No matching paths. Use a project-relative path.",
            refs_error: "Cannot attach {}. Check the path or use @@ for literal text.",
            refs_busy: "Finish or cancel the current run before attaching files. Draft kept.",
            input_running_title: " Esc to cancel · typing steers ",
            input_plan_title: " ⏸ Plan mode (read-only) · /plan off exits ",
            input_plan_await_title: " ⏸ /plan approve to execute · Esc to dismiss ",
            input_paste_placeholder_tpl: "[pasted {} lines]",
            input_send_hint: "⏎ send",
            steering_resubmit: "↻ sending the messages typed during the run as the next prompt",
            cmd_help_keys: "Keys: @path Tab complete · Enter review references · y send · Enter send · Shift+Enter / Alt+Enter / Ctrl+J / trailing \\ newline · ←→ Home/End Ctrl+A/E/U/K/W edit · ↑↓ history (Alt+↑ keeps the draft) · Shift+↑↓ PgUp/PgDn scroll · Ctrl+End bottom · Esc cancel run / clear draft / quit",
            status_ready: "ready",
            status_plan_readonly: "plan·RO",
            status_plan_await: "plan·go?",
            status_saved_tpl: "saved {} (~{} tok)",
            status_auto_tpl: "auto {}/{}",
            status_session_tpl: "session {}",
            welcome_tagline: "terminal AI coding agent",
            welcome_hint1: "Enter send · Shift+Enter newline · typing during a run steers · Esc cancel",
            welcome_hint2: "↑↓ history · PgUp/PgDn scroll · Ctrl+O sessions · F1 /help · Ctrl+C quit",
            todo_title: "Todos",
            todo_overflow_tpl: "… +{} more",
            confirm_title: " Confirm execution? ",
            confirm_warn_tpl: "⚠ Run tool {}",
            confirm_hidden_tpl: "↑↓ PgUp/PgDn · {}–{} / {}",
            file_create: "Create · {} B",
            file_proposed: "Proposed content",
            file_overwrite: "Overwrite existing file · {} → {} B",
            file_edit: "Edit · {} replacements · {} → {} B",
            confirm_keys: "y=allow  a=allow all this run  n=deny",
            confirm_bg_note: "runs in background (no timeout)",
            confirm_reason_title: "⚠ Irreversible — always asks (a = allow once):",
            tool_more_lines_tpl: "(+{} lines)",
            tool_edits_tpl: "({} edits)",
            diff_more_tpl: "… {} more changes …",
            diff_failed: "✗ not applied",
            picker_title: "Sessions",
            picker_archived: "Archive",
            picker_all: "all projects",
            picker_project: "this project",
            picker_keys: "Enter open · / search · a projects · r rename · f star · F starred · p pin · x archive/restore · v archives · s summary · e export · b fork current · Esc close",
            picker_rename: "Rename (Enter save, Esc cancel)",
            picker_search: "Search (Enter apply, clear to reset)",
            picker_searching: "Searching… Esc cancels",
            picker_export: "Export to .md or .json (Enter save, Esc cancel)",
            picker_exported: "Exported {} messages",
            picker_summary: "{} questions · {} tools · {}/{} tasks done\nFirst question  {}\nLatest answer  {}",
            picker_empty: "No sessions match these filters",
            picker_no_title: "(untitled)",
            subagents_title: "Subagents",
            subagents_inherit: "inherit",
            subagents_default: "default",
            subagents_all: "all",
            subagents_dirs_tpl: "Role dirs: {} (edit, then press r to hot-reload)",
            subagents_empty1: "(no roles yet) create <name>.md in the dirs below; frontmatter:",
            subagents_empty2: "name/description/tools/model/thinking/max_turns; body = system prompt",
            subagents_reloaded_tpl: "Reloaded {} subagent role(s) (effective on the next task call)",
            subagents_prompt_preview_tpl: "    prompt: {}…",
            run_cancelled: "cancelled",
            run_internal_error: "Internal error during the run.",
            run_error_tpl: "✗ error: {}",
            run_cancel_requested: "cancelling…",
            steering_prefix_tpl: "(steering) {}",
            auto_stopped_tpl: "⏹ auto-continue stopped: turn limit {} reached (todos open; continue manually)",
            auto_continue_tpl: "⏩ auto-continue ({}/{}): todos open, continuing (Esc stops)",
            plan_on: "⏸ plan mode ON (read-only) — write/edit/bash disabled; /plan off exits",
            plan_off: "▶ plan mode OFF, full tools restored",
            plan_awaiting: "⏸ Review the steps, then use /plan approve to execute. Type to refine or press Esc to dismiss.",
            plan_not_ready: "No plan is ready for approval. Ask for a ## Plan heading with numbered steps.",
            plan_execute_tpl: "⏩ executing the plan: {}",
            plan_confirm_cancelled: "approval cancelled (still in plan mode)",
            plan_steering_tpl: "(steering·plan) {}",
            plan_on_label: "on (read-only)",
            plan_off_label: "off",
            cmd_help_tpl: "Commands · {}",
            cmd_unknown_tpl: "Unknown command /{} · {}",
            cmd_blocked_config: "cannot change config while running — wait or press Esc",
            cmd_blocked_running: "cannot do this while running — press Esc first",
            cmd_fork_usage: "usage: /fork or /fork <turns-to-rewind>",
            cmd_fork_done_tpl: "branched → {} (rewound {} turns; original kept, switch back via the picker)",
            cmd_fork_fail_tpl: "✗ fork failed: {}",
            cmd_session_switched_tpl: "switched session {} · {}",
            preview_hint: "Read-only history · Esc to return · Resume from the original directory",
            cmd_session_fail_tpl: "✗ switch failed: {}",
            cmd_branch_done_tpl: "branched → {} (history inherited)",
            cmd_new_done_tpl: "new session {} started (original kept; Ctrl+O switches back)",
            cmd_new_fail_tpl: "✗ failed to start a new session: {}",
            cmd_compact_done_tpl: "compacted: {}-char summary · {} old tool result(s) stubbed (recover via expand)",
            cmd_compact_stubbed_tpl: "compacted: {} old tool result(s) stubbed (no summary needed)",
            cmd_compact_fail_tpl: "✗ compaction failed: {}",
            cmd_compact_nothing: "history too short, nothing to compact",
            cmd_busy: "session busy (running), try again later",
            cmd_session_info_tpl: "session {}\ncreated: {}\ntitle: {}\nproject: {}\nforked from: {}\nmessages: {} · todos: {}",
            cmd_todos_empty: "no todo list (the model can create one with the todo tool)",
            cmd_todos_tpl: "todos:\n{}",
            cmd_usage_tpl: "context: {} tokens · tool calls: {}\nsaved by compression: {} · auto-continue: {}/{}\nhistory: {} msgs · model: {}",
            cmd_no_data: "no data yet",
            cmd_tasks_disabled: "background jobs not enabled (no JobRegistry wired)",
            cmd_tasks_empty: "no background jobs",
            cmd_tasks_tpl: "background jobs:\n{}",
            cmd_kill_done_tpl: "stopped job #{}",
            cmd_kill_missing_tpl: "no running job #{} (see /tasks)",
            cmd_kill_usage: "usage: /kill <id> (see /tasks)",
            cmd_thinking_status_tpl: "current thinking level: {}\nusage: /thinking <minimal|low|medium|high> or /thinking off\nAnthropic maps to thinking.budget_tokens; OpenAI to reasoning_effort / reasoning.effort",
            cmd_thinking_set_tpl: "thinking set to {} (effective on the next request, saved to config)",
            cmd_thinking_usage: "usage: /thinking <minimal|low|medium|high|off>",
            cmd_config_save_fail_tpl: "✗ failed to save config: {}",
            cmd_spec_usage: "usage: /spec [design|stages] <feature> | /spec check | /spec answer <reply> | /spec approve | /spec show | /spec list | /spec done | /spec off",
            cmd_spec_approved_tpl: "Spec '{}' approved. Tasks merged with existing progress. Starting implementation.",
            cmd_spec_complete: "These tasks are already complete. Nothing was started.",
            cmd_spec_read_only: "Use /plan off before drafting or approving a spec.",
            cmd_spec_already_approved: "This spec has already been approved. Task progress is unchanged.",
            cmd_spec_no_tasks: "the spec has no '- [ ] task' lines yet — draft them first (/spec show)",
            cmd_spec_approve_fail_tpl: "✗ spec approve failed: {}",
            cmd_spec_show_tpl: "spec:\n{}",
            cmd_spec_none: "no active spec (/spec <feature> to start)",
            cmd_spec_list_empty: "(no spec files yet)",
            cmd_spec_cleared: "spec cleared (file kept on disk)",
            cmd_spec_drafting_tpl: "spec '{}' drafting — the agent writes .baiji/specs/{}.md; review it, then /spec approve",
            cmd_spec_start_fail_tpl: "✗ spec start failed: {}",
            cmd_goal_active_tpl: "active goal: {}",
            cmd_goal_usage: "usage: /goal <objective> | /goal off",
            cmd_goal_cleared: "goal cleared",
            cmd_experts_on: "Experts mode ON — work is orchestrated via expert subagents (see ## Experts mode in the system prompt)",
            cmd_experts_off: "Experts mode OFF",
            cmd_swap_fail_tpl: "✗ switch failed: {}",
            cmd_custom_url_vendor: "Custom base_url in use. Change vendor and base_url together in ~/.baiji/config.json.",
            cmd_applied_tpl: "✓ config applied: {} · endpoint={} · model={} (written to config)",
            cmd_external_usage_tpl: "usage: /{} <task> (delegates to the external {} agent CLI)",
            external_usage_tpl: "Delegate a task to the external {} agent: /{} <task>",
            external_interrupted: "[cancelled] external agent interrupted by the user",
            busy_picker: "cannot open the session picker while running — press Esc first",
            wizard_vendor_title: " Choose a vendor (Enter=select Esc=cancel) ",
            wizard_endpoint_title_tpl: " Choose an endpoint · {} (Enter=select Esc=back) ",
            wizard_key_title_tpl: " Enter the API key ({} hint; empty keeps the current) · confirm in the input box ",
            cmd_config_busy: "Another client is saving settings. Try again.",
            cmd_config_changed: "Model settings changed on disk. Restart baiji before switching models.",
            wizard_fetching: "Fetching models…",
            wizard_model_title: " Choose a model (Enter=use last=manual input Esc=back) ",
            wizard_model_manual_title: " Type a model name (confirm with Enter in the input box) ",
            wizard_key_prompt_tpl: "API key (recommended env var {}; paste and Enter, empty keeps the current)",
            wizard_manual_entry: "✏ type a model name…",
            wizard_manual_prompt: "model name (e.g. glm-4.7)",
            wizard_fallback_hint_tpl: "→ pick the last entry “{}” to type it directly (Coding Plan endpoints often expose no model list)",
            wizard_api_endpoint_tpl: "api — default endpoint (pay-as-you-go) · {}",
            wizard_models_error_tpl: "failed to fetch models: {}",
        }
    }

    pub fn zh() -> Self {
        Self {
            lang: Lang::Zh,
            input_placeholder: "输入消息 · / 命令 · @路径 + Tab 引用文件…",
            refs_title: "预览 {} 项引用 · 约 {} tokens",
            refs_paths: "↑↓ 选择 · 空格多选 · Tab 插入 · Esc 取消",
            refs_loading: "正在读取引用… Esc 取消",
            refs_keys: "y 发送 · Esc 编辑 · ←→ 选择 · p 固定 · d 移除 · x 排除 · c 用量",
            refs_truncated: "已截断",
            refs_empty: "没有匹配的路径，请使用项目内相对路径。",
            refs_error: "无法引用 {}。请检查路径，或用 @@ 保留普通文本。",
            refs_busy: "本轮结束或取消后才能添加引用，已保留草稿。",
            input_running_title: " Esc 取消 · 输入可补充要求 ",
            input_plan_title: " ⏸ 计划模式（只读） · /plan off 退出 ",
            input_plan_await_title: " ⏸ /plan approve 执行计划 · Esc 取消审批 ",
            input_paste_placeholder_tpl: "[已粘贴 {} 行]",
            input_send_hint: "⏎ 发送",
            steering_resubmit: "↻ 运行期间输入的消息作为下一条提问发送",
            cmd_help_keys: "按键：@路径 Tab 补全 · Enter 预览引用 · y 确认 · Enter 发送 · Shift+Enter / Alt+Enter / Ctrl+J / 行尾 \\ 换行 · ←→ Home/End Ctrl+A/E/U/K/W 编辑 · ↑↓ 历史（Alt+↑ 保留草稿） · Shift+↑↓ PgUp/PgDn 滚动 · Ctrl+End 回底 · Esc 取消运行/清空草稿/退出",
            status_ready: "就绪",
            status_plan_readonly: "计划·只读",
            status_plan_await: "计划·待执行",
            status_saved_tpl: "省 {} (~{} tok)",
            status_auto_tpl: "接力 {}/{}",
            status_session_tpl: "会话 {}",
            welcome_tagline: "terminal AI coding agent · 终端 AI 编程助手",
            welcome_hint1: "Enter 发送 · Shift+Enter 换行 · 运行中可补充要求 · Esc 取消",
            welcome_hint2: "↑↓ 历史 · PgUp/PgDn 滚动 · Ctrl+O 会话 · F1 /help 帮助 · Ctrl+C 退出",
            todo_title: "任务清单",
            todo_overflow_tpl: "… 还有 {} 项",
            confirm_title: " 确认执行? ",
            confirm_warn_tpl: "⚠ 执行工具 {}",
            confirm_hidden_tpl: "↑↓ 翻阅 PgUp/PgDn · {}–{} / {}",
            file_create: "新建文件 · {} 字节",
            file_proposed: "拟写入内容",
            file_overwrite: "覆盖已有文件 · {} → {} 字节",
            file_edit: "编辑文件 · 替换 {} 处 · {} → {} 字节",
            confirm_keys: "y=允许  a=本次全部允许  n=拒绝",
            confirm_bg_note: "后台运行（无超时）",
            confirm_reason_title: "⚠ 不可逆操作——每次都会确认（a 仅本次允许）：",
            tool_more_lines_tpl: "(+{} 行)",
            tool_edits_tpl: "({} 处修改)",
            diff_more_tpl: "… 另有 {} 处改动 …",
            diff_failed: "✗ 未应用",
            picker_title: "会话",
            picker_archived: "归档",
            picker_all: "全部项目",
            picker_project: "当前项目",
            picker_keys: "Enter 打开 · / 搜索 · a 切换项目 · r 改名 · f 收藏 · F 只看收藏 · p 置顶 · x 归档/还原 · v 查看归档 · s 摘要 · e 导出 · b 分叉当前会话 · Esc 关闭",
            picker_rename: "重命名（Enter 保存，Esc 取消）",
            picker_search: "搜索（Enter 应用，清空重置）",
            picker_searching: "搜索中… Esc 取消",
            picker_export: "导出到 .md 或 .json（Enter 保存，Esc 取消）",
            picker_exported: "已导出 {} 条消息",
            picker_summary: "提问 {} · 工具 {} · 已完成待办 {}/{}\n首问  {}\n最近回答  {}",
            picker_empty: "没有符合条件的会话",
            picker_no_title: "(无标题)",
            subagents_title: "Subagents · 子代理",
            subagents_inherit: "继承",
            subagents_default: "默认",
            subagents_all: "全部",
            subagents_dirs_tpl: "角色目录: {}（编辑后按 r 热重载）",
            subagents_empty1: "（尚无角色）在下列目录创建 <name>.md：frontmatter 声明",
            subagents_empty2: "name/description/tools/model/thinking/max_turns，正文为该角色的系统提示",
            subagents_reloaded_tpl: "已重载子代理角色：{} 个（下一次 task 调用生效）",
            subagents_prompt_preview_tpl: "    提示词: {}…",
            run_cancelled: "已取消",
            run_internal_error: "运行期间发生内部错误。",
            run_error_tpl: "✗ 出错: {}",
            run_cancel_requested: "已请求取消…",
            steering_prefix_tpl: "（补充要求）{}",
            auto_stopped_tpl: "⏹ 自动接力停止：达到轮次上限 {}（仍有待办未完成，可手动继续）",
            auto_continue_tpl: "⏩ 自动接力（轮次 {}/{}）：待办未完成，继续任务（Esc 可停）",
            plan_on: "⏸ 计划模式已开启（只读）— 写/编辑/bash 被禁用；/plan off 退出",
            plan_off: "▶ 计划模式已关闭，恢复完整工具",
            plan_awaiting: "⏸ 审阅后用 /plan approve 执行，输入新要求可修改计划，Esc 取消审批。",
            plan_not_ready: "当前没有待批准的计划。请让模型在“## 计划”标题下列出编号步骤。",
            plan_execute_tpl: "⏩ 执行计划：{}",
            plan_confirm_cancelled: "已取消执行确认（仍处于计划模式）",
            plan_steering_tpl: "（补充要求·规划）{}",
            plan_on_label: "开启（只读）",
            plan_off_label: "关闭",
            cmd_help_tpl: "命令 · {}",
            cmd_unknown_tpl: "未知命令 /{} · {}",
            cmd_blocked_config: "运行中不可修改配置，请先等待或 Esc 取消",
            cmd_blocked_running: "运行中无法操作，先按 Esc 取消",
            cmd_fork_usage: "用法：/fork 或 /fork <回退轮数>",
            cmd_fork_done_tpl: "已分叉 → {}（回退 {} 轮；原会话保留，可用会话选择器切回）",
            cmd_fork_fail_tpl: "✗ 分叉失败: {}",
            cmd_session_switched_tpl: "已切换会话 {} · {}",
            preview_hint: "只读历史 · Esc 返回 · 请在原项目目录中继续会话",
            cmd_session_fail_tpl: "✗ 切换会话失败: {}",
            cmd_branch_done_tpl: "已从当前会话分叉 → {}（历史已继承）",
            cmd_new_done_tpl: "已开新会话 {}（原会话保留，Ctrl+O 可切回）",
            cmd_new_fail_tpl: "✗ 开新会话失败: {}",
            cmd_compact_done_tpl: "压缩完成：摘要 {} 字符 · stub 化 {} 条旧工具结果（可用 expand 取回）",
            cmd_compact_stubbed_tpl: "压缩完成：stub 化 {} 条旧工具结果（无需摘要）",
            cmd_compact_fail_tpl: "✗ 压缩失败: {}",
            cmd_compact_nothing: "历史太短，没有可压缩的内容",
            cmd_busy: "会话忙（运行中），稍后再试",
            cmd_session_info_tpl: "session {}\n创建: {}\n标题: {}\n项目: {}\n分叉自: {}\n消息: {} 条 · todo: {} 条",
            cmd_todos_empty: "当前没有任务清单（模型可用 todo 工具创建）",
            cmd_todos_tpl: "任务清单：\n{}",
            cmd_usage_tpl: "上下文: {} tokens · 工具调用: {} 次\n压缩节省: {} · 自动接力: {}/{}\n历史消息: {} 条 · 模型: {}",
            cmd_no_data: "尚无数据",
            cmd_tasks_disabled: "后台任务未启用（未接入 JobRegistry）",
            cmd_tasks_empty: "没有后台任务",
            cmd_tasks_tpl: "后台任务：\n{}",
            cmd_kill_done_tpl: "已停止后台任务 #{}",
            cmd_kill_missing_tpl: "未找到运行中的任务 #{}（/tasks 查看列表）",
            cmd_kill_usage: "用法：/kill <id>（id 见 /tasks）",
            cmd_thinking_status_tpl: "当前思考级别: {}\n用法：/thinking <minimal|low|medium|high>，或 /thinking off 关闭\nAnthropic 端点映射 thinking.budget_tokens，OpenAI 系映射 reasoning_effort / reasoning.effort",
            cmd_thinking_set_tpl: "思考级别已设为 {}（下一次请求生效，已写入配置）",
            cmd_thinking_usage: "用法：/thinking <minimal|low|medium|high|off>",
            cmd_config_save_fail_tpl: "✗ 配置保存失败: {}",
            cmd_spec_usage: "用法：/spec [design|stages] <特性描述> | /spec check | /spec answer <回答> | /spec approve | /spec show | /spec list | /spec done | /spec off",
            cmd_spec_approved_tpl: "规格「{}」已批准，待办已合并并保留原有进度，开始实施。",
            cmd_spec_complete: "这些任务已全部完成，未启动实施。",
            cmd_spec_read_only: "请先用 /plan off 退出只读模式，再起草或批准规格。",
            cmd_spec_already_approved: "该规格已批准，原有任务进度保持不变。",
            cmd_spec_no_tasks: "spec 中还没有 '- [ ] task' 任务行 — 请先起草（/spec show 查看）",
            cmd_spec_approve_fail_tpl: "✗ spec 批准失败: {}",
            cmd_spec_show_tpl: "spec 内容：\n{}",
            cmd_spec_none: "当前没有激活的 spec（/spec <特性描述> 开始）",
            cmd_spec_list_empty: "（尚无 spec 文件）",
            cmd_spec_cleared: "spec 已清除（文件保留在磁盘）",
            cmd_spec_drafting_tpl: "spec '{}' 起草中 — 代理将写入 .baiji/specs/{}.md；审阅后执行 /spec approve",
            cmd_spec_start_fail_tpl: "✗ spec 启动失败: {}",
            cmd_goal_active_tpl: "当前目标: {}",
            cmd_goal_usage: "用法：/goal <目标> | /goal off",
            cmd_goal_cleared: "目标已清除",
            cmd_experts_on: "专家模式已开启 — 工作经专家子代理编排（见系统提示中的 ## Experts mode）",
            cmd_experts_off: "专家模式已关闭",
            cmd_swap_fail_tpl: "✗ 切换失败: {}",
            cmd_custom_url_vendor: "正在使用自定义地址，请在 ~/.baiji/config.json 中一起调整 vendor 和 base_url。",
            cmd_applied_tpl: "✓ 配置已生效：{} · endpoint={} · model={}（已写入配置文件）",
            cmd_external_usage_tpl: "用法：/{} <任务描述>（委托给外部 {} agent CLI）",
            external_usage_tpl: "委托任务给外部 {} agent：/{} <任务描述>",
            external_interrupted: "[已取消] 外部 agent 被用户中断",
            busy_picker: "运行中无法打开会话选择器，先按 Esc 取消",
            wizard_vendor_title: " 选择厂商 (Enter=选择 Esc=取消) ",
            wizard_endpoint_title_tpl: " 选择端点 · {} (Enter=选择 Esc=返回) ",
            wizard_key_title_tpl: " 输入 API Key（{} 提示；留空沿用现有）· 输入框回车确认 ",
            cmd_config_busy: "其他客户端正在保存配置，请稍后重试。",
            cmd_config_changed: "磁盘上的模型配置已变更，请重启 baiji 再切换模型。",
            wizard_fetching: "正在获取模型列表…",
            wizard_model_title: " 选择模型 (Enter=使用 末项=手动输入 Esc=返回) ",
            wizard_model_manual_title: " 手动输入模型名（输入框回车确认） ",
            wizard_key_prompt_tpl: "API Key（推荐环境变量 {}；直接粘贴回车，留空沿用现有）",
            wizard_manual_entry: "✏ 手动输入模型名…",
            wizard_manual_prompt: "模型名称（如 glm-4.7）",
            wizard_fallback_hint_tpl: "→ 请选末项「{}」直接指定（Coding Plan 端点常无列表接口）",
            wizard_api_endpoint_tpl: "api — 默认端点（按量付费）· {}",
            wizard_models_error_tpl: "模型列表获取失败：{}",
        }
    }
}

impl Lang {
    pub(crate) fn refs_removed(self) -> &'static str {
        match self {
            Self::En => {
                "All attachments removed. y sends the original text, including any @paths. Esc returns to editing."
            }
            Self::Zh => "附件已全部移除。按 y 仅发送原始文字（仍含原有 @路径），Esc 返回编辑。",
        }
    }

    pub(crate) fn context_usage(self) -> &'static str {
        match self {
            Self::En => "/context · /context pin|unpin|exclude|include @path",
            Self::Zh => "/context · /context pin|unpin|exclude|include @路径",
        }
    }

    pub(crate) fn context_title(self) -> &'static str {
        match self {
            Self::En => "Context · token estimates",
            Self::Zh => "上下文 · Token 估算",
        }
    }

    pub(crate) fn context_close(self, review: bool) -> &'static str {
        match (self, review) {
            (Self::En, true) => "c back to review · Esc edit",
            (Self::Zh, true) => "c 返回预览 · Esc 编辑草稿",
            (Self::En, false) => "↑↓ PgUp/PgDn scroll · Esc close",
            (Self::Zh, false) => "↑↓ PgUp/PgDn 滚动 · Esc 关闭",
        }
    }

    pub(crate) fn context_summary(
        self,
        report: Option<baiji_harness::ContextReport>,
        cost: Option<usize>,
        rules: &baiji_app::references::Selection,
        observed: u64,
        saved: u64,
    ) -> String {
        let t = |en: &'static str, zh: &'static str| if self == Self::En { en } else { zh };
        let mut rows = vec![];
        let number = |n: Option<usize>| n.map_or_else(|| "—".to_owned(), |v| v.to_string());
        if let Some(r) = report {
            let total = number(cost.map(|n| r.total(n)));
            let remaining = number(cost.and_then(|n| r.remaining(n)));
            let budget = number((r.budget > 0).then_some(r.budget));
            rows.push(format!(
                "{} {total} / {budget}    {} {remaining}",
                t("Estimated input / run budget", "预计输入 / 运行预算"),
                t("Available", "可用")
            ));
            if let Some(cost) = cost
                && r.budget > 0
            {
                let blocks = (r.total(cost).saturating_mul(28) / r.budget).min(28);
                rows.push(format!(
                    "{}{}   {} {}",
                    "█".repeat(blocks),
                    "░".repeat(28 - blocks),
                    t("Output reserve", "输出预留"),
                    r.output_reserve
                ));
            }
            rows.push(String::new());
            for (label, tokens) in [
                (t("System prompt", "系统提示"), r.system),
                (t("Project instructions", "项目指令"), r.project),
                (t("Tool definitions", "工具定义"), r.schemas),
                (t("Chat and tool calls", "历史对话与工具调用"), r.history),
                (t("Tool results", "工具结果"), r.results),
            ] {
                rows.push(format!("  {tokens:>8}   {label}"));
            }
        } else {
            rows.push(
                t(
                    "Session busy. Reopen after the run for the full breakdown.",
                    "会话忙，运行结束后重新打开可查看完整构成。",
                )
                .into(),
            );
        }
        rows.push(format!(
            "  {:>8}   {}",
            number(cost),
            t("Attachments", "附件")
        ));
        if cost.is_none() {
            rows.push(
                t(
                    "Pinned files unavailable. Check paths or limits and unpin as needed.",
                    "固定项读取失败，请检查路径、容量限制或取消固定。",
                )
                .into(),
            );
        }
        if let Some(r) = report {
            rows.push(
                t(
                    "Excludes unsent message text. Provider usage may differ.",
                    "未计入待发送的消息正文。实际用量以供应商为准。",
                )
                .into(),
            );
            rows.push(String::new());
            if let Some(threshold) = r.compact_at {
                let load = number(cost.map(|n| r.compaction_load.saturating_add(n)));
                rows.push(format!(
                    "{} {load} / {threshold}   {} {}",
                    t("Compaction load / threshold", "压缩计量 / 阈值"),
                    t("Keep recent turns", "保留最近轮次"),
                    r.keep_turns
                ));
            } else {
                rows.push(t("Automatic pre-run compaction off", "运行前自动压缩已关闭").into());
            }
            rows.push(format!(
                "{} {}   {} {}",
                t("Summaries", "历史摘要"),
                r.summaries,
                t("Stubbed results", "已折叠工具结果"),
                r.stubs
            ));
        }
        rows.push(format!(
            "{} {}   {} ~{saved}",
            t("Last provider usage", "上次上报用量"),
            number((observed > 0).then_some(observed as usize)),
            t("Tool compression saved", "工具压缩节省")
        ));
        for (label, items) in [
            (t("Pinned", "固定"), rules.pins().to_vec()),
            (
                t("Excluded", "排除"),
                rules
                    .exclusions()
                    .iter()
                    .map(|p| baiji_app::references::mention(&p.to_string_lossy()))
                    .collect(),
            ),
            (
                t("Recent", "最近引用"),
                rules
                    .recent()
                    .iter()
                    .map(|p| baiji_app::references::mention(p))
                    .collect(),
            ),
        ] {
            rows.push(format!("\n{label} ({})", items.len()));
            rows.extend(items.into_iter().map(|item| format!("  {item}")));
        }
        rows.push(format!("\n{}", self.context_usage()));
        rows.push(
            t(
                "Session only. Exclusions apply to attachments, not tools.",
                "仅当前会话生效。排除规则只作用于附件，不限制工具读取。",
            )
            .into(),
        );
        rows.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lang_parse_and_default() {
        assert_eq!(
            Lang::default(),
            Lang::En,
            "English is the default UI language"
        );
        assert_eq!(Lang::parse("en"), Some(Lang::En));
        assert_eq!(Lang::parse("ZH"), Some(Lang::Zh));
        assert_eq!(Lang::parse("中文"), Some(Lang::Zh));
        assert_eq!(Lang::parse("xx"), None);
    }

    #[test]
    fn test_strings_cover_both_languages() {
        // 两个语言包字段一一对应（同结构体天然保证）；抽查关键差异
        let en = Strings::en();
        let zh = Strings::zh();
        assert_eq!(en.status_ready, "ready");
        assert_eq!(zh.status_ready, "就绪");
        assert_ne!(en.input_placeholder, zh.input_placeholder);
        assert!(en.cmd_help_tpl.contains("Commands"));
        assert!(zh.cmd_help_tpl.contains("命令"));
    }

    #[test]
    fn test_todo_panel_and_send_hint_strings() {
        // todo 面板标题与输入框 footer 的发送提示（en/zh 各一套，语义一致）
        let en = Strings::en();
        let zh = Strings::zh();
        assert_eq!(en.todo_title, "Todos");
        assert_eq!(zh.todo_title, "任务清单");
        assert_ne!(en.input_send_hint, zh.input_send_hint);
        assert!(en.input_send_hint.contains("send"));
        assert!(zh.input_send_hint.contains("发送"));
    }
}
