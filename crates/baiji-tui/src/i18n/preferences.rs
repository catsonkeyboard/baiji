use super::Lang;
use baiji_app::preferences::{DisplayValue, Error, Origin, Scope};

macro_rules! labels {
    ($($name:ident: $en:literal, $zh:literal;)*) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Word { $($name,)* }
        impl Lang {
            pub(crate) fn pref(self, word: Word) -> &'static str {
                let (en,zh) = match word { $(Word::$name => ($en,$zh),)* };
                if self == Self::Zh { zh } else { en }
            }
        }
    };
}

labels! {
    Title: "Settings", "配置中心";
    Usage: "Use /settings [global|project] [group|field]. Enter values only in the editor.", "用法 /settings [global|project] [分组或字段]。请在编辑框内输入配置值。";
    Global: "Global", "全局";
    Project: "Project", "项目";
    Default: "Default", "默认";
    Effective: "Merged", "合并结果";
    Source: "Source", "生效来源";
    Active: "Running", "当前运行";
    New: "Write", "写入值";
    Reset: "Restore default", "恢复默认";
    Inherit: "Remove override", "移除覆盖";
    Immediate: "Applies on save", "保存后生效";
    Restart: "Applies on restart", "重启后生效";
    Pending: "Running value differs", "运行值与配置不同";
    Override: "Overridden by a higher priority setting", "有更高优先级的配置覆盖此值";
    Saved: "Saved", "已保存";
    Reload: "Files reloaded. Running settings unchanged.", "已重读文件，运行配置保持不变";
    Warnings: "Loader warnings", "加载警告";
    Search: "Find", "搜索";
    NoMatch: "No matching fields", "没有匹配字段";
    BrowseKeys: "↑↓ field  ←→ group  Tab scope  / find  Enter edit/open  r reset  F5 reload  Esc back", "↑↓ 选择  ←→ 分组  Tab 范围  / 搜索  Enter 编辑或打开  r 重置  F5 刷新  Esc 返回";
    EditKeys: "Enter review  Ctrl+U clear  Esc cancel", "Enter 预览  Ctrl+U 清空  Esc 取消";
    FindKeys: "Enter select  Ctrl+U clear  Esc clear search", "Enter 选择  Ctrl+U 清空  Esc 退出搜索";
    ConfirmKeys: "y save  n / Esc cancel", "y 保存  n / Esc 取消";
    Ready: "Valid", "校验通过";
    Variable: "Variable name", "变量名";
    KeyHint: "e bind an existing environment variable · Enter replace key", "e 绑定已有环境变量 · Enter 替换密钥";
    EnvHint: "Process environment is read-only. Change the shell and restart.", "进程环境只读。请在启动终端修改后重启。";
    Route: "Enter opens /config for the provider, endpoint, key and model.", "Enter 打开 /config，统一设置厂商、端点、密钥和模型。";
    Options: "↑↓ choose", "↑↓ 切换";
    Array: "Replace the entire JSON array.", "将替换整个 JSON 数组。";
    Shell: "Runs shell commands. Replace with a JSON array of objects.", "会执行系统命令。请用 JSON 对象数组整体替换。";
    Policy: "Check the trust scope. An empty confirmation list skips ordinary prompts.", "请检查授权范围。确认工具列表为空会跳过常规确认。";
    Verify: "Automatic repairs may use model calls.", "自动修复可能调用模型。";
    Plan: "Exit plan mode before editing project settings.", "请先退出计划模式再编辑项目配置。";
    Set: "set", "已设置";
    Missing: "unset", "未设置";
    Auto: "auto", "自动";
    Off: "off", "关闭";
    Ignored: "ignored", "已忽略";
    Open: "Enter to open", "Enter 打开";
    Items: "items", "项";
    Read: "Cannot read settings files", "无法读取配置文件";
    Invalid: "Enter a valid value", "请输入有效值";
    Range: "Enter an integer in range", "请输入范围内的整数";
    BadList: "Invalid JSON array or entry", "JSON 数组或条目无效";
    BadVariable: "Invalid variable name", "变量名无效";
    MissingVariable: "Variable is missing, empty or unusable", "变量不存在、为空或不可用";
    ReadOnly: "Read-only or already inherited", "只读或已继承";
    Restricted: "Global only", "仅限全局";
    Unsafe: "Project file is not a separate regular file", "项目配置路径不独立或不是普通文件";
    Order: "Base delay must not exceed the maximum", "初始延时不能超过最大延时";
    Provider: "Check provider, model and key", "请检查厂商、模型和密钥";
    Conflict: "Settings changed. F5 to reload, restart for a changed provider.", "文件已更改。按 F5 重读，厂商配置变更请重启。";
    Busy: "Settings are busy. Try again when idle.", "当前忙碌，请稍后再试。";
    Write: "Could not save settings", "配置保存失败";
}
use Word::*;

impl Lang {
    pub(crate) fn pref_scope(self, scope: Scope) -> &'static str {
        self.pref(if scope == Scope::Project {
            Project
        } else {
            Global
        })
    }
    pub(crate) fn pref_origin(self, origin: Origin) -> &'static str {
        self.pref(match origin {
            Origin::Default => Default,
            Origin::Project => Project,
            Origin::Global => Global,
            Origin::Environment(name) => return name,
        })
    }
    pub(crate) fn pref_error(self, error: Error) -> &'static str {
        self.pref(match error {
            Error::Read => Read,
            Error::Invalid => Invalid,
            Error::Range => Range,
            Error::List => BadList,
            Error::Variable => BadVariable,
            Error::MissingVariable => MissingVariable,
            Error::ReadOnly => ReadOnly,
            Error::Restricted => Restricted,
            Error::UnsafePath => Unsafe,
            Error::RetryOrder => Order,
            Error::Provider => Provider,
            Error::Conflict => Conflict,
            Error::Busy => Busy,
            Error::Write => Write,
        })
    }
    pub(crate) fn pref_value(self, value: &DisplayValue) -> String {
        use DisplayValue as D;
        match value {
            D::Missing => "—".into(),
            D::Automatic => self.pref(Auto).into(),
            D::Masked => "••••••".into(),
            D::Value(v) => crate::markdown::sanitize(v).replace('\n', " "),
            D::Count(n) => format!("{n} {}", self.pref(Items)),
            D::Variable(name, set) => {
                format!("${name} ({})", self.pref(if *set { Set } else { Missing }))
            }
            D::Switch(on) => on.to_string(),
            D::Off => self.pref(Off).into(),
            D::Ignored => self.pref(Ignored).into(),
            D::Open => self.pref(Open).into(),
        }
    }
    pub(crate) fn pref_group(self, key: &str) -> &'static str {
        let (en, zh) = match key {
            "model" => ("Model", "模型"),
            "routing" => ("Routing", "模型路由"),
            "ui" => ("Interface", "界面"),
            "tools" => ("Tools", "工具策略"),
            "verify" => ("Verification", "自动验证"),
            "context" => ("Context", "上下文"),
            "retry" => ("Retries", "重试"),
            "skills" => ("Skills", "技能"),
            "usage" => ("Usage & cost", "使用量与成本"),
            "hooks" => ("Hooks", "钩子"),
            "web" => ("Web", "联网"),
            "env" => ("Environment", "环境变量"),
            _ => ("MCP", "MCP"),
        };
        if self == Self::Zh { zh } else { en }
    }
}

impl Lang {
    pub(crate) fn pref_description(self, key: &str) -> &'static str {
        let (en, zh) = match key {
            "model" => (
                "Chat model ID. Automatic discovery runs on the next startup.",
                "对话模型 ID。恢复自动发现后，下次启动时选择模型。",
            ),
            "routing.allow_cross_provider" => (
                "Allow other profiles or providers to receive history, tools and images. Review the global routes first.",
                "允许其他配置或供应商接收会话历史、工具结果及图片。请先核对全局路由。",
            ),
            "routing.default_task" => (
                "Default task outside plan mode.",
                "非计划模式的默认任务类型。",
            ),
            "routing.routes" => (
                "JSON object by task. Each rule accepts primary, fallbacks and max_output_tokens.",
                "按任务填写 JSON 对象，规则支持 primary、fallbacks 和 max_output_tokens。",
            ),
            "routing.cooldown_secs" => (
                "Cooldown after a transient failure in seconds. Zero disables it.",
                "临时故障后的冷却秒数，0 关闭。",
            ),
            "routing.first_response_timeout_secs" => (
                "First response timeout in seconds. Zero uses the provider timeout.",
                "首个有效响应的超时秒数，0 沿用供应商超时。",
            ),
            "routing.max_requests_per_task" => (
                "Model calls per task, counting retries, summaries and subagents. Zero disables the cap.",
                "单任务模型请求总数，含重试、摘要和子代理。0 不限制。",
            ),
            "routing.max_output_tokens" => (
                "Output token limit per routed request.",
                "每次路由请求的输出 Token 上限。",
            ),
            "/route" => (
                "Show active routes, budgets and cooldowns.",
                "查看当前路由、预算和冷却状态。",
            ),
            "vision_model" => (
                "Vision model for terminal, CLI and desktop image requests.",
                "终端、命令行和桌面端带图请求的默认视觉模型。",
            ),
            "thinking" => (
                "Reasoning effort for the next request.",
                "下一次请求的思考强度。",
            ),
            "max_tokens" => (
                "Output token limit per response, capped by the model.",
                "每次回答的输出 Token 上限，受模型能力限制。",
            ),
            "max_turns" => (
                "Maximum model turns per run.",
                "单次运行允许的最大模型轮次。",
            ),
            "ui.theme" => (
                "Palette preset. Custom colors override it.",
                "配色预设，自定义颜色优先。",
            ),
            "ui.layout" => (
                "Standard, compact without group gaps, or centered focus mode.",
                "标准、紧凑（去掉分组空行）或专注（居中阅读）。",
            ),
            "ui.input_rows" => (
                "Maximum visible composer rows, 1–16.",
                "输入框最大可见行数，1～16。",
            ),
            "ui.show_todos" => (
                "Show the floating todo panel outside focus mode.",
                "在非专注模式下显示悬浮待办。",
            ),
            "ui.fold_tools" => (
                "Collapse tool groups by default. Space toggles a row in /chat.",
                "默认折叠工具组。在 /chat 中按空格切换。",
            ),
            "ui.mouse" => (
                "Capture mouse clicks and wheel events. Disable for native selection.",
                "捕获点击和滚轮。关闭后可使用终端原生选择。",
            ),
            "ui.clipboard" => (
                "system uses local utilities. terminal requests OSC 52 after confirmation.",
                "system 使用本机工具，terminal 在确认后发送 OSC 52 请求。",
            ),
            "ui.colors" => (
                "JSON colors, e.g. {\"accent\":\"#60D9C4\"}. Reset for preset colors.",
                "JSON 颜色，例如 {\"accent\":\"#60D9C4\"}。重置恢复预设配色。",
            ),
            "ui.shortcuts" => (
                "JSON action bindings, e.g. {\"chat\":\"F11\"}. /keys shows current bindings.",
                "JSON 快捷键，例如 {\"chat\":\"F11\"}。/keys 查看当前绑定。",
            ),
            "ui.language" => ("Interface language.", "界面语言。"),
            "policy.require_confirmation_tools" => (
                "Tools requiring approval, e.g. [\"bash\",\"write\",\"edit\"].",
                "需要确认的工具，如 [\"bash\",\"write\",\"edit\"]。",
            ),
            "policy.allowed_paths" => (
                "Additional directories available to tools.",
                "工具可读写的额外目录。",
            ),
            "policy.auto_approve_readonly" => (
                "Skip prompts for recognized read-only commands.",
                "自动通过识别为只读的命令。",
            ),
            "policy.trusted_commands" => (
                "Trusted command prefixes may skip approval.",
                "信任的命令前缀可以跳过常规确认。",
            ),
            "policy.max_tool_output_bytes" => {
                ("Maximum tool output in bytes.", "工具输出字节数上限。")
            }
            "policy.bash_timeout_secs" => {
                ("Default shell timeout in seconds.", "命令默认超时秒数。")
            }
            "policy.compression_enabled" => ("Compress tool output.", "压缩工具输出。"),
            "policy.verbosity_steer" => ("Request shorter responses.", "提示模型简洁作答。"),
            "policy.auto_continue" => (
                "Continue open tasks automatically. May use more model calls.",
                "自动接力未完成的待办，可能产生额外模型请求。",
            ),
            "policy.auto_continue_max_turns" => (
                "Turn budget shared across automatic continuations.",
                "自动接力共用的轮次预算。",
            ),
            "policy.max_task_tokens" => {
                ("Total token budget per task.", "每个任务的 Token 总预算。")
            }
            "policy.repeated_tool_limit" => (
                "Repetition limit for identical tool calls.",
                "相同工具调用的重复次数上限。",
            ),
            "policy.no_progress_limit" => ("Limit for turns without progress.", "无进展轮次上限。"),
            "policy.auto_verify" => (
                "Check changed files when work finishes.",
                "任务完成时自动验证变更。",
            ),
            "policy.verify_full_workspace" => {
                ("Run checks across the whole workspace.", "验证整个工作区。")
            }
            "policy.verify_repair_attempts" => (
                "Extra repair requests after failed checks. Zero disables them.",
                "检查失败后额外调用模型修复的次数，0 关闭。",
            ),
            "policy.verify_repair_turns" => (
                "Total repair turn budget. Zero uses the remaining task budget.",
                "修复共用的总轮次，0 使用任务剩余预算。",
            ),
            "compaction.enabled" => (
                "Compact older conversation history.",
                "压缩较早的对话记录。",
            ),
            "compaction.max_estimated_tokens" => (
                "Estimated token threshold for compaction.",
                "触发压缩的估算 Token 阈值。",
            ),
            "compaction.keep_recent_turns" => {
                ("Recent turns kept intact.", "原样保留的最近对话轮次。")
            }
            "llm_compaction" => (
                "Use a model request to summarize older turns.",
                "调用模型生成历史摘要。",
            ),
            "retry.max_retries" => (
                "Retry count after transient errors.",
                "临时错误后的重试次数。",
            ),
            "retry.base_delay_ms" => (
                "Initial retry delay in milliseconds.",
                "首次重试等待毫秒数。",
            ),
            "retry.max_delay_ms" => (
                "Maximum retry delay in milliseconds.",
                "重试等待毫秒数上限。",
            ),
            "usage.enabled" => (
                "Record local usage metadata. BAIJI_USAGE=off overrides this switch.",
                "记录本地用量元数据。BAIJI_USAGE=off 优先。",
            ),
            "usage.currency" => (
                "Three uppercase letters, e.g. CNY. No conversion.",
                "三位大写货币代码，如 CNY。不换汇。",
            ),
            "usage.prices" => (
                "JSON array of vendor, model, input, output and optional cache_read, cache_write rates per million tokens.",
                "JSON 数组，每项填写 vendor、model、input、output，可选 cache_read、cache_write。按每百万 Token 计价。",
            ),
            "usage.budget_scope" => (
                "Apply budgets per project or across all projects.",
                "对单个项目或全部项目合计设置预算。",
            ),
            "usage.warn_percent" => (
                "Warn at this percentage (1–100). Alerts do not stop tasks.",
                "预警百分比（1～100）。预算提醒不会中断任务。",
            ),
            "usage.daily_tokens" => (
                "Daily token budget, 0 disables. Dates use UTC.",
                "每日 Token 预算，0 关闭，按 UTC 统计。",
            ),
            "usage.monthly_tokens" => (
                "Monthly token budget, 0 disables.",
                "每月 Token 预算，0 关闭。",
            ),
            "usage.daily_cost" => (
                "Daily estimated cost budget, 0 disables.",
                "每日估算费用预算，0 关闭。",
            ),
            "usage.monthly_cost" => (
                "Monthly estimated cost budget, 0 disables.",
                "每月估算费用预算，0 关闭。",
            ),
            "skills.enabled" => ("Load skills on startup.", "启动时加载技能。"),
            "skills.disabled" => ("Skill names to exclude.", "按名称禁用的技能。"),
            "web.enabled" => (
                "Enable web search and fetch tools.",
                "启用网页搜索和抓取工具。",
            ),
            "web.search_engines" => (
                "Search order, e.g. [\"duckduckgo\",\"searxng\"].",
                "搜索顺序，如 [\"duckduckgo\",\"searxng\"]。",
            ),
            "web.searxng_url" => ("SearXNG server URL.", "SearXNG 服务地址。"),
            "/permissions mcp" => (
                "Inspect project MCP trust and server state.",
                "查看项目 MCP 信任及服务状态。",
            ),
            "/permissions" => (
                "Review grants and permission history.",
                "查看授权和审批记录。",
            ),
            "/verify plan" => (
                "Preview verification commands without running them.",
                "仅预览验证计划。",
            ),
            _ => return "",
        };
        if self == Self::Zh { zh } else { en }
    }
}
