use super::Lang;
use baiji_app::usage::{Budget, Group, Level, Period};

#[derive(Clone, Copy)]
pub(crate) enum Word {
    Title,
    Current,
    All,
    ThisSession,
    Loading,
    Failure,
    Disabled,
    Empty,
    Keys,
    Usage,
    Overview,
    Requests,
    Estimated,
    Input,
    Output,
    Read,
    Write,
    Tools,
    Failed,
    ToolSaved,
    ContextSaved,
    Expense,
    Unpriced,
    Partial,
    BudgetOff,
    Scope,
    Threshold,
    Day,
    Month,
    Incomplete,
    NoHistory,
    Warning,
    Exceeded,
    Normal,
    Dropped,
    Skipped,
    Omitted,
    Approval,
}
impl Lang {
    pub(crate) fn usage_word(self, w: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match w {
            Title => ("Usage & cost", "使用量与成本"),
            Current => ("Current project", "当前项目"),
            All => ("All projects", "全部项目"),
            ThisSession => ("This session", "当前会话"),
            Loading => (
                "Reading local usage…  Esc close",
                "正在读取本地用量…  Esc 关闭",
            ),
            Failure => (
                "Usage history unavailable. Check ~/.baiji/usage.",
                "无法读取用量记录，请检查 ~/.baiji/usage。",
            ),
            Disabled => (
                "Recording off. Showing previously saved data.",
                "记录已关闭，仅展示此前保存的数据。",
            ),
            Empty => ("No matching records", "所选范围暂无记录"),
            Keys => (
                "Tab/1–8 view · ↑↓ select · t today · w 7 days · m month · a all dates · p projects · c session · F5 refresh · Esc close",
                "Tab/1–8 切换 · ↑↓ 选择 · t 今天 · w 近七天 · m 本月 · a 全部日期 · p 项目范围 · c 当前会话 · F5 刷新 · Esc 关闭",
            ),
            Usage => (
                "/usage [summary|session|project|model|vendor|date|source|budget] [today|week|month|all]",
                "/usage [summary|session|project|model|vendor|date|source|budget] [today|week|month|all]",
            ),
            Overview => ("Active session snapshot", "当前会话快照"),
            Requests => ("Model requests", "模型请求"),
            Estimated => ("Estimated requests", "估算用量的请求"),
            Input => ("Input tokens", "输入 Token"),
            Output => ("Output tokens", "输出 Token"),
            Read => ("Cache reads", "缓存读取"),
            Write => ("Cache writes", "缓存写入"),
            Tools => ("Tool calls", "工具调用"),
            Failed => ("Failed tools", "工具失败"),
            ToolSaved => ("Tool compression", "工具压缩节省"),
            ContextSaved => ("Context reduction", "上下文缩减"),
            Expense => ("Estimated cost", "估算费用"),
            Unpriced => ("Unpriced requests", "未计价请求"),
            Partial => (
                "Only priced requests are included. Set usage.prices in global config.",
                "仅统计已计价请求。请在全局配置中设置 usage.prices。",
            ),
            BudgetOff => (
                "No budgets. Set daily_tokens, monthly_tokens, daily_cost or monthly_cost in global usage settings.",
                "未设置预算。请在全局 usage 配置中设置 daily_tokens、monthly_tokens、daily_cost 或 monthly_cost。",
            ),
            Scope => ("Current budget scope", "当前预算范围"),
            Threshold => ("Warn at", "预警阈值"),
            Day => ("Daily", "每日"),
            Month => ("Monthly", "每月"),
            Incomplete => ("Incomplete", "数据不完整"),
            NoHistory => (
                "Estimates only. Periods use UTC.",
                "仅供估算，日期按 UTC 统计。",
            ),
            Warning => ("Budget warning", "预算预警"),
            Exceeded => ("Budget reached", "预算已达上限"),
            Normal => ("Normal", "正常"),
            Dropped => ("Records not saved", "未能保存的记录"),
            Skipped => ("Invalid entries skipped", "跳过的异常记录"),
            Omitted => ("Groups omitted", "未显示的分组"),
            Approval => (
                "Approval pending. Esc to review.",
                "有待审批操作。Esc 返回后处理。",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn usage_group(self, g: Group) -> &'static str {
        let (en, zh) = match g {
            Group::Summary => ("Summary", "总览"),
            Group::Session => ("Sessions", "会话"),
            Group::Project => ("Projects", "项目"),
            Group::Model => ("Models", "模型"),
            Group::Vendor => ("Vendors", "供应商"),
            Group::Date => ("Dates", "日期"),
            Group::Source => ("Sources", "来源"),
            Group::Budget => ("Budgets", "预算"),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn usage_period(self, p: Period) -> &'static str {
        let (en, zh) = match p {
            Period::Today => ("Today", "今天"),
            Period::Week => ("Last 7 days", "近七天"),
            Period::Month => ("This month", "本月"),
            Period::All => ("All dates", "全部日期"),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn budget_line(self, b: &Budget, currency: &str) -> String {
        use Word::*;
        let w = |v| self.usage_word(v);
        let level = w(match b.level {
            Level::Normal => Normal,
            Level::Incomplete => Incomplete,
            Level::Warning => Warning,
            Level::Exceeded => Exceeded,
        });
        let period = w(if b.period == "day" { Day } else { Month });
        let unit = if b.metric == "cost" {
            currency
        } else {
            "Token"
        };
        let partial = if b.incomplete && b.level != Level::Incomplete {
            w(Incomplete)
        } else {
            ""
        };
        format!(
            "{period} · {level} · {} / {} {unit} ({:.1}%) {partial}",
            b.used, b.limit, b.percent
        )
    }
}
