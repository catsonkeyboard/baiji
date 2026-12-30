//! app 辅助：字节格式化、粘贴净化、斜杠命令注册表与补全。
//! 从 app.rs 拆出的自由函数与常量。

/// 字节数人性化展示
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

/// 清理向导输入中的换行和首尾空白，避免多行粘贴意外提交。
pub fn sanitize_paste(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// 斜杠命令注册表。保留 /btw 作为裸斜杠的首选，其他内置命令按名称排列。
pub const SLASH_COMMANDS: &[(&str, &str, &str)] = &[
    (
        "btw",
        "/btw [--no-context] <question> · Ask in a temporary panel",
        "/btw [--no-context] <问题> · 临时问答，不写入主会话或输入历史",
    ),
    (
        "blame",
        "/blame <path>[#L10-20] · Show line authors and commits",
        "/blame <路径>[#L10-20] · 查看逐行修改来源和提交",
    ),
    (
        "branch",
        "/branch [list|create <name>|switch <name>] · Manage local branches",
        "/branch [list|create <名称>|switch <名称>] · 查看、创建和切换本地分支",
    ),
    (
        "changes",
        "/changes [history|task-id|op ID] · Browse changes and line blocks",
        "/changes [history|任务号|op 操作号] · 查看任务历史与变更块",
    ),
    (
        "chat",
        "/chat [text] · Browse, search and fold messages and tool results",
        "/chat [关键词] · 浏览、搜索和折叠消息及工具输出",
    ),
    (
        "checkpoint",
        "/checkpoint [name|list|storage|persist on/off|limit MiB|drop name]",
        "/checkpoint [名称|list|storage|persist on/off|limit MiB|drop 名称] 管理检查点与本地存储",
    ),
    (
        "commit",
        "/commit [split] [en|zh] · Preview bilingual messages and feature groups",
        "/commit [split] [en|zh] · 预览中英文提交建议和业务分组",
    ),
    (
        "compact",
        "Manually compact the session context (stub old results + summary)",
        "手动压缩当前会话上下文（旧结果 stub 化 + 摘要）",
    ),
    (
        "config",
        "Open the config wizard: vendor → endpoint → API key → model (hot-applied)",
        "打开配置向导：选厂商 → 端点 → API Key → 模型（热生效）",
    ),
    (
        "context",
        "/context [pin|unpin|exclude|include @path] · Inspect tokens and manage attachments",
        "/context [pin|unpin|exclude|include @路径] · 上下文用量、固定引用和排除路径",
    ),
    (
        "continue",
        "Continue an unfinished task after reviewing saved progress",
        "确认继续上次未完成的任务",
    ),
    (
        "copy",
        "/copy [text] · Preview and copy a code block",
        "/copy [关键词] · 预览并复制代码块",
    ),
    (
        "diff",
        "Review recorded differences with /diff [path]",
        "查看本次任务差异 /diff [路径]",
    ),
    (
        "experts",
        "Experts mode: orchestrate expert subagents (architect/developer/reviewer)",
        "Experts 模式：主代理编排专家子代理（架构/实现/评审）",
    ),
    (
        "fork",
        "Fork the session: /fork inherits all history; /fork <n> rewinds n turns",
        "分叉会话：/fork 继承全部历史；/fork <n> 回到 n 轮之前重来（原会话保留）",
    ),
    (
        "git",
        "/git [status|diff [path]|staged [path]] · Inspect workspace and index",
        "/git [status|diff [路径]|staged [路径]] · 仓库状态、工作区与暂存区差异",
    ),
    (
        "goal",
        "Goal mode: /goal <objective> drives autonomously until the todos complete",
        "Goal 模式：/goal <目标> 自主推进直到 todo 完成",
    ),
    (
        "help",
        "Search commands with /help [text] or F1",
        "用 /help [关键词] 或 F1 搜索命令",
    ),
    (
        "history",
        "/history [path|show <commit>] · Browse recent commits or a patch",
        "/history [路径|show <提交号>] · 查看最近提交或指定提交的差异",
    ),
    (
        "image",
        "/image [add <path>|paste|capture|model <id>|remove <n>|clear] · Review images with F4",
        "/image [add <路径>|paste|capture|model <模型>|remove <序号>|clear] · F4 管理图片",
    ),
    (
        "index",
        "/index [build|overview|search|related|impact|migration|flow|task] · Explore code or use F6 on a draft",
        "/index [build|overview|search|related|impact|migration|flow|task] · 浏览项目知识库，F6 为草稿选代码",
    ),
    (
        "keys",
        "/keys · Show active keyboard shortcuts",
        "/keys · 查看当前快捷键",
    ),
    (
        "kill",
        "Stop a background job: /kill <id> (list via /tasks)",
        "停止后台任务：/kill <id>（列表见 /tasks）",
    ),
    (
        "model",
        "Switch model: /model <name>, or no argument opens the picker",
        "切换模型：/model <名称>，或不带参数打开模型选择器",
    ),
    (
        "models",
        "/models [add|show <profile>|use <profile> [model]] · Manage providers, gateways and favorites",
        "/models [add|show <配置名>|use <配置名> [模型]] · 管理供应商、网关与收藏",
    ),
    (
        "lsp",
        "/lsp [status|start|stop|restart|definition|references|type|hover|signature|diagnostics] · Language servers",
        "/lsp [status|start|stop|restart|definition|references|type|hover|signature|diagnostics] · 语言服务器",
    ),
    (
        "memory",
        "/memory [search|add|edit|pin|private|delete|merge|purge|import|export] · Manage project notes",
        "/memory [search|add|edit|pin|private|delete|merge|purge|import|export] · 管理项目记忆",
    ),
    (
        "new",
        "Start a new session (the current one is kept on disk)",
        "开新会话（当前会话完整保留在磁盘）",
    ),
    (
        "pause",
        "Pause work and save progress for /continue",
        "暂停当前任务并保存进度，使用 /continue 继续",
    ),
    (
        "permissions",
        "/permissions · Review approvals, revoke grants and manage project MCP trust",
        "/permissions · 查看审批记录、撤销授权、管理项目 MCP 信任",
    ),
    (
        "plan",
        "/plan toggles read-only mode. /plan <goal> drafts a plan. Review it before /plan approve.",
        "/plan 切换只读模式，/plan <目标> 起草计划，审阅后用 /plan approve 执行",
    ),
    (
        "progress",
        "Inspect the active task, budget and blockers",
        "查看任务状态、进度、预算和阻塞原因",
    ),
    (
        "projects",
        "/projects [open|new|add-dir|remove-dir|pin|unpin|forget] · F8 switch workspaces",
        "/projects [open|new|add-dir|remove-dir|pin|unpin|forget] · F8 切换项目和管理工作目录",
    ),
    (
        "prompts",
        "/prompts [text] · Search input history for this project",
        "/prompts [关键词] · 搜索当前项目输入历史",
    ),
    ("quit", "Exit baiji", "退出 baiji"),
    (
        "redo",
        "Preview the last undone batch before reapplying",
        "预览并重做最近撤销的一组修改",
    ),
    (
        "restore",
        "Preview changes since a checkpoint with /restore <name>",
        "预览并恢复检查点 /restore <名称>",
    ),
    (
        "resume",
        "Open sessions or search with /resume <text>",
        "打开会话选择器，/resume <关键词> 可直接搜索",
    ),
    (
        "review",
        "/review [diff|staged|<commit>] · Inspect the patch before asking for review",
        "/review [diff|staged|<提交号>] · 预览补丁后审查代码和测试遗漏",
    ),
    (
        "session",
        "Show current session info and stats",
        "显示当前会话信息与统计",
    ),
    (
        "route",
        "/route [auto|chat|coding|architecture] · View destinations and choose the conversation route",
        "/route [auto|chat|coding|architecture] · 查看模型路由、冷却和预算，切换会话任务类型",
    ),
    (
        "settings",
        "/settings [global|project] [group|field] · Inspect and edit settings",
        "/settings [global|project] [分组|字段] · 查看和编辑配置",
    ),
    (
        "skills",
        "/skills [list|show|enable|disable|reload|history|plugins|mcp|doctor] · Manage skills and inspect extensions",
        "/skills [list|show|enable|disable|reload|history|plugins|mcp|doctor] · 技能管理、调用记录与扩展诊断",
    ),
    (
        "spec",
        "Spec-driven: /spec <feature> drafts a spec; /spec approve seeds tasks and implements",
        "Spec 驱动：/spec <特性> 起草规格；/spec approve 生成任务并开始实施",
    ),
    (
        "status",
        "Show current vendor / endpoint / model / session",
        "查看当前 vendor / endpoint / model / session",
    ),
    (
        "stop",
        "Cancel this task without rolling back files",
        "终止任务，保留已完成的文件修改",
    ),
    (
        "subagents",
        "/subagents [jobs|roles|summary|show|cancel|retry|model|limit|reload] · F7 live subagent manager",
        "/subagents [jobs|roles|summary|show|cancel|retry|model|limit|reload] · F7 子代理管理",
    ),
    ("tasks", "List background jobs", "查看后台任务列表"),
    (
        "thinking",
        "Set the thinking level: /thinking <minimal|low|medium|high|off>, hot-applied",
        "设置思考级别：/thinking <minimal|low|medium|high|off>，热生效",
    ),
    (
        "todo",
        "Manage tasks with /todo add|edit|next|done|remove",
        "管理待办 /todo add|edit|next|done|remove",
    ),
    ("todos", "Show the current todo list", "显示当前任务清单"),
    (
        "ui",
        "/ui [field] · Customize colors, layout, mouse and shortcuts",
        "/ui [字段] · 自定义主题、布局、鼠标与快捷键",
    ),
    (
        "undo",
        "Preview /undo [path|all|task ID|op ID|hunk ID N]",
        "预览撤销 /undo [路径|all|task 任务号|op 操作号|hunk 操作号 块号]",
    ),
    (
        "usage",
        "/usage [summary|session|project|model|vendor|date|source|budget] · F9 usage and cost",
        "/usage [summary|session|project|model|vendor|date|source|budget] · F9 使用量与成本",
    ),
    (
        "verify",
        "/verify [plan|scope|affected|last|history|compare|budget|on|off]",
        "/verify [plan|scope|affected|last|history|compare|budget|on|off] 验证、历史和对比",
    ),
];

/// 按语言取 (名称, 用法) 列表
pub fn slash_commands(lang: crate::i18n::Lang) -> Vec<(&'static str, &'static str)> {
    SLASH_COMMANDS
        .iter()
        .map(|(n, en, zh)| {
            (
                *n,
                if lang == crate::i18n::Lang::Zh {
                    *zh
                } else {
                    *en
                },
            )
        })
        .collect()
}

/// 输入以 `/` 开头时的命令提示（按前缀过滤，按语言取用法）。
/// 返回 None = 非斜杠输入；Some(vec) = 匹配的命令（可能为空 = 无匹配）。
pub fn slash_hints(
    input: &str,
    lang: crate::i18n::Lang,
) -> Option<Vec<(&'static str, &'static str)>> {
    let rest = input.strip_prefix('/')?.trim_start();
    let commands = slash_commands(lang);
    // 空格后进入参数区：不再列命令，但保留精确命令的用法提示
    if rest.contains(char::is_whitespace) {
        let name = rest.split_whitespace().next().unwrap_or("");
        return Some(
            commands
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(n, u)| vec![(*n, *u)])
                .unwrap_or_default(),
        );
    }
    let lower = rest.to_ascii_lowercase();
    Some(
        commands
            .iter()
            .filter(|(n, _)| n.starts_with(lower.as_str()))
            .copied()
            .collect(),
    )
}

/// 斜杠命令解析：("/cmd", "rest args") 或 None
pub fn split_slash(input: &str) -> Option<(&str, &str)> {
    let rest = input.strip_prefix('/')?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let (cmd, a) = match rest.split_once(char::is_whitespace) {
        Some((c, a)) => (c, a.trim()),
        None => (rest, ""),
    };
    Some((cmd, a))
}

/// 只识别顶层计划标题下的有序步骤。引用、代码块和普通说明不构成可批准的计划。
pub(super) fn has_plan_steps(answer: &str) -> bool {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut depth = 0usize;
    let mut title = None;
    let mut in_plan = false;
    let mut in_steps = false;
    for event in Parser::new(answer) {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    if matches!(tag, Tag::Heading { .. }) {
                        title = Some(String::new());
                    }
                    in_steps = in_plan && matches!(tag, Tag::List(Some(_)));
                }
                depth += 1;
            }
            Event::End(tag) => {
                depth -= 1;
                if depth == 0 && matches!(tag, TagEnd::Heading(_)) {
                    let heading = title.take().unwrap_or_default();
                    in_plan = matches!(
                        heading.trim().to_ascii_lowercase().as_str(),
                        "plan" | "implementation plan" | "计划" | "实施计划" | "执行计划"
                    );
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some(title) = &mut title {
                    title.push_str(&text);
                } else if in_steps && !text.trim().is_empty() {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// 输入框灰色补全（fish-style ghost）：命令输入态（`/` 开头、未进参数区）时
/// 取首个前缀匹配。Tab 键接受补全
pub fn ghost_completion(
    input: &str,
    lang: crate::i18n::Lang,
) -> Option<(&'static str, &'static str)> {
    let rest = input.strip_prefix('/')?;
    if rest.is_empty() || rest.contains(' ') {
        return None;
    }
    slash_hints(input, lang)?.first().copied()
}

#[cfg(test)]
mod tests {
    fn read_git_dirty(dir: &std::path::Path) -> Option<usize> {
        Some(
            baiji_app::git::Repository::open(dir)
                .ok()?
                .status()
                .ok()?
                .changes
                .len(),
        )
    }

    #[test]
    fn test_read_git_dirty_counts_entries() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_git_dirty(dir.path()),
            None,
            "非 git 目录 / 命令失败 → None"
        );
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        git(&["init"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "init"]);
        assert_eq!(read_git_dirty(dir.path()), Some(0), "干净仓库");
        std::fs::write(dir.path().join("a.txt"), "y").unwrap();
        std::fs::write(dir.path().join("b.txt"), "new").unwrap();
        assert_eq!(read_git_dirty(dir.path()), Some(2), "两条未提交变更");
    }
}
