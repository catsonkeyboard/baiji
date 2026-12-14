//! CLI 参数解析（无外部依赖的手写解析）

/// 解析后的 CLI 选项
#[derive(Debug, Default, PartialEq)]
pub struct CliOptions {
    /// `-e/--exec <msg>`：headless 一次性执行
    pub exec: Option<String>,
    /// `--session <id>`：恢复指定会话（配合 --exec；TUI 下忽略）
    pub session: Option<String>,
    /// `--yes/-y`：headless 模式自动放行确认名单内的工具（默认拒绝）
    pub yes: bool,
    /// `--sessions`：列出全部会话后退出
    pub list_sessions: bool,
    /// 离线只读检查。Some(true) 表示输出 JSON。
    pub doctor: Option<bool>,
    /// 仅信任本目录当前的 mcporter.json，不启动服务。
    pub trust_mcp: bool,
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
  baiji -e \"<消息>\" [--yes]    headless 一次性执行（回答打印到 stdout）
  baiji -e \"<消息>\" --session <id>
                               在指定历史会话上继续
  baiji --sessions             列出全部会话
  baiji --doctor [--json]       只读检查配置、模型与 MCP 信任状态，不联网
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
      --sessions       列出会话
  环境变量 BAIJI_TELEMETRY=file 时，把 span/event 追加写入 ~/.baiji/traces/";

/// 解析参数（未知参数忽略，保持前向兼容）
pub fn parse(args: &[String]) -> CliOptions {
    // serve 是子命令，只认第一个参数：`-e serve` 里的 serve 是消息正文，不是子命令
    let mut opts = CliOptions {
        serve: args.first().is_some_and(|a| a == "serve"),
        ..CliOptions::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => opts.help = true,
            "-V" | "--version" => opts.version = true,
            "--doctor" if args.len() == 1 => opts.doctor = Some(false),
            "--doctor" if args.len() == 2 && args.iter().any(|a| a == "--json") => {
                opts.doctor = Some(true)
            }
            "--doctor" => opts.help = true,
            "--trust-mcp" if args.len() == 1 => opts.trust_mcp = true,
            "--trust-mcp" => opts.help = true,
            "--sessions" | "--list-sessions" => opts.list_sessions = true,
            "-y" | "--yes" => opts.yes = true,
            "--continue-until-done" => opts.continue_until_done = true,
            "--plan" => opts.plan = true,
            "-e" | "--exec" => {
                if let Some(msg) = args.get(i + 1) {
                    opts.exec = Some(msg.clone());
                    i += 1;
                } else {
                    opts.help = true; // -e 缺参数 → 显示用法
                }
            }
            "--session" => {
                // 缺值 / 后面跟的是另一个选项 → 显示用法，而不是静默开一个新会话
                match args.get(i + 1).filter(|v| !v.starts_with('-')) {
                    Some(id) => {
                        opts.session = Some(id.clone());
                        i += 1;
                    }
                    None => opts.help = true,
                }
            }
            _ => {}
        }
        i += 1;
    }
    opts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| String::from(*s)).collect()
    }

    #[test]
    fn doctor_is_standalone_and_never_intercepts_an_exec_prompt() {
        assert_eq!(parse(&args(&["--doctor"])).doctor, Some(false));
        assert_eq!(parse(&args(&["--doctor", "--json"])).doctor, Some(true));
        assert!(parse(&args(&["--doctor", "--trust-mcp"])).help);
        assert!(parse(&args(&["serve", "--doctor"])).help);
        assert_eq!(parse(&args(&["-e", "--doctor"])).doctor, None);
    }

    #[test]
    fn test_parse_defaults_to_tui() {
        assert_eq!(parse(&[]), CliOptions::default());
    }

    #[test]
    fn test_parse_exec_and_flags() {
        let opts = parse(&args(&["-e", "帮我修这个 bug"]));
        assert_eq!(opts.exec.as_deref(), Some("帮我修这个 bug"));
        assert!(!opts.yes);

        let opts = parse(&args(&["--exec", "hello", "--yes"]));
        assert_eq!(opts.exec.as_deref(), Some("hello"));
        assert!(opts.yes);

        let opts = parse(&args(&["--exec", "继续", "--session", "sess_1", "-y"]));
        assert_eq!(opts.session.as_deref(), Some("sess_1"));
        assert!(opts.yes);
    }

    #[test]
    fn test_parse_exec_without_value_shows_help() {
        let opts = parse(&args(&["-e"]));
        assert!(opts.help);
        assert_eq!(opts.exec, None);
    }

    #[test]
    fn test_trust_mcp_must_be_explicit_and_standalone() {
        assert!(parse(&args(&["--trust-mcp"])).trust_mcp);
        assert!(!parse(&args(&["-e", "--trust-mcp"])).trust_mcp);
        assert!(parse(&args(&["--trust-mcp", "--plan"])).help);
        assert!(!parse(&args(&["--yes"])).trust_mcp);
    }

    #[test]
    fn test_parse_list_and_help() {
        assert!(parse(&args(&["-e", "x", "--session"])).help);
        assert!(parse(&args(&["--session", "-y", "-e", "x"])).help);
        assert!(parse(&args(&["--sessions"])).list_sessions);
        assert!(parse(&args(&["--list-sessions"])).list_sessions);
        assert!(parse(&args(&["-h"])).help);
        assert!(parse(&args(&["--help"])).help);
    }

    #[test]
    fn test_parse_continue_until_done() {
        let opts = parse(&args(&["-e", "做个大任务", "--continue-until-done"]));
        assert!(opts.continue_until_done);
        assert_eq!(opts.exec.as_deref(), Some("做个大任务"));
        assert!(!parse(&args(&["-e", "x"])).continue_until_done);
    }

    #[test]
    fn test_parse_plan() {
        let opts = parse(&args(&["-e", "先规划", "--plan"]));
        assert!(opts.plan);
        assert_eq!(opts.exec.as_deref(), Some("先规划"));
        assert!(!parse(&args(&["-e", "x"])).plan);
    }

    #[test]
    fn test_parse_serve_only_as_first_argument() {
        assert!(parse(&args(&["serve"])).serve);
        assert!(!parse(&args(&["-e", "serve"])).serve);
        assert_eq!(
            parse(&args(&["-e", "serve"])).exec.as_deref(),
            Some("serve")
        );
        assert!(!parse(&args(&["--yes", "serve"])).serve);
    }

    #[test]
    fn test_parse_version() {
        assert!(parse(&args(&["--version"])).version);
        assert!(parse(&args(&["-V"])).version);
    }

    #[test]
    fn test_parse_ignores_unknown() {
        let opts = parse(&args(&["--future-flag", "positional"]));
        assert_eq!(opts, CliOptions::default());
    }
}
