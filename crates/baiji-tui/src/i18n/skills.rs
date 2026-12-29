use super::Lang;
use baiji_app::{
    project::ServerStatus,
    skills::{Error, Outcome, Problem, ServiceState, Source, Status},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Title,
    Skills,
    History,
    Plugins,
    Mcp,
    Diagnostics,
    Search,
    Active,
    User,
    Project,
    SessionOff,
    ConfigOff,
    AllOff,
    Toggle,
    Keys,
    DetailKeys,
    FilterKeys,
    Unavailable,
    Busy,
    Reloading,
    Reloaded,
    BadConfig,
    Usage,
    Unknown,
    Empty,
    Ready,
    HistoryHint,
    Body,
    File,
    Loaded,
    Blocked,
    Missing,
    FileError,
    Tools,
    Hooks,
    CommandHooks,
    PluginHint,
    Unsafe,
    ReadFail,
    MissingFile,
    Invalid,
    TooLarge,
    Shadowed,
    Limit,
    Plan,
    Untrusted,
    Trusted,
    Absent,
    Malformed,
    Running,
    Dormant,
    Failed,
    Disabled,
    Working,
    NotLoaded,
    Params,
    Skipped,
    McpHint,
    ConfigHint,
}

impl Lang {
    pub(crate) fn skill(self, w: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match w {
            Title => ("Skills & extensions", "技能与扩展"),
            Skills => ("Skills", "技能"),
            History => ("Calls", "调用记录"),
            Plugins => ("Plugins", "插件"),
            Mcp => ("MCP", "MCP"),
            Diagnostics => ("Diagnostics", "诊断"),
            Search => ("Filter", "筛选"),
            Active => ("Active", "已启用"),
            User => ("User", "用户"),
            Project => ("Project", "项目"),
            SessionOff => ("Session off", "本会话停用"),
            ConfigOff => ("Disabled by configuration", "配置已停用"),
            AllOff => (
                "Skills disabled by settings or BAIJI_SKILLS",
                "配置或 BAIJI_SKILLS 已关闭技能",
            ),
            Toggle => ("Space toggle for this session", "空格 切换本会话启停"),
            Keys => (
                "Tab/1–5 views · ↑↓ select · / filter · Enter details · r reload · Esc close",
                "Tab/1–5 切换 · ↑↓ 选择 · / 筛选 · Enter 详情 · r 重载 · Esc 关闭",
            ),
            DetailKeys => (
                "↑↓ scroll · PgUp/PgDn page · Esc back",
                "↑↓ 滚动 · PgUp/PgDn 翻页 · Esc 返回",
            ),
            FilterKeys => ("Enter apply · Esc clear", "Enter 应用 · Esc 清除"),
            Unavailable => ("Extension inventory unavailable.", "扩展信息暂不可用。"),
            Busy => (
                "Finish the active task before managing extensions.",
                "请等待当前任务结束后再管理扩展。",
            ),
            Reloading => ("Scanning skills…  Esc cancel", "正在扫描技能…  Esc 取消"),
            Reloaded => (
                "Skills reloaded. Session choices retained.",
                "技能已重载，保留本会话的启停选择。",
            ),
            BadConfig => (
                "Could not reload settings. The current skills were kept.",
                "读取配置失败，已保留当前技能。",
            ),
            Usage => (
                "/skills [list|show <name>|enable <name>|disable <name>|reload|history|plugins|mcp|doctor]",
                "/skills [list|show <名称>|enable <名称>|disable <名称>|reload|history|plugins|mcp|doctor]",
            ),
            Unknown => (
                "Skill not found. Press r to rescan.",
                "未找到技能，按 r 重新扫描。",
            ),
            Empty => ("No entries", "暂无记录"),
            Ready => ("No extension issues detected", "未发现扩展异常"),
            HistoryHint => (
                "Last 100 calls in this session. Arguments and contents are omitted.",
                "仅显示本会话最近 100 次调用，省略参数与正文。",
            ),
            Body => ("Instructions", "正文"),
            File => ("Supporting file", "附带文件"),
            Loaded => ("Loaded", "加载成功"),
            Blocked => ("Blocked", "已拦截"),
            Missing => ("Unknown skill", "未知技能"),
            FileError => ("File unavailable", "附件不可用"),
            Tools => ("Tools", "工具"),
            Hooks => ("Hooks", "钩子"),
            CommandHooks => ("Command hooks", "命令钩子"),
            PluginHint => (
                "Registered for this runtime. Hook commands are hidden.",
                "当前运行时的注册信息，隐藏钩子命令。",
            ),
            Unsafe => (
                "Unsafe path or symbolic link. Use a regular local file.",
                "路径不安全或为符号链接，请使用本地常规文件。",
            ),
            ReadFail => (
                "Cannot read this location. Check permissions.",
                "无法读取此位置，请检查权限。",
            ),
            MissingFile => ("SKILL.md missing", "缺少 SKILL.md"),
            Invalid => (
                "Check UTF-8, frontmatter, name, description and body.",
                "请检查 UTF-8 编码、元数据、名称、说明和正文。",
            ),
            TooLarge => ("SKILL.md exceeds 1 MiB", "SKILL.md 超出 1 MiB 上限"),
            Shadowed => (
                "Another folder supplies this skill name.",
                "同名技能由其他目录提供。",
            ),
            Limit => (
                "Directory entry or total size limit reached.",
                "已达到目录数量或总大小上限。",
            ),
            Plan => (
                "MCP tools are hidden in plan mode.",
                "计划模式下隐藏 MCP 工具。",
            ),
            Untrusted => (
                "Untrusted or changed MCP configuration. Review /permissions mcp.",
                "MCP 未授权或配置已变化，请用 /permissions mcp 核对。",
            ),
            Trusted => ("Trusted", "已信任"),
            Absent => ("No mcporter.json", "未配置 mcporter.json"),
            Malformed => (
                "Cannot read MCP settings. Check mcporter.json and trust records.",
                "无法读取 MCP 配置，请检查 mcporter.json 和信任记录。",
            ),
            Running => ("Running", "运行中"),
            Dormant => ("Starts on demand", "按需启动"),
            Failed => (
                "Startup or handshake failed. Check the server and restart Baiji.",
                "启动或握手失败，请检查服务后重启 Baiji。",
            ),
            Disabled => ("Disabled", "已停用"),
            Working => ("Busy", "忙碌"),
            NotLoaded => (
                "Not registered. Restart Baiji outside plan mode after reviewing trust.",
                "尚未注册。核对信任后在非计划模式下重启 Baiji。",
            ),
            Params => ("Parameters (* required)", "参数（* 必填）"),
            Skipped => (
                "Skipped tool names (empty or conflicting)",
                "已跳过的空白或冲突工具名",
            ),
            McpHint => (
                "Browse only. Manage trust and access in /permissions mcp.",
                "仅浏览。在 /permissions mcp 管理信任和访问。",
            ),
            ConfigHint => (
                "Use /settings skills for persistent changes, then reload.",
                "持久设置请用 /settings skills，保存后重载。",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
}
impl From<Source> for Word {
    fn from(s: Source) -> Self {
        match s {
            Source::User => Self::User,
            Source::Project => Self::Project,
        }
    }
}
impl From<Status> for Word {
    fn from(s: Status) -> Self {
        match s {
            Status::Active => Self::Active,
            Status::SessionOff => Self::SessionOff,
            Status::ConfigOff => Self::ConfigOff,
            Status::AllOff => Self::AllOff,
        }
    }
}
impl From<Error> for Word {
    fn from(e: Error) -> Self {
        match e {
            Error::Busy => Self::Busy,
            Error::Unavailable => Self::Unavailable,
            Error::Config => Self::BadConfig,
            Error::Missing => Self::Unknown,
            Error::ConfiguredOff => Self::ConfigHint,
        }
    }
}
impl From<Outcome> for Word {
    fn from(o: Outcome) -> Self {
        match o {
            Outcome::Loaded => Self::Loaded,
            Outcome::Blocked => Self::Blocked,
            Outcome::FileError => Self::FileError,
            Outcome::Missing => Self::Missing,
        }
    }
}
impl From<Problem> for Word {
    fn from(p: Problem) -> Self {
        match p {
            Problem::Invalid => Self::Invalid,
            Problem::Unavailable => Self::ReadFail,
            Problem::Missing => Self::MissingFile,
            Problem::Unsafe => Self::Unsafe,
            Problem::TooLarge => Self::TooLarge,
            Problem::Shadowed => Self::Shadowed,
            Problem::Limit => Self::Limit,
        }
    }
}
impl From<ServiceState> for Word {
    fn from(s: ServiceState) -> Self {
        match s {
            ServiceState::Trusted => Self::Trusted,
            ServiceState::Untrusted => Self::Untrusted,
            ServiceState::Absent => Self::Absent,
            ServiceState::Invalid => Self::Malformed,
        }
    }
}
impl From<ServerStatus> for Word {
    fn from(s: ServerStatus) -> Self {
        match s {
            ServerStatus::Untrusted => Self::Untrusted,
            ServerStatus::Running => Self::Running,
            ServerStatus::Dormant => Self::Dormant,
            ServerStatus::Busy => Self::Working,
            ServerStatus::Failed => Self::Failed,
            ServerStatus::Disabled => Self::Disabled,
        }
    }
}
