use super::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Word {
    Title,
    Chat,
    Tools,
    Code,
    Prompts,
    Keys,
    User,
    Assistant,
    System,
    Tool,
    Empty,
    Filter,
    Browse,
    Reading,
    Editing,
    PromptKeys,
    CodeKeys,
    Shortcuts,
    Folded,
    Trimmed,
    Limited,
    CopyConfirm,
    TerminalConfirm,
    Copying,
    Copied,
    Requested,
    Unavailable,
    Unsafe,
    Disabled,
    Approval,
    NoResult,
    Missing,
    ToolNote,
}

impl Lang {
    pub(crate) fn reader(self, key: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match key {
            Title => ("Conversation reader", "会话阅读器"),
            Chat => ("Chat", "消息"),
            Tools => ("Tools", "工具"),
            Code => ("Code", "代码块"),
            Prompts => ("Prompts", "输入历史"),
            Keys => ("Shortcuts", "快捷键"),
            User => ("You", "用户"),
            Assistant => ("Assistant", "助手"),
            System => ("Notice", "提示"),
            Tool => ("Tool", "工具"),
            Empty => ("No matching entries", "没有匹配记录"),
            Filter => ("Filter", "筛选"),
            Browse => (
                "↑↓ select · Enter read · Space fold · f fold tools · e expand · j jump · / search · Tab views · F5 refresh · Esc close",
                "↑↓ 选择 · Enter 阅读 · 空格 折叠 · f 折叠工具 · e 展开 · j 定位 · / 搜索 · Tab 切换 · F5 刷新 · Esc 关闭",
            ),
            Reading => (
                "↑↓ scroll · PgUp/PgDn page · Home/End · n/N matches · Esc back",
                "↑↓ 滚动 · PgUp/PgDn 翻页 · Home/End 首尾 · n/N 匹配 · Esc 返回",
            ),
            Editing => (
                "Type to filter · ↑↓ select · Enter finish · Esc clear",
                "输入筛选 · ↑↓ 选择 · Enter 完成 · Esc 清除",
            ),
            PromptKeys => (
                "↑↓ select · Enter restore draft · / search · Tab views · Esc close",
                "↑↓ 选择 · Enter 回填草稿 · / 搜索 · Tab 切换 · Esc 关闭",
            ),
            CodeKeys => (
                "↑↓ select · Enter read · c copy · j jump · / search · Tab views · Esc close",
                "↑↓ 选择 · Enter 阅读 · c 复制 · j 定位 · / 搜索 · Tab 切换 · Esc 关闭",
            ),
            Shortcuts => (
                "↑↓ select · Enter view · / filter · Tab views · Esc close · /ui shortcuts to edit",
                "↑↓ 选择 · Enter 查看 · / 筛选 · Tab 切换 · Esc 关闭 · /ui shortcuts 编辑",
            ),
            Folded => ("Folded", "已折叠"),
            Trimmed => (
                "Preview truncated. Use expand for a ctx handle.",
                "预览已截断。可用 expand 读取 ctx 句柄。",
            ),
            Limited => (
                "Only the newest entries that fit the reader are shown.",
                "只显示阅读器容量内的最近记录。",
            ),
            CopyConfirm => (
                "Replace the system clipboard with this code? y copy · n/Esc cancel",
                "用这段代码替换系统剪贴板？y 复制 · n/Esc 取消",
            ),
            TerminalConfirm => (
                "Send this code to the terminal clipboard via OSC 52? y send · n/Esc cancel",
                "使用 OSC 52 向终端剪贴板发送这段代码？y 发送 · n/Esc 取消",
            ),
            Copying => ("Copying…", "正在复制…"),
            Copied => ("Code copied", "代码已复制"),
            Requested => (
                "Clipboard request sent. Terminal support is required.",
                "已发送剪贴板请求，需要终端支持。",
            ),
            Unavailable => (
                "Clipboard unavailable. Check /ui clipboard.",
                "剪贴板不可用，请检查 /ui clipboard。",
            ),
            Unsafe => (
                "Cannot copy an incomplete, oversized or unsafe code block.",
                "不复制不完整、过大或含不安全控制字符的代码块。",
            ),
            Disabled => (
                "Clipboard disabled in /ui clipboard.",
                "剪贴板已在 /ui clipboard 中禁用。",
            ),
            Approval => (
                "Approval pending. Esc to close and review.",
                "有待审批操作。按 Esc 关闭后处理。",
            ),
            NoResult => ("No result yet", "尚无结果"),
            Missing => (
                "Only the summary remains in the reader cache.",
                "阅读缓存仅保留了结果摘要。",
            ),
            ToolNote => (
                "Delivered tool output. Upstream limits may apply.",
                "显示工具实际返回的内容，可能已经过上游截断。",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn shortcut_name(self, action: &str) -> &'static str {
        let (en, zh) = match action {
            "help" => ("Command help", "命令帮助"),
            "chat" => ("Browse messages and tools", "消息与工具阅读"),
            "search" => ("Search this conversation", "搜索本次对话"),
            "prompts" => ("Find a previous prompt", "搜索输入历史"),
            "images" => ("Images", "图片"),
            "index" => ("Code index", "代码索引"),
            "copy" => ("Code blocks", "代码块"),
            "subagents" => ("Subagents", "子代理"),
            "projects" => ("Projects", "项目"),
            "usage" => ("Usage and cost", "用量与成本"),
            "settings" => ("Appearance and input", "外观与输入"),
            "sessions" => ("Sessions", "会话"),
            _ => ("Unknown", "未知"),
        };
        if self == Self::Zh { zh } else { en }
    }
}
