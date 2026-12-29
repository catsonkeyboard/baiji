use super::Lang;
use baiji_app::projects::Error;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Word {
    Title,
    Current,
    Recent,
    Extra,
    Global,
    Pinned,
    Missing,
    Filter,
    Open,
    New,
    Attach,
    Detach,
    Forget,
    Pin,
    Unpin,
    Confirm,
    Grant,
    Reset,
    Keys,
    EditKeys,
    Editing,
    Empty,
    Busy,
    Draft,
    Jobs,
    NotSupported,
    Invalid,
    Loading,
    Unchanged,
    Saved,
    NotRecorded,
    Review,
    Plan,
    Usage,
    Error(Error),
}
impl Lang {
    pub(crate) fn projects(self, w: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match w {
            Title => ("Projects", "项目管理"),
            Current => ("Current", "当前项目"),
            Recent => ("Recent", "最近项目"),
            Extra => ("Extra directory", "额外目录"),
            Global => ("Global access", "全局授权"),
            Pinned => ("Pinned", "已固定"),
            Missing => ("Unavailable", "不可用"),
            Filter => ("Filter", "筛选"),
            Open => (
                "Open the latest eligible session, or start a new one",
                "恢复最近可用会话，无记录时新建",
            ),
            New => ("Start a new session", "新建会话"),
            Attach => ("Allow another tool directory", "添加工具授权目录"),
            Detach => (
                "Remove this temporary directory grant",
                "撤销此临时目录授权",
            ),
            Forget => (
                "Forget this entry? Files, sessions, memory and trust records are kept.",
                "从最近项目中移除此项？文件、会话、记忆和信任记录均保留。",
            ),
            Pin => ("Pin this project", "固定项目"),
            Unpin => ("Unpin this project", "取消固定"),
            Confirm => (
                "y confirm · n/Esc back · PgUp/PgDn scroll",
                "y 确认 · n/Esc 返回 · PgUp/PgDn 滚动",
            ),
            Grant => (
                "File tools may read and write approved directories. Their paths are sent to the model. Regular approvals still apply.",
                "文件工具可读写已授权目录，目录路径会发送给模型。原有审批规则继续生效。",
            ),
            Reset => (
                "Reload configuration and tools, reset temporary permissions and close the previous servers. Trusted MCP services may start.",
                "将重新加载配置和工具，重置临时权限并关闭原有服务。已信任的 MCP 服务可能启动。",
            ),
            Review => (
                "Keep this session and rebuild tool access",
                "保留当前会话，重新装配工具权限",
            ),
            Plan => ("Plan mode stays on", "保留计划模式"),
            Keys => (
                "↑↓ select · Enter open · n new · o path · / filter · p pin · f forget · a add dir · d remove dir · F5 refresh · Esc close",
                "↑↓ 选择 · Enter 打开 · n 新建 · o 路径 · / 筛选 · p 固定 · f 移除记录 · a 添加目录 · d 撤销目录 · F5 刷新 · Esc 关闭",
            ),
            EditKeys => ("Enter review · Esc back", "Enter 核对 · Esc 返回"),
            Editing => (
                "Enter a directory relative to the current project or an absolute path",
                "输入绝对路径或相对当前项目的目录",
            ),
            Empty => ("No matching projects", "没有匹配的项目"),
            Busy => (
                "Wait for the current task, verification or approval before switching.",
                "请等待任务、验证或审批结束后再切换项目。",
            ),
            Draft => (
                "Finish the draft or remove attachments before switching.",
                "切换前请先处理草稿或附件。",
            ),
            Jobs => (
                "Background jobs are running. Check /tasks before switching.",
                "仍有后台任务运行，请先通过 /tasks 检查。",
            ),
            NotSupported => (
                "Project switching is unavailable in this embedded client.",
                "当前嵌入式客户端不支持项目切换。",
            ),
            Invalid => (
                "Select an extra directory to remove its grant.",
                "请选择额外目录以撤销授权。",
            ),
            Loading => (
                "Preparing workspace…  Esc cancel",
                "正在准备项目…  Esc 取消",
            ),
            Unchanged => ("This is already the current project.", "已经是当前项目。"),
            Saved => ("Project list updated", "项目列表已更新"),
            NotRecorded => (
                "Project opened. Recent list could not be saved.",
                "已打开项目，未能保存最近项目列表。",
            ),
            Usage => (
                "/projects [list|open|new|add-dir|remove-dir|pin|unpin|forget] [directory]",
                "/projects [list|open|new|add-dir|remove-dir|pin|unpin|forget] [目录]",
            ),
            Error(e) => return self.project_error(e),
        };
        if self == Self::Zh { zh } else { en }
    }
    fn project_error(self, e: Error) -> &'static str {
        let (en, zh) = match e {
            Error::Path => (
                "Choose an accessible existing directory.",
                "请选择存在且可访问的目录。",
            ),
            Error::Changed => (
                "Directory changed. Refresh and review it again.",
                "目录已变化，请刷新后重新核对。",
            ),
            Error::Invalid => (
                "Cannot read or save projects.json.",
                "无法读取或保存 projects.json。",
            ),
            Error::Busy => (
                "Project list busy. Try again.",
                "项目列表正被占用，请重试。",
            ),
            Error::NotFound => (
                "Project or extra directory not found.",
                "未找到项目或额外目录。",
            ),
            Error::PinLimit => ("Up to 10 pinned projects.", "最多固定 10 个项目。"),
            Error::RootLimit => ("Up to 8 extra directories.", "最多添加 8 个额外目录。"),
            Error::Duplicate => ("Directory already included.", "目录已授权。"),
            Error::Config => (
                "Check target configuration. Current workspace unchanged.",
                "请检查目标项目配置，原工作区未变。",
            ),
            Error::Session => ("Could not resume the target session.", "无法恢复目标会话。"),
            Error::Prepare => (
                "Preparation failed. Current workspace unchanged.",
                "项目准备失败，原工作区未变。",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
}
