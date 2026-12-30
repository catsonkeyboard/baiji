use super::Lang;
use baiji_harness::{FailureKind, VerificationSummary};

pub(crate) struct HistoryStrings {
    pub operations: &'static str,
    pub hunks: &'static str,
    pub redo: &'static str,
    pub storage: &'static str,
    pub enable: &'static str,
    pub disable: &'static str,
    pub drop_mark: &'static str,
    pub confirm: &'static str,
    pub failed: &'static str,
    pub compare: &'static str,
    pub same: &'static str,
    pub different: &'static str,
    pub budget: &'static str,
    pub no_changes: &'static str,
    pub verification: &'static str,
}
impl Lang {
    pub(crate) fn histories(self) -> HistoryStrings {
        match self {
            Self::En => HistoryStrings {
                operations: "Task · operation · tool · path   /changes <task> · /changes op <id> · /undo op <id>",
                hunks: "Line blocks for operation {} · /undo hunk {} <number>",
                redo: "Redo · Files {} · Recreate {}",
                storage: "Checkpoint storage {} · {} / {} MiB · {} marks · {} operations · {} redo",
                enable: "Enable local storage? Plaintext snapshots since the earliest checkpoint are saved for this project and session. They may contain secrets.",
                disable: "Disable storage and delete this session's saved checkpoint file? The active in-memory history remains.",
                drop_mark: "Drop checkpoint {}? This does not change workspace files.",
                confirm: "y confirm · n/Esc cancel",
                failed: "Checkpoint storage out of sync · {}",
                compare: "Latest two checks · passed {} · elapsed {} ms",
                same: "Same check commands",
                different: "Different or unknown check commands. Compare coverage first.",
                budget: "Repair budget · {} attempts · {} extra turns (0 shares the task limit) · {} task turns",
                no_changes: "No tracked files in this task. Use /verify for the whole workspace.",
                verification: "Recent verification results · newest first",
            },
            Self::Zh => HistoryStrings {
                operations: "任务 · 操作 · 工具 · 路径   /changes <任务号> · /changes op <操作号> · /undo op <操作号>",
                hunks: "操作 {} 的变更块 · /undo hunk {} <块号>",
                redo: "重做 · {} 个文件 · 重新创建 {} 个文件",
                storage: "检查点落盘 {} · {} / {} MiB · {} 个检查点 · {} 次操作 · {} 组可重做",
                enable: "开启持久化？从最早检查点起的文件快照将按项目和会话以明文保存在本机，可能包含敏感信息。",
                disable: "关闭持久化并删除当前会话已保存的检查点文件？保留内存中的变更历史。",
                drop_mark: "移除检查点 {}？不会修改工作区文件。",
                confirm: "y 确认 · n/Esc 取消",
                failed: "检查点未同步到磁盘 · {}",
                compare: "最近两次验证 · 通过项变化 {} · 耗时变化 {} ms",
                same: "检查命令相同",
                different: "检查命令不同或无法确认，请先对比覆盖范围。",
                budget: "修复预算 · 最多 {} 次 · 修复总轮数上限 {}（0 表示只受任务上限约束）· 任务上限 {} 轮",
                no_changes: "本任务暂无可验证的文件变更。用 /verify 验证整个工作区。",
                verification: "最近验证结果 · 最新在前",
            },
        }
    }

    pub(crate) fn class(self, kind: FailureKind) -> &'static str {
        if self == Self::En {
            return kind.label();
        }
        match kind {
            FailureKind::Environment => "环境或依赖",
            FailureKind::Build => "构建",
            FailureKind::Lint => "格式或静态检查",
            FailureKind::Runtime => "运行时异常",
            FailureKind::Behavior => "行为断言",
            FailureKind::Test => "测试",
            FailureKind::Configuration => "配置",
            FailureKind::Command => "命令执行",
            FailureKind::Policy => "权限或前置条件",
            FailureKind::Timeout => "超时",
            FailureKind::Interrupted => "中断",
        }
    }
    pub(crate) fn result_line(self, summary: &VerificationSummary) -> String {
        let label = self.saved_check(summary);
        let status = label
            .split_once(" · ")
            .map_or(label.as_str(), |(_, body)| body);
        let mut text = format!("{status} · {} ms", summary.duration_ms);
        if let Some(kind) = summary.failure {
            text.push_str(&format!(" · {}", self.class(kind)));
        }
        text
    }
}
