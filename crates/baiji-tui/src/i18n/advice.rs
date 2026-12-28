use super::Lang;
use baiji_app::git::advice::{Category, Failure, Severity};

pub(crate) struct AdviceStrings {
    pub usage: &'static str,
    pub review: &'static str,
    pub draft: &'static str,
    pub split: &'static str,
    pub working: &'static str,
    pub preview: &'static str,
    pub prompt: &'static str,
    pub sending: &'static str,
    pub selected: &'static str,
    pub no_findings: &'static str,
    pub results: &'static str,
    pub location: &'static str,
    pub impact: &'static str,
    pub fix: &'static str,
    pub group: &'static str,
    pub edit: &'static str,
    pub invalid: &'static str,
    pub drafts: &'static str,
    pub prepare: &'static str,
    pub suggestion_only: &'static str,
    pub approve: &'static str,
    pub commit_warning: &'static str,
    pub committing: &'static str,
    pub committed: &'static str,
    pub retry: &'static str,
    pub no_selection: &'static str,
}

impl Lang {
    pub(crate) fn advice(self) -> AdviceStrings {
        match self {
            Self::En => AdviceStrings {
                usage: "/review [diff|staged|<commit>] · /commit [split] [en|zh]",
                review: "Code review",
                draft: "Commit draft",
                split: "Split by feature",
                working: "Tracked changes vs HEAD",
                preview: "←→ file · Space include/exclude · y send selection · Esc cancel",
                prompt: "Review the selection for secrets. Only checked patches go to the model. This can incur API charges.",
                sending: "Analyzing selected patches… Esc cancel",
                selected: "Selected",
                no_findings: "No supported findings in the supplied lines. Tests were not run.",
                results: "←→ finding · d patch · ↑↓ scroll · Esc close",
                location: "Location",
                impact: "Impact",
                fix: "Suggested fix",
                group: "Group",
                edit: "Tab title/body · Enter save draft · Esc discard",
                invalid: "Use type(scope): subject (up to 72 characters) and a single-line body (up to 600).",
                drafts: "←→ group · l language · e edit · d patch · Esc close",
                prepare: "c review local commit",
                suggestion_only: "Suggestions only. Commit requires a complete staged snapshot at the repository root on a local branch, with plan mode off.",
                approve: "y commit this group · n/Esc back",
                commit_warning: "Create one unsigned local commit using only the staged versions below? No hooks or push. Other staged and working files stay untouched.",
                committing: "Creating local commit…",
                committed: "Local commit created",
                retry: "r return to selection · Esc close",
                no_selection: "Select at least one file.",
            },
            Self::Zh => AdviceStrings {
                usage: "/review [diff|staged|<提交号>] · /commit [split] [en|zh]",
                review: "代码审查",
                draft: "提交建议",
                split: "按业务功能拆分",
                working: "已跟踪文件相对 HEAD 的差异",
                preview: "←→ 文件 · 空格勾选或取消 · y 发送选中补丁 · Esc 取消",
                prompt: "请先检查敏感信息。只将勾选的补丁发送给模型，可能产生 API 费用。",
                sending: "正在分析选中补丁… Esc 取消",
                selected: "已选",
                no_findings: "在提供的变更行中没有发现有依据的问题。尚未执行测试。",
                results: "←→ 问题 · d 查看补丁 · ↑↓ 滚动 · Esc 关闭",
                location: "位置",
                impact: "影响",
                fix: "修复建议",
                group: "分组",
                edit: "Tab 切换标题与正文 · Enter 保存草稿 · Esc 放弃编辑",
                invalid: "请填写 type(scope): 标题，标题描述最多 72 个字符，单行正文最多 600 个字符。",
                drafts: "←→ 分组 · l 切换语言 · e 编辑 · d 查看补丁 · Esc 关闭",
                prepare: "c 预览本地提交",
                suggestion_only: "仅供参考。实际提交需要在仓库根目录的本地分支上使用完整暂存快照，并退出计划模式。",
                approve: "y 只提交当前组 · n/Esc 返回",
                commit_warning: "确认只用下列暂存版本创建一次本地提交？不签名、不运行钩子、不推送。其他暂存内容和工作区文件保持原样。",
                committing: "正在创建本地提交…",
                committed: "已创建本地提交",
                retry: "r 返回选择 · Esc 关闭",
                no_selection: "请至少选择一个文件。",
            },
        }
    }

    pub(crate) fn analysis_error(self, error: Failure) -> &'static str {
        let (en, zh) = match error {
            Failure::Provider => ("Model request failed.", "模型请求失败。"),
            Failure::Timeout => ("Model request timed out.", "模型请求超时。"),
            Failure::Invalid => (
                "Incomplete or invalid result. Check the file selection or try again.",
                "模型结果不完整或未通过校验，请检查选择范围或重试。",
            ),
            Failure::TooLarge => (
                "Input or reply too large. Select fewer files.",
                "输入或回复超过上限，请减少选中的文件。",
            ),
        };
        if self == Self::En { en } else { zh }
    }
    pub(crate) fn review_kind(self, severity: Severity, category: Category) -> String {
        let level = match (severity, self) {
            (Severity::High, Self::En) => "High",
            (Severity::Medium, Self::En) => "Medium",
            (Severity::Low, Self::En) => "Low",
            (Severity::High, Self::Zh) => "高",
            (Severity::Medium, Self::Zh) => "中",
            (Severity::Low, Self::Zh) => "低",
        };
        let (en, zh) = match category {
            Category::Bug => ("Bug", "缺陷"),
            Category::Regression => ("Regression", "回归"),
            Category::Security => ("Security", "安全"),
            Category::Performance => ("Performance", "性能"),
            Category::Testing => ("Missing test", "测试遗漏"),
        };
        format!("{level} · {}", if self == Self::En { en } else { zh })
    }
}
