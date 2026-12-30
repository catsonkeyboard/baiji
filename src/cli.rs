//! CLI 参数解析（无外部依赖的手写解析）

#[derive(Debug)]
pub enum ProjectsCommand {
    List,
    Edit(baiji_app::projects::Edit, String),
}

#[derive(Debug)]
pub enum SkillsCommand {
    List,
    Show(String),
    Doctor,
}

#[derive(Debug)]
pub enum LspCommand {
    Status,
    Query(baiji_app::lsp::Query),
}

/// 解析后的 CLI 选项
#[derive(Debug, Default)]
pub struct CliOptions {
    pub spec_check: Option<String>,
    pub migration_baseline: Option<std::path::PathBuf>,
    pub design: bool,
    pub clarify: bool,
    pub stages: bool,
    pub approve_spec: Option<String>,
    pub evaluation: Option<crate::evaluation::Options>,
    pub usage: Option<baiji_app::usage::Query>,
    pub cwd: Option<String>,
    pub extra_dirs: Vec<std::path::PathBuf>,
    pub projects: Option<ProjectsCommand>,
    pub lsp: Option<LspCommand>,
    pub skills: Option<SkillsCommand>,
    /// 单独运行全局配置向导，不创建聊天会话。
    pub init: bool,
    /// `-e/--exec <msg>`：headless 一次性执行
    pub exec: Option<String>,
    /// Only explicitly opted-in one-shot requests can expand local paths.
    pub refs: bool,
    pub preview_refs: bool,
    pub auto_refs: bool,
    pub index: Option<baiji_app::knowledge::Request>,
    pub images: Vec<String>,
    pub verify: bool,
    pub verify_plan: bool,
    pub changed: Vec<std::path::PathBuf>,
    /// `--session <id>`：TUI 或 headless 恢复指定会话
    pub session: Option<String>,
    pub resume_latest: bool,
    pub session_command: Option<SessionCommand>,
    pub search: Option<String>,
    pub archived: bool,
    pub favorites: bool,
    pub json: bool,
    pub stream_json: bool,
    pub output: Option<String>,
    pub model: Option<String>,
    pub route: Option<baiji_app::routing::Purpose>,
    /// `--yes/-y`：headless 模式自动放行确认名单内的工具（默认拒绝）
    pub yes: bool,
    /// `--sessions`：按条件列出会话后退出
    pub list_sessions: bool,
    /// 离线只读检查。Some(true) 表示输出 JSON。
    pub doctor: Option<bool>,
    /// 仅信任本目录当前的 mcporter.json，不启动服务。
    pub trust_mcp: bool,
    pub untrust_mcp: bool,
    /// `--continue-until-done`：headless 自动接力（todo 未完成则继续，直到完成或轮次上限）
    pub continue_until_done: bool,
    /// `--plan`：以计划模式（只读规划态）启动
    pub plan: bool,
    /// `-h/--help`
    pub help: bool,
    /// `serve`：给桌面程序调用的常驻模式（只认第一个参数）
    pub serve: bool,
    /// `-V/--version`：打印版本后退出
    pub version: bool,
}

pub const USAGE: &str = "\
baiji — 终端 AI coding agent

用法:
  baiji                        交互式 TUI
  baiji -C <目录> [选项]       选择主工作目录，长选项 --cwd，放在子命令前
  baiji --add-dir <目录>       本次会话额外放行工具目录，可重复指定
  baiji -e <需求> --design [--stages]                         起草带验收用例的规格
  baiji --session <id> --clarify -e <回答>             完善有待确认问题的草稿
  baiji spec check <规格名> [--json]                离线核对需求、任务和用例
  baiji --session <id> --approve-spec <摘要> -e <实施要求> [--verify]
  baiji eval <用例>=<结果文件> ... [--json] [--require-behavior] [--require-delivery] [--require-first-pass] [--min-runs N]
       [--baseline <历史报告> ...] [--fail-on-regression]
       [--max-token-growth <百分比>] [--max-time-growth <百分比>]
                               离线比较执行质量、历史趋势、耗时、用量和费用估算
  baiji usage [summary|session|project|model|vendor|date|source|budget] [--json]
       [--period today|week|month|all] [--from YYYY-MM-DD] [--to YYYY-MM-DD]
       [--all-projects] [--session ID] [--vendor ID] [--model ID]
                               离线查看用量、费用估算和预算，默认当前项目本月
  baiji projects [list] [--json]   离线查看最近项目
  baiji projects <add|pin|unpin|forget> <目录> [--json]
  baiji init                   配置语言、厂商、端点、API Key 和模型
  baiji -e \"<消息>\" [--yes]    headless 一次性执行（回答打印到 stdout）
  baiji -e \"<消息>\" [--json | --stream-json] [--output <文件>] [--model <模型名>]
  baiji -e \"<消息>\" --session <id>
                               在指定历史会话上继续
  baiji -e \"分析 @src/main.rs#L10-100 和 @src/\" --refs
                               附加项目文件、指定行或目录清单，仅本次运行有效
  baiji -e \"分析 @git:diff\" --preview-refs
                               离线预览引用，也支持 @git:staged、@git:last，不创建会话
  baiji skills [list|doctor] [--json]          离线查看技能清单或诊断技能与 MCP 配置
  baiji skills show <名称> [--json]           查看指定技能的来源、说明和启用状态
  baiji lsp [status] [--json]                  查看语言服务器，不启动进程
  baiji lsp diagnostics <文件> [--json]       在可信项目中启动本地服务器并复查诊断
  baiji lsp <definition|references|type|hover|signature> <文件:行:列> [--json]
                                               查询符号，行列从 1 开始
  baiji index [status|build|rebuild|overview] [--json]
                               本地代码索引、增量更新和架构概览
  baiji index impact [in:目录 ...] [路径或符号] [--json]
  baiji index migration <路径#旧名称> <新名称> [keep] [--baseline <原报告>] [--json]
  baiji index <search|related|flow|task> <关键词或符号> [--json]
                               查询定义、跨文件关联、调用链或任务候选
  baiji --verify-plan [--changed <路径> ...] [--json]   离线列出验证计划
  baiji -e \"<消息>\" --verify   任务结束后执行验证，报告输出至 stderr
  baiji --continue             继续当前项目最近一次有对话的会话（可配合 -e）
  baiji --session <id> -e /continue
                               明确继续已保存的未完成任务
  baiji --session <id>         恢复指定会话（可配合 -e）
  baiji --sessions [--search <关键词>] [--favorites] [--archived] [--json]
                               查看会话，默认隐藏归档，--archived 仅看归档
  baiji session rename <id> <标题>
  baiji session favorite|unfavorite|pin|unpin|archive|unarchive <id>
  baiji session summary <id> [--json]
  baiji session export <id> <文件.md|文件.json>
  baiji --doctor [--json]       只读检查配置、模型与 MCP 信任状态，不联网
  baiji --untrust-mcp          撤销当前项目的 MCP 信任，不启动任何服务
  baiji --trust-mcp            信任当前目录已审核的 mcporter.json，配置变化后需重新授权
  baiji serve                  给桌面程序调用的常驻模式（标准输入输出，按行 JSON）
  baiji -e \"<消息>\" --plan     只读规划模式（给出计划，不改文件；亦可直接进 TUI）
  baiji -h | --help            本帮助
  baiji -V | --version         打印版本

选项:
  -e, --exec <msg>     headless 执行的消息
  --session <id>       恢复的会话 ID（见 --sessions）
  -y, --yes            headless 模式自动放行需确认的工具（默认拒绝）
      --continue-until-done
                       自动接力：todo 未完成则继续，直到完成或轮次上限
      --plan           计划模式启动：仅只读工具可用，用于先规划后执行
      --sessions       列出会话（别名 --list-sessions）
      --search <词>    限 --sessions，匹配标题、正文、ID 或项目
      --favorites      限 --sessions，只列收藏
      --archived       限 --sessions，只列归档
      --json           -e 输出唯一 JSON 结果，也支持 --doctor、--sessions 和 session summary
      --stream-json    -e 逐行输出 JSON 事件，最后一条 result 为准
      --output <文件>   -e 保存最终回答或 JSON 结果，不覆盖已有文件
      --auto-refs          按 -e 任务选择代码，可用 --preview-refs 先预览
      --image <路径>    -e 附加工作区图片，可重复指定 8 次。配合 --preview-refs 离线预览
      --route <任务>    仅本次 -e 选择 chat、coding 或 architecture 路由
      --model <模型名>  仅覆盖本次 -e 的模型，不修改配置
  除 --image 外，未知、重复或冲突的选项会在启动前报错。-e 后的一个参数始终作为消息读取。
  环境变量 BAIJI_TELEMETRY=file 时，把 span/event 追加写入 ~/.baiji/traces/";

#[derive(Debug)]
pub enum SessionCommand {
    Edit(String, baiji_app::SessionEdit),
    Summary(String, bool),
    Export(String, String),
}

const SESSION_ACTIONS: &[&str] = &[
    "rename",
    "favorite",
    "unfavorite",
    "pin",
    "unpin",
    "archive",
    "unarchive",
    "summary",
    "export",
];
const FLAGS: &[&str] = &[
    "--cwd",
    "--add-dir",
    "-C",
    "--help",
    "--version",
    "--exec",
    "--yes",
    "--session",
    "--sessions",
    "--list-sessions",
    "--search",
    "--archived",
    "--favorites",
    "--continue",
    "--continue-until-done",
    "--doctor",
    "--untrust-mcp",
    "--trust-mcp",
    "--verify",
    "--design",
    "--clarify",
    "--stages",
    "--approve-spec",
    "--verify-plan",
    "--changed",
    "--plan",
    "--refs",
    "--auto-refs",
    "--preview-refs",
    "--image",
    "--route",
    "--json",
    "--stream-json",
    "--output",
    "--model",
];

fn unknown(raw: &str, choices: &[&str]) -> String {
    // Avoid echoing argument values, control characters and unbounded input.
    let name = raw.split('=').next().unwrap_or_default();
    let hint = baiji_agent::suggest_name(name, choices.iter().copied())
        .map(|n| format!("，是否想用 {n}？"))
        .unwrap_or_default();
    let shown: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    format!("无法识别参数或命令 {shown}{hint}")
}

fn session(args: &[String]) -> Result<SessionCommand, String> {
    use baiji_app::SessionEdit;
    let Some((action, tail)) = args.split_first() else {
        return Err("session 缺少操作和会话 ID".into());
    };
    if !SESSION_ACTIONS.contains(&action.as_str()) {
        return Err(unknown(action, SESSION_ACTIONS));
    }
    let Some((id, rest)) = tail
        .split_first()
        .filter(|(id, _)| !id.starts_with('-') && !id.is_empty())
    else {
        return Err(format!("session {action} 缺少会话 ID"));
    };
    let op = match (action.as_str(), rest) {
        ("rename", [title]) => SessionEdit::Rename(title.clone()),
        ("favorite", []) => SessionEdit::Favorite(true),
        ("unfavorite", []) => SessionEdit::Favorite(false),
        ("pin", []) => SessionEdit::Pin(true),
        ("unpin", []) => SessionEdit::Pin(false),
        ("archive", []) => SessionEdit::Archive(true),
        ("unarchive", []) => SessionEdit::Archive(false),
        ("summary", []) => return Ok(SessionCommand::Summary(id.clone(), false)),
        ("summary", [flag]) if flag == "--json" => {
            return Ok(SessionCommand::Summary(id.clone(), true));
        }
        ("summary", [flag]) => return Err(unknown(flag, &["--json"])),
        ("export", [dest]) if !dest.trim().is_empty() => {
            return Ok(SessionCommand::Export(id.clone(), dest.clone()));
        }
        ("rename", []) => return Err("session rename 缺少标题".into()),
        ("export", []) => return Err("session export 缺少导出路径".into()),
        _ => {
            return Err(format!(
                "session {action} 参数数量或选项错误，请查看 baiji session --help"
            ));
        }
    };
    Ok(SessionCommand::Edit(id.clone(), op))
}

/// Infer the requested output contract for syntax errors only. Never treat
/// a literal prompt as a format flag or change the standalone commands.
pub fn execution_format(args: &[String]) -> (bool, bool) {
    if args.first().is_some_and(|s| {
        matches!(
            s.as_str(),
            "init"
                | "serve"
                | "session"
                | "index"
                | "lsp"
                | "skills"
                | "projects"
                | "usage"
                | "spec"
                | "eval"
        )
    }) {
        return (false, false);
    }
    let (mut exec, mut json, mut stream) = (false, false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-e" | "--exec" => {
                exec = true;
                args.next();
            }
            "--stream-json" => stream = true,
            "--json" => json = true,
            _ => {}
        }
    }
    (exec && json, exec && stream)
}

/// Parse all arguments before touching HOME, project files, MCP or a model.
/// The token after -e is always literal, including "--help" and subcommand names.
pub fn parse(args: &[String]) -> Result<CliOptions, String> {
    // Prefix form also works before standalone subcommands such as index.
    if let [flag, path, tail @ ..] = args
        && matches!(flag.as_str(), "-C" | "--cwd")
    {
        if path.trim().is_empty() || path.starts_with('-') {
            return Err("--cwd 缺少有效目录".into());
        }
        let mut opts = parse_inner(tail)?;
        if opts.cwd.is_some() || opts.serve || opts.init {
            return Err("此处不能再次指定工作目录或切换常驻服务".into());
        }
        opts.cwd = Some(path.clone());
        return Ok(opts);
    }
    parse_inner(args)
}

fn parse_inner(args: &[String]) -> Result<CliOptions, String> {
    let mut opts = CliOptions::default();
    if let Some((subcommand, tail)) = args.split_first().filter(|(s, _)| {
        matches!(
            s.as_str(),
            "session"
                | "serve"
                | "init"
                | "index"
                | "lsp"
                | "skills"
                | "projects"
                | "usage"
                | "spec"
                | "eval"
        )
    }) {
        if tail == ["--help"] || tail == ["-h"] {
            opts.help = true;
        } else if subcommand == "spec" {
            let args = tail.strip_suffix(&["--json".to_owned()]).unwrap_or(tail);
            opts.json = args.len() != tail.len();
            match args {
                [op, name] if op == "check" && !name.starts_with('-') => {
                    opts.spec_check = Some(name.clone())
                }
                _ => return Err("用法 baiji spec check <规格名> [--json]".into()),
            }
        } else if subcommand == "eval" {
            opts.evaluation = Some(crate::evaluation::parse(tail)?);
        } else if subcommand == "usage" {
            let (q, json) = crate::usage::parse(tail)?;
            opts.usage = Some(q);
            opts.json = json;
        } else if subcommand == "projects" {
            use baiji_app::projects::Edit;
            let args = tail.strip_suffix(&["--json".to_owned()]).unwrap_or(tail);
            opts.json = args.len() != tail.len();
            let usage = "用法 baiji projects [list|add|pin|unpin|forget] [目录] [--json]";
            opts.projects = Some(match args {
                [] => ProjectsCommand::List,
                [op] if op == "list" => ProjectsCommand::List,
                [op, path] if !path.starts_with('-') && !path.trim().is_empty() => {
                    ProjectsCommand::Edit(
                        match op.as_str() {
                            "add" => Edit::Visit,
                            "pin" => Edit::Pin(true),
                            "unpin" => Edit::Pin(false),
                            "forget" => Edit::Forget,
                            _ => return Err(usage.into()),
                        },
                        path.clone(),
                    )
                }
                _ => return Err(usage.into()),
            });
        } else if subcommand == "skills" {
            let args = tail.strip_suffix(&["--json".to_owned()]).unwrap_or(tail);
            opts.json = args.len() != tail.len();
            opts.skills = Some(match args {
                [] => SkillsCommand::List,
                [s] if s == "list" => SkillsCommand::List,
                [s] if s == "doctor" => SkillsCommand::Doctor,
                [s, name] if s == "show" && !name.trim().is_empty() && !name.starts_with('-') => {
                    SkillsCommand::Show(name.clone())
                }
                _ => return Err("用法 baiji skills [list|show <名称>|doctor] [--json]".into()),
            });
        } else if subcommand == "lsp" {
            let args = tail.strip_suffix(&["--json".to_owned()]).unwrap_or(tail);
            opts.json = args.len() != tail.len();
            let usage = "用法 baiji lsp [status|definition|references|type|hover|signature|diagnostics] [文件[:行:列]] [--json]";
            opts.lsp = Some(match args {
                [] => LspCommand::Status,
                [status] if status == "status" => LspCommand::Status,
                [action, target] if !target.starts_with('-') => LspCommand::Query(
                    baiji_app::lsp::Query::parse(action, target).map_err(|_| usage)?,
                ),
                _ => return Err(usage.into()),
            });
        } else if subcommand == "index" {
            let (args, json) = tail
                .strip_suffix(&["--json".to_owned()])
                .map_or((tail, false), |rest| (rest, true));
            let args = match args {
                [start @ .., flag, file]
                    if flag == "--baseline"
                        && start.first().is_some_and(|s| s == "migration")
                        && !file.trim().is_empty()
                        && !file.starts_with('-') =>
                {
                    opts.migration_baseline = Some(file.into());
                    start
                }
                _ => args,
            };
            if args
                .iter()
                .any(|s| s.starts_with('-') || s.trim().is_empty())
            {
                return Err(
                    "index 只接受操作、查询和末尾的 --json。migration 允许 --baseline <原报告>。"
                        .into(),
                );
            }
            let raw = if args.is_empty() {
                "status".into()
            } else {
                args.join(" ")
            };
            let usage = "用法 baiji index [status|build|refresh|rebuild|overview|search|related|impact|migration|flow|task] [in:目录 ...] [关键词] [--json]";
            opts.index = Some(baiji_app::knowledge::Request::parse(&raw).map_err(|_| usage)?);
            opts.json = json;
        } else if subcommand == "session" {
            opts.session_command = Some(session(tail)?);
        } else if !tail.is_empty() {
            return Err(format!("{subcommand} 需要单独使用，不接受额外参数"));
        } else {
            opts.serve = subcommand == "serve";
            opts.init = subcommand == "init";
        }
        return Ok(opts);
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut iter = args.iter();
    while let Some(raw) = iter.next() {
        let name = match raw.as_str() {
            "-h" => "--help",
            "-V" => "--version",
            "-e" => "--exec",
            "-C" => "--cwd",
            "-y" => "--yes",
            "--list-sessions" => "--sessions",
            other => other,
        };
        if !seen.insert(name) && !matches!(name, "--image" | "--add-dir" | "--changed") {
            return Err(format!("重复指定 {name}"));
        }
        let mut value = || {
            iter.next()
                .filter(|s| !s.trim().is_empty() && (name == "--exec" || !s.starts_with('-')))
                .cloned()
                .ok_or_else(|| format!("{name} 缺少有效参数"))
        };
        match name {
            "--help" => opts.help = true,
            "--version" => opts.version = true,
            "--exec" => opts.exec = Some(value()?),
            "--cwd" => opts.cwd = Some(value()?),
            "--add-dir" => {
                if opts.extra_dirs.len() >= baiji_app::projects::MAX_EXTRA {
                    return Err("最多指定 8 个额外工作目录".into());
                }
                opts.extra_dirs.push(value()?.into());
            }
            "--session" => opts.session = Some(value()?),
            "--search" => opts.search = Some(value()?),
            "--yes" => opts.yes = true,
            "--plan" => opts.plan = true,
            "--verify" => opts.verify = true,
            "--design" => opts.design = true,
            "--clarify" => opts.clarify = true,
            "--stages" => opts.stages = true,
            "--approve-spec" => {
                let digest = value()?;
                if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("--approve-spec 需要 spec check 返回的完整摘要".into());
                }
                opts.approve_spec = Some(digest.to_ascii_lowercase());
            }
            "--verify-plan" => opts.verify_plan = true,
            "--changed" => {
                let path = value()?;
                if opts.changed.len() >= 128
                    || path.len() > 1024
                    || path.contains('\\')
                    || path.chars().any(char::is_control)
                    || !std::path::Path::new(&path)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    return Err("--changed 需要工作区内的相对路径，最多 128 个".into());
                }
                opts.changed.push(path.into());
            }
            "--image" => {
                if opts.images.len() >= baiji_app::vision::MAX_IMAGES {
                    return Err("每次请求最多附加 8 张图片".into());
                }
                opts.images.push(value()?);
            }
            "--refs" => opts.refs = true,
            "--auto-refs" => opts.auto_refs = true,
            "--preview-refs" => opts.preview_refs = true,
            "--sessions" => opts.list_sessions = true,
            "--continue" => opts.resume_latest = true,
            "--continue-until-done" => opts.continue_until_done = true,
            "--archived" => opts.archived = true,
            "--favorites" => opts.favorites = true,
            "--untrust-mcp" => opts.untrust_mcp = true,
            "--trust-mcp" => opts.trust_mcp = true,
            "--doctor" => opts.doctor = Some(false),
            "--json" => opts.json = true,
            "--stream-json" => opts.stream_json = true,
            "--output" => opts.output = Some(value()?),
            "--route" => {
                opts.route = Some(
                    baiji_app::routing::Purpose::parse_task(&value()?)
                        .ok_or("--route 仅支持 chat、coding、architecture")?,
                );
            }
            "--model" => {
                let id = value()?;
                if id.len() > 256 || id.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(
                        "--model 需要有效的模型名，不得包含空白或控制字符，最多 256 字节".into(),
                    );
                }
                opts.model = Some(id);
            }
            _ if name.starts_with('-') => return Err(unknown(name, FLAGS)),
            _ => {
                return Err(unknown(
                    name,
                    &[
                        "session", "init", "serve", "index", "lsp", "skills", "projects", "usage",
                    ],
                ));
            }
        }
    }

    // Standalone operations and lists have a closed set of companions.
    for (mode, allowed) in [
        ("--help", &[][..]),
        ("--version", &[]),
        ("--untrust-mcp", &[]),
        ("--trust-mcp", &[]),
        ("--verify-plan", &["--changed", "--json"]),
        ("--doctor", &["--json"]),
        (
            "--sessions",
            &["--json", "--search", "--favorites", "--archived"],
        ),
        (
            "--preview-refs",
            if opts.auto_refs {
                &["--exec", "--image", "--auto-refs", "--refs"][..]
            } else {
                &["--exec", "--image"][..]
            },
        ),
    ] {
        if seen.contains(mode)
            && let Some(other) = seen
                .iter()
                .find(|&&arg| arg != mode && arg != "--cwd" && !allowed.contains(&arg))
        {
            return Err(format!("{mode} 不能与 {other} 同时使用"));
        }
    }
    if !opts.list_sessions {
        for flag in ["--search", "--favorites", "--archived"] {
            if seen.contains(flag) {
                return Err(format!("{flag} 需要配合 --sessions 使用"));
            }
        }
    }
    if opts.stages && !opts.design {
        return Err("--stages 需要搭配 --design".into());
    }
    if opts.clarify
        && (opts.design
            || opts.approve_spec.is_some()
            || opts.session.is_none()
            || opts.verify
            || opts.continue_until_done
            || opts.resume_latest)
    {
        return Err("--clarify 仅用于 --session 指定的待澄清草稿，不能同时实施或验证".into());
    }
    if opts.design || opts.clarify || opts.approve_spec.is_some() {
        if opts
            .exec
            .as_deref()
            .is_none_or(|s| s.trim().is_empty() || s.trim() == "/continue")
            || opts.plan
        {
            return Err("规格操作需要 -e 和非只读模式".into());
        }
        if opts.design
            && (opts.verify
                || opts.continue_until_done
                || opts.approve_spec.is_some()
                || opts.session.is_some()
                || opts.resume_latest)
        {
            return Err("--design 仅用于新会话起草，审阅后单独批准实施".into());
        }
        if opts.approve_spec.is_some() && opts.session.is_none() {
            return Err("--approve-spec 必须明确指定 --session".into());
        }
    }
    if !opts.verify_plan && !opts.changed.is_empty() {
        return Err("--changed 需要配合 --verify-plan".into());
    }
    if opts.doctor.is_some() {
        opts.doctor = Some(opts.json);
    } else if opts.json && !opts.list_sessions && !opts.verify_plan && opts.exec.is_none() {
        return Err("--json 需要搭配 -e、--doctor、--sessions 或 session summary".into());
    }
    if opts.json && opts.stream_json {
        return Err("--json 和 --stream-json 不能同时指定".into());
    }
    if opts.exec.is_none() {
        for flag in [
            "--model",
            "--route",
            "--image",
            "--output",
            "--stream-json",
            "--yes",
            "--verify",
            "--refs",
            "--auto-refs",
            "--preview-refs",
            "--continue-until-done",
        ] {
            if seen.contains(flag) {
                return Err(format!("{flag} 需要配合 -e <消息> 使用"));
            }
        }
    }
    if opts.route.is_some() && (opts.model.is_some() || !opts.images.is_empty()) {
        return Err("--route 不能与 --model 或 --image 同时指定".into());
    }
    if opts.resume_latest && opts.session.is_some() {
        return Err("--continue 与 --session 不能同时使用".into());
    }
    if opts.plan && (opts.verify || opts.continue_until_done) {
        return Err("--plan 不能与 --verify 或 --continue-until-done 同时使用".into());
    }
    if opts
        .exec
        .as_deref()
        .is_some_and(|text| text.trim() == "/continue")
        && ((!opts.resume_latest && opts.session.is_none())
            || opts.plan
            || opts.refs
            || !opts.images.is_empty()
            || opts.auto_refs
            || opts.preview_refs)
    {
        return Err("请用 --continue -e /continue 或 --session <id> -e /continue 继续已有任务，不能与计划模式或引用选项合用".into());
    }
    Ok(opts)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn try_parse(args: &[&str]) -> Result<CliOptions, String> {
        parse(&args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>())
    }
    fn ok(args: &[&str]) -> CliOptions {
        try_parse(args).unwrap()
    }
    #[test]
    fn only_an_empty_invocation_defaults_to_tui() {
        let opts = ok(&[]);
        assert!(!opts.help && !opts.version && opts.exec.is_none() && !opts.serve);
        assert!(ok(&["--plan"]).plan);
        assert!(ok(&["--continue"]).resume_latest);
        assert_eq!(ok(&["--session", "id"]).session.as_deref(), Some("id"));
        assert!(ok(&["-h"]).help && ok(&["--help"]).help);
        assert!(ok(&["-V"]).version && ok(&["--version"]).version);
    }

    #[test]
    fn prompt_is_always_a_value_even_when_it_looks_like_a_command() {
        for msg in [
            "--untrust-mcp",
            "--trust-mcp",
            "--doctor",
            "--refs",
            "--verify",
            "--help",
            "-e",
            "serve",
            "session",
            "init",
            "--bogus",
            "继续",
        ] {
            let opts = ok(&["-e", msg]);
            assert_eq!(opts.exec.as_deref(), Some(msg));
            assert!(
                !opts.serve
                    && !opts.help
                    && !opts.untrust_mcp
                    && !opts.trust_mcp
                    && !opts.refs
                    && !opts.init
                    && !opts.verify
            );
            assert!(opts.doctor.is_none() && opts.session_command.is_none());
        }
    }

    #[test]
    fn compatible_execution_flags_and_aliases() {
        let opts = ok(&[
            "--exec",
            "继续",
            "--session",
            "sess_1",
            "-y",
            "--continue-until-done",
            "--verify",
        ]);
        assert_eq!(opts.exec.as_deref(), Some("继续"));
        assert_eq!(opts.session.as_deref(), Some("sess_1"));
        assert!(opts.yes && opts.continue_until_done && opts.verify);
        let opts = ok(&["-e", "@a", "--refs", "--plan", "--continue"]);
        assert!(opts.refs && opts.plan && opts.resume_latest && !opts.yes);
        assert!(ok(&["--preview-refs", "-e", "@a"]).preview_refs);
        assert!(ok(&["--continue", "-e", "/continue"]).resume_latest);
        assert!(ok(&["--verify-plan"]).verify_plan);
        assert!(ok(&["--trust-mcp"]).trust_mcp);
        assert_eq!(ok(&["--doctor"]).doctor, Some(false));
        assert_eq!(ok(&["--json", "--doctor"]).doctor, Some(true));
    }

    #[test]
    fn subcommands_validate_their_own_arguments() {
        assert!(ok(&["init"]).init && ok(&["serve"]).serve);
        for cmd in ["init", "serve", "session"] {
            assert!(ok(&[cmd, "--help"]).help);
        }
        let opts = ok(&[
            "--list-sessions",
            "--search",
            "回归",
            "--archived",
            "--favorites",
            "--json",
        ]);
        assert!(opts.list_sessions && opts.archived && opts.favorites && opts.json);
        assert_eq!(opts.search.as_deref(), Some("回归"));
        assert!(
            matches!(ok(&["session","rename","id","--continue"]).session_command,Some(SessionCommand::Edit(_,baiji_app::SessionEdit::Rename(title))) if title=="--continue")
        );
        assert!(matches!(
            ok(&["session", "summary", "id", "--json"]).session_command,
            Some(SessionCommand::Summary(_, true))
        ));
        for args in [
            &["init", "-e", "oops"][..],
            &["serve", "--doctor"],
            &["serve", "--yes"],
            &["--yes", "serve"],
            &["session"],
            &["session", "rename", "id"],
            &["session", "export", "id"],
            &["session", "pin", "id", "extra"],
        ] {
            assert!(try_parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn missing_values_duplicates_and_incompatible_modes_are_errors() {
        for args in [
            &["-e"][..],
            &["--exec", " "],
            &["--session"],
            &["--session", "-y", "-e", "x"],
            &["--sessions", "--search", "--json"],
            &["--doctor", "--trust-mcp"],
            &["--trust-mcp", "--plan"],
            &["--continue", "--session", "id"],
            &["--verify-plan", "--yes"],
            &["--verify", "--plan", "-e", "x"],
            &["--plan", "--continue-until-done", "-e", "x"],
            &["--preview-refs", "--continue", "-e", "@a"],
            &["--preview-refs", "--refs", "-e", "@a"],
            &["--sessions", "--continue"],
            &["--sessions", "-e", "x"],
            &["--sessions", "--yes"],
            &["--sessions", "--list-sessions"],
            &["--doctor", "--doctor"],
            &["-e", "x", "--exec", "y"],
            &["-y", "--yes", "-e", "x"],
            &["-e", "/continue"],
            &["-e", "/continue", "--continue", "--plan"],
            &["--json", "--stream-json", "-e", "hi"],
            &["--output", "name"],
            &["--model", "-e", "hi"],
            &["--model", "name with space", "-e", "hi"],
            &["-e", "hi", "--model", "one", "--model", "two"],
            &["-e", "hi", "--output", "one", "--output", "two"],
            &["-e", "hi", "--output", "--json"],
            &["--sessions", "--stream-json"],
            &["--doctor", "--model", "name"],
            &["-e", "hi", "--preview-refs", "--json"],
        ] {
            assert!(try_parse(args).is_err(), "{args:?}");
        }
        for flag in [
            "--json",
            "--stream-json",
            "--output",
            "--model",
            "--favorites",
            "--archived",
            "--continue-until-done",
            "--refs",
            "--verify",
            "--yes",
            "--preview-refs",
        ] {
            assert!(try_parse(&[flag]).is_err());
        }
    }

    #[test]
    fn task_route_is_explicit_and_conflicts_with_pinned_models_and_images() {
        for id in ["chat", "coding", "architecture"] {
            assert_eq!(ok(&["-e", "ask", "--route", id]).route.unwrap().name(), id);
        }
        for invalid in [
            &["--route", "coding"][..],
            &["--route", "vision", "-e", "ask"],
            &["--route", "review", "-e", "ask"],
            &["--route", "chat", "-e", "ask", "--image", "demo.png"],
            &["--route", "coding", "--model", "x", "-e", "ask"],
            &["--route", "chat", "--route", "coding", "-e", "ask"],
        ] {
            assert!(try_parse(invalid).is_err());
        }
    }

    #[test]
    fn repeated_image_paths_preserve_order_and_never_change_standalone_commands() {
        let opts = ok(&[
            "--image", "a b.png", "-e", "--image", "--image", "c.webp", "--model", "vision",
            "--json",
        ]);
        assert_eq!(opts.images, ["a b.png", "c.webp"]);
        assert_eq!(opts.exec.as_deref(), Some("--image"));
        for args in [
            &["--image", "a.png"][..],
            &["--image", "a.png", "--doctor"],
            &["-e", "hello", "--image", "--json"],
            &["--continue", "-e", "/continue", "--image", "x.png"],
            &["--image", "x.png", "--trust-mcp"],
        ] {
            assert!(try_parse(args).is_err(), "{args:?}");
        }
        let mut flags = vec!["-e", "look"];
        for _ in 0..8 {
            flags.extend(["--image", "a.png"]);
        }
        assert!(try_parse(&flags).is_ok());
        flags.extend(["--image", "b.png"]);
        assert!(try_parse(&flags).is_err());
    }

    #[test]
    fn automation_flags_are_limited_to_one_shot_and_prompt_stays_literal() {
        let opts = ok(&[
            "--json",
            "-e",
            "--model",
            "--output",
            "result.json",
            "--model",
            "acme/model:latest",
        ]);
        assert!(opts.json && !opts.stream_json);
        assert_eq!(opts.exec.as_deref(), Some("--model"));
        assert_eq!(opts.model.as_deref(), Some("acme/model:latest"));
        assert_eq!(opts.output.as_deref(), Some("result.json"));
        assert!(
            ok(&[
                "-e",
                "run",
                "--stream-json",
                "--verify",
                "--continue-until-done"
            ])
            .stream_json
        );
        assert!(!ok(&["-e", "--stream-json"]).stream_json);
    }

    #[test]
    fn misspellings_get_bounded_suggestions_without_echoing_values() {
        for (args, expected) in [
            (&["--sesions"][..], "--sessions"),
            (&["inti"], "init"),
            (&["session", "archvie", "id"], "archive"),
            (&["session", "summary", "id", "--jsno"], "--json"),
        ] {
            let error = try_parse(args).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        let error = try_parse(&["--sesions=secret-value"]).unwrap_err();
        assert!(!error.contains("secret-value"));
        assert!(
            !try_parse(&["--long-unrelated-flag"])
                .unwrap_err()
                .contains('？')
        );
    }
}
