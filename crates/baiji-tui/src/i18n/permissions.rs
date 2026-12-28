use super::Lang;
use baiji_agent::permissions::Decision;
use baiji_app::project::ServerStatus;

#[derive(Copy, Clone)]
pub(crate) enum Word {
    Grants,
    History,
    Project,
    Keys,
    Confirm,
    ScopeKeys,
    Usage,
    Revoked,
    NoMatch,
    NoProject,
    Busy,
    Required,
    Policy,
    Auto,
    Manual,
    Limits,
    TaskHint,
    FolderHint,
    CommandHint,
    OnceHint,
    OnlyOnce,
    ScopeWarning,
    NoGrants,
    RevokeHelp,
    NoHistory,
    HistoryNote,
    Danger,
    Source,
    Trusted,
    Untrusted,
    Changed,
    Invalid,
    NoConfig,
    Plan,
    Configured,
    Loaded,
    Manage,
    Trust,
    Untrust,
    Enable,
    Disable,
    Saved,
    Failed,
    Refresh,
    Task,
    Run,
    Directory,
    Command,
}

impl Lang {
    pub(crate) fn permission(self, key: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match key {
            Grants => ("Active permissions", "有效授权"),
            History => ("Approval history", "审批记录"),
            Project => ("Project trust · MCP", "项目信任 · MCP"),
            Keys => (
                "←→ page · ↑↓ scroll · r refresh · Esc close",
                "←→ 切换 · ↑↓ 滚动 · r 刷新 · Esc 关闭",
            ),
            Confirm => ("y confirm · n/Esc cancel", "y 确认 · n/Esc 取消"),
            ScopeKeys => ("p scopes", "p 授权范围"),
            Usage => (
                "/permissions [grants|history|mcp|revoke <id|all>|trust|untrust|enable <server>|disable <server>]",
                "/permissions [grants|history|mcp|revoke <编号|all>|trust|untrust|enable <服务>|disable <服务>]",
            ),
            Revoked => ("Revoked", "已撤销"),
            NoMatch => ("No matching active permission.", "没有匹配的有效授权。"),
            NoProject => ("Project access unavailable.", "当前没有项目授权信息。"),
            Busy => (
                "Finish the current task before changing project trust or MCP services.",
                "请在当前任务结束后再修改项目信任或 MCP 服务。",
            ),
            Required => ("Tools requiring approval", "需要审批的工具"),
            Policy => ("Global policy / defaults", "全局策略或内置默认值"),
            Auto => ("Read-only auto-approval on", "只读自动批准已开启"),
            Manual => ("Read-only auto-approval off", "只读自动批准已关闭"),
            Limits => (
                "Trusted prefixes {} · allowed roots {}",
                "信任命令前缀 {} 条 · 允许访问的根目录 {} 个",
            ),
            TaskHint => (
                "t  This tool for the task, including automatic continuations (foreground only)",
                "t  本任务内的同名工具，含自动接力（仅前台）",
            ),
            FolderHint => (
                "d  Same tool and exact resolved parent directory for this task",
                "d  本任务内同一工具和同一真实父目录，不含子目录",
            ),
            CommandHint => (
                "c  This command family for the task, restricted flags only",
                "c  本任务内同类前台命令，仅限指定参数",
            ),
            OnlyOnce => ("y allow once · n deny", "y 仅允许一次 · n 拒绝"),
            OnceHint => (
                "Return to the approval for y once, a this run or n deny.",
                "返回审批窗口后，y 允许一次，a 本次运行，n 拒绝。",
            ),
            ScopeWarning => (
                "Grant this scope and allow the pending call? Future matches will skip the prompt. Irreversible requests still require approval.",
                "确认授予此范围并允许当前调用？后续匹配项免确认，不可逆操作仍需审批。",
            ),
            NoGrants => ("No active grants.", "暂无有效授权。"),
            RevokeHelp => (
                "/permissions revoke <id> or all · affects future checks only",
                "/permissions revoke <编号> 或 all · 仅影响后续检查",
            ),
            NoHistory => ("No approval decisions yet.", "还没有审批记录。"),
            HistoryNote => (
                "Latest 100 decisions in memory · UTC · requests, not execution results",
                "内存中最近 100 条裁决 · UTC · 不代表执行结果",
            ),
            Danger => ("Always ask", "强制审批"),
            Source => (
                "Source · local mcp-trust record for this project path and exact mcporter.json bytes",
                "来源 · 本地 mcp-trust 记录，绑定项目真实路径和 mcporter.json 原始内容",
            ),
            Trusted => ("Trusted", "已信任"),
            Untrusted => ("Not trusted", "未信任"),
            Changed => (
                "Local record does not match",
                "本地信任记录与当前配置不匹配",
            ),
            Invalid => (
                "Cannot inspect configuration or trust record. No approval possible.",
                "无法检查配置或信任记录，禁止授权。",
            ),
            NoConfig => ("No mcporter.json", "没有 mcporter.json"),
            Plan => (
                "Plan mode · no MCP tool calls",
                "计划模式 · 禁止调用 MCP 工具",
            ),
            Configured => ("Configured servers", "配置中的服务"),
            Loaded => (
                "Startup discovery · tool counts",
                "启动时发现的服务与工具数",
            ),
            Manage => (
                "/permissions trust · untrust · disable <server> · enable <server>",
                "/permissions trust · untrust · disable <服务> · enable <服务>",
            ),
            Trust => (
                "Trust this exact MCP file? Review the file and its programs first. They may run at next startup, before tool approval. No server starts now.",
                "确认信任该 MCP 配置？请先核对文件及目标程序。下次启动时程序可在工具审批前运行，此操作不会立即启动服务。",
            ),
            Untrust => (
                "Revoke this project's MCP record and stop its servers in this instance?",
                "撤销当前项目 MCP 信任并停用本实例的相关服务？",
            ),
            Disable => (
                "Stop and disable this service in this instance?",
                "停止并停用本实例中的此服务？",
            ),
            Enable => (
                "Re-enable this registered service? The next call can restart it.",
                "重新启用已注册的此服务？下次调用可能重新启动它。",
            ),
            Saved => (
                "Updated. New or changed services require restart.",
                "已更新。新增或变更的服务需重启后加载。",
            ),
            Failed => (
                "Operation failed. Check the configuration, trust record and service status.",
                "操作失败，请检查配置、信任记录与服务状态。",
            ),
            Refresh => (
                "Changes require a fresh review. Use /permissions mcp.",
                "请先重新核对配置，使用 /permissions mcp。",
            ),
            Task => ("Task tool", "任务工具"),
            Run => ("Run tool", "本轮工具"),
            Command => ("Task command", "任务命令"),
            Directory => ("Task directory", "任务目录"),
        };
        if self == Self::Zh { zh } else { en }
    }

    pub(crate) fn approval_label(self, decision: Decision) -> &'static str {
        let (en, zh) = match decision {
            Decision::Once => ("Allowed once", "允许一次"),
            Decision::Run => return self.permission(Word::Run),
            Decision::Task => return self.permission(Word::Task),
            Decision::Directory => return self.permission(Word::Directory),
            Decision::Command => return self.permission(Word::Command),
            Decision::Denied => ("Denied", "拒绝"),
            Decision::Blocked => ("Blocked by hook", "钩子拦截"),
            Decision::Cancelled => ("Cancelled", "已取消"),
            Decision::Revoked => return self.permission(Word::Revoked),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn server_label(self, state: ServerStatus) -> &'static str {
        let (en, zh) = match state {
            ServerStatus::Running => ("Running", "运行中"),
            ServerStatus::Busy => ("Busy", "忙碌"),
            ServerStatus::Dormant => ("On demand", "下次调用启动"),
            ServerStatus::Disabled => ("Disabled", "已停用"),
            ServerStatus::Failed => ("Unavailable", "不可用"),
            ServerStatus::Untrusted => ("Trust changed", "信任失效"),
        };
        if self == Self::Zh { zh } else { en }
    }
}
