use super::Lang;
use baiji_app::subagent_runs::State;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Word {
    Jobs,
    Roles,
    Summary,
    Empty,
    JobsKeys,
    RoleKeys,
    SummaryKeys,
    DetailKeys,
    Cancel,
    Retry,
    Unavailable,
    Invalid,
    Fixed,
    Model,
    Reset,
    Busy,
    Reloaded,
    Usage,
    Confirm,
    Approval,
    Default,
    Turn,
    Tools,
    RetryCount,
    Tokens,
    Waiting,
    Elapsed,
    Attempt,
    Truncated,
    Discarded,
    Batch,
    Focus,
    Shared,
    Confirmed,
    Rejected,
    Disputed,
    Inconclusive,
    Votes,
    Budget,
    Failure,
    Local,
    RetryOf,
    NoOutput,
    Active,
    Requested,
    Limit,
    LimitSet,
    BadLimit,
}
impl Lang {
    pub(crate) fn child(self, w: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match w {
            Jobs => ("Tasks", "任务"),
            Roles => ("Roles", "角色"),
            Summary => ("Results", "汇总"),
            Empty => ("No subagent tasks in this session", "本会话还没有子任务"),
            JobsKeys => (
                "↑↓ select · Enter output · x cancel · t retry · Tab views · Esc close",
                "↑↓ 选择 · Enter 输出 · x 取消 · t 重试 · Tab 切换 · Esc 关闭",
            ),
            RoleKeys => (
                "↑↓ select · r reload · Tab views · Esc close",
                "↑↓ 选择 · r 重载角色 · Tab 切换 · Esc 关闭",
            ),
            SummaryKeys => (
                "↑↓ scroll · PgUp/PgDn page · Tab views · Esc close",
                "↑↓ 滚动 · PgUp/PgDn 翻页 · Tab 切换 · Esc 关闭",
            ),
            DetailKeys => (
                "↑↓ scroll · x cancel · t retry · Esc back",
                "↑↓ 滚动 · x 取消 · t 重试 · Esc 返回",
            ),
            Cancel => ("Cancel only this subtask?", "仅取消此子任务？"),
            Retry => (
                "Retry with the current model settings? This may consume tokens. Results stay in this panel.",
                "使用当前模型设置重试？可能消耗额度，结果仅在此面板显示。",
            ),
            Confirm => ("y confirm · n/Esc back", "y 确认 · n/Esc 返回"),
            Approval => (
                "Approval pending. Close this panel with Esc to review it.",
                "有待审批操作。按 Esc 关闭面板后处理。",
            ),
            Unavailable => (
                "This task is unavailable or its state has changed.",
                "任务不可用或状态已变化。",
            ),
            Invalid => ("Check the role and model ID.", "请检查角色名和模型 ID。"),
            Fixed => (
                "Global subagent routing takes precedence. See /route.",
                "全局子代理路由优先，详见 /route。",
            ),
            Model => ("Model override for this session", "本会话模型已设置"),
            Reset => ("Model override cleared", "已清除本会话模型设置"),
            Busy => (
                "Wait for the task and any pending approvals to finish.",
                "请等待当前任务和待审批操作结束。",
            ),
            Reloaded => ("Roles reloaded", "已重载角色"),
            Usage => (
                "/subagents [jobs|roles|summary|show ID|cancel ID|retry ID|model ROLE MODEL|limit N|reload]",
                "/subagents [jobs|roles|summary|show 编号|cancel 编号|retry 编号|model 角色 模型|limit N|reload]",
            ),
            Default => ("default", "默认"),
            Turn => ("Turn", "轮次"),
            Tools => ("Tools", "工具"),
            RetryCount => ("Network retries", "网络重试"),
            Tokens => ("Tokens in/out", "输入/输出 Token"),
            Waiting => ("Queued", "排队"),
            Elapsed => ("Elapsed", "耗时"),
            Attempt => ("Attempts", "执行次数"),
            Truncated => ("Output truncated", "输出已截断"),
            Discarded => ("Older attempts omitted", "已省略的历史记录"),
            Focus => ("Review files", "调查文件"),
            Confirmed => ("Reviewers agree", "共同支持"),
            Rejected => ("Reviewers object", "共同反对"),
            Disputed => ("Disputed · check sources", "结论分歧 · 请核对依据"),
            Inconclusive => ("Insufficient evidence", "证据不足"),
            Votes => ("Pass / fail / missing", "支持 / 反对 / 缺失"),
            Shared => ("Shared review · reconcile", "共同调查 · 需核对"),
            Budget => ("Child budget", "子任务预算"),
            Batch => ("Batch", "批次"),
            Failure => ("Failure", "失败原因"),
            Local => (
                "The latest result for each task is shown. Usage includes previous attempts.",
                "每项显示最新结果，用量包含之前的尝试。",
            ),
            RetryOf => ("Retry of", "重试来源"),
            NoOutput => ("No answer yet", "暂无回答"),
            Active => ("Active", "进行中"),
            Limit => ("Session limit", "会话并发上限"),
            LimitSet => (
                "Session limit updated. Shared slots still apply.",
                "已更新会话并发上限，仍受共享配额约束。",
            ),
            BadLimit => (
                "Use /subagents limit 1–8 or auto.",
                "请使用 /subagents limit 1～8 或 auto。",
            ),
            Requested => ("Role model", "角色模型"),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn child_state(self, state: State) -> &'static str {
        if self == Self::En {
            return state.name();
        }
        match state {
            State::Queued => "排队中",
            State::Running => "运行中",
            State::Stopping => "正在取消",
            State::Completed => "已完成",
            State::Failed => "失败",
            State::Cancelled => "已取消",
            State::Denied => "已拒绝",
            State::Skipped => "已跳过",
        }
    }
}
