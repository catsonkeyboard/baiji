# 阶段 10 · 命令体系与临时问答

[开发路线](product-roadmap.md) · [产品基础手册](product-foundations.md) · [运行中干预](task-lifecycle.md) · [上下文管理](context-management.md) · [权限与信任管理](permissions-and-trust.md) · [变更与验证](changes-and-verification.md) · [Git 集成](git-integration.md) · [审查与提交](review-and-commit.md) · [CLI 自动化](cli-automation.md)

## 快速选择

| 想做什么 | 在哪里操作 | 会发生什么 |
|---|---|---|
| 查一个命令 | TUI 输入 `/help`，或按 F1 | 打开本地帮助，不调用模型 |
| 只找和任务相关的命令 | TUI 输入 `/help 任务` 或切换到“任务”分类 | 按名称、用途和分类筛选 |
| 想不起来验证参数 | 输入 `/verify ` 后按 Tab | 展开候选，选择后填入输入框 |
| 回答规格中的待定问题 | `/spec check` 后使用 `/spec answer <回答>` | 仅修订已有结构化草稿，仍需审阅和批准。参见[澄清说明](adaptive-execution.md) |
| 查看某个文件的改动 | 输入 `/diff ` 后按 Tab | 从最近有写入的任务中选择路径 |
| 询问当前讨论中的概念 | TUI 输入 `/btw 之前提到的退避策略是什么意思？` | 独立请求问答模型，可参考最近可见对话 |
| 提一个与项目无关的问题 | TUI 输入 `/btw --no-context 什么是幂等性？` | 只发送临时问题与专用提示，不带当前对话 |
| 确认 CLI 命令写法 | 系统终端运行 `baiji --help` 或 `baiji session --help` | 显示用法，不创建聊天会话 |

**注意入口。** `/btw` 是交互终端命令。不要把它作为普通 `baiji -e` 的消息来获得临时问答语义。普通一次性消息会按原流程进入会话。

## 1. 临时问答如何工作

假设主任务正在重构请求重试逻辑。你只想弄清“幂等”对重试的影响，暂时不想改变实现要求。

1. 输入 `/btw 结合刚才的重试方案，为什么要先确认接口是否幂等？`。
2. 临时面板显示问题、参考消息数量和独立流式回答。主任务继续执行，主对话的输出仍会在后台更新。
3. 用 ↑/↓、PgUp/PgDn、Home/End 阅读。按 Esc 或 `q` 关闭。若回答仍在生成，只取消本地临时请求，不取消主任务。Ctrl+C 仍是退出整个应用的快捷键。
4. 如果主任务在此期间需要审批，面板会显示提醒。按 Esc 返回，再检查并单独裁决。面板关闭之前的输入不会直接批准工具。
5. 临时回答不会自动变成新指令。要让主任务采纳结论，请在主输入框明确提交需要采取的动作。

### 请求和存储边界

| 项目 | 实际规则 |
|---|---|
| 上下文来源 | 从界面中最近可见的用户和助手正文取样，可包括正在生成的助手文字。跳过以斜杠开头的用户命令、内部通知和独立工具行 |
| 上下文范围 | 最多 8 条，合计最多 16 KiB。优先保留最近内容，超长的最早一条可只保留尾部，按 UTF-8 字符边界截取 |
| 不随请求附加 | 主任务系统提示、工具定义、结构化调用与结果、独立思考块、图片、文件附件、权限授权 |
| 文件语法 | 临时问题中的 `@路径` 当作文本，不触发文件读取。若原对话正文已经引用文件内容，该段文字仍可能进入最近上下文 |
| 问题与回答 | 问题正文最多 8 KiB。请求的最大输出取当前模型配置和 1,024 Token 中较小值，面板另设 64 KiB 文本上限 |
| 时间与错误 | 最长等待 90 秒。超时或请求失败会显示提示，不展示供应商返回的原始错误体。超出输出上限时提示截断 |
| 任务隔离 | 不进入 Agent 工具循环、审批、自动接力、自动修复或主任务的引导队列。无权执行模型返回的工具调用 |
| 本地留存 | 不把临时问题或回答写入主会话 JSONL、提示词召回历史或后续模型上下文。关闭后不能从会话中找回 |

每次提问都可能产生一次额外模型请求。默认使用当前模型，配置 [chat 路由](model-routing.md) 后遵循该规则。服务端可能计费、限流或按其自身规则留存数据。临时请求不计入主任务的 Token 预算。即使本地取消，先前已提交的内容仍可能到达服务端。不要用它传输未经许可的敏感信息。

`--no-context` 必须放在问题前。若输入类似 `/btw --no-contxt 问题`，程序会提示用法并保留草稿，不会带上下文重试。使用该标记后问题本身仍会发给模型。关闭第一条临时回答后再次使用 `/btw`，不会自动带上之前的临时问答。

## 2. 命令帮助与搜索

通过 `/help`、单独输入 `/` 后按 Enter，或直接按 F1 打开帮助。已有未提交文字时可按 F1，关闭后继续编辑。使用 `/help verify` 可以带着关键词进入。

| 按键 | 动作 |
|---|---|
| 输入文字、粘贴关键词 | 按名称、中文说明、英文说明、分类或参数筛选。多个词需同时命中 |
| ← / → | 切换分类，自动跳过没有已注册命令的分类 |
| ↑ / ↓、PgUp / PgDn | 按行、按页选择 |
| Home / End | 定位首项、末项 |
| Ctrl+U | 清除搜索框中光标之前的内容 |
| Enter 或 Tab | 只填入所选命令或参数。请核对后另按 Enter 提交 |
| Esc 或 F1 | 放弃选择并关闭，不修改原草稿 |

| 分类 | 常用命令 |
|---|---|
| 任务 | `/plan`、`/spec`、`/goal`、`/pause`、`/continue`、`/stop`、`/progress`、`/todo`、`/todos` |
| 会话 | [`/chat`、`/prompts`、`/copy`](tui-personalization.md)、[`/projects`](projects.md)、[`/memory`](project-memory.md)、`/new`、`/resume`、`/session`、`/fork`、`/compact`、`/context` |
| 文件 | [`/index`](code-index.md)、[`/lsp`](lsp.md)、`/changes`、`/diff`、`/undo`、`/redo`、`/checkpoint`、`/restore`、`/verify` |
| 模型 | [`/ui`、`/keys`](tui-personalization.md)、[`/route`](model-routing.md)、[`/image`](image-input.md)、[`/settings`](settings-center.md)、[`/models`](model-profiles.md)、`/config`、`/model`、`/thinking`、[`/usage`](usage.md) |
| 工具 | [`/skills`](skills-and-extensions.md)、`/experts`、[`/subagents`](subagents.md)、`/tasks`、`/kill`、`/permissions` |
| Git | `/git`、`/branch`、`/history`、`/blame`、`/review`、`/commit` |
| 通用 | `/btw`、`/help`、`/status`、`/quit` |
| 模板、外部代理 | 根据当前项目的模板和已注册的外部代理显示。内置命令优先于同名模板 |

搜索只查本地命令目录，不会执行搜索结果。通过 F1 选中命令时，普通草稿会保留为参数。已有斜杠命令会替换命令名并保留后面的文字。正在等待批准的计划不会因打开帮助或临时问答被批准或失效。

## 3. 参数补全与拼写纠正

输入命令和空格后按 Tab。唯一候选直接填入，多个候选打开可搜索列表。光标位于参数中间时，普通参数补全保留后续文字。包含空格的整段路径或检查点名应在末尾补全。

| 示例 | 候选来源或结果 |
|---|---|
| `/ver` + Tab | 命令名补全为 `/verify ` |
| `/verify pl` + Tab | `/verify plan ` |
| `/plan `、`/spec `、`/thinking `、`/experts `、`/goal ` | 对应开关、批准、查看、思考等级等参数 |
| `/todo ` | `add`、`edit`、`split`、`next`、`done`、`remove` |
| `/todo split ` | 可拆分的顶层任务编号。多个子步骤用竖线分隔 |
| `/todo next ` | 当前任务范围内尚未完成的待办编号 |
| `/index imp` + Tab | `/index impact ` |
| `/todo done ` | 当前尚未完成的待办编号，附状态和内容 |
| `/todo edit `、`/todo remove ` | 当前待办编号 |
| `/checkpoint `、`/restore ` | 列表操作或已有检查点名称 |
| `/diff `、`/undo ` | 最近编辑任务的路径。`/undo` 还提供 `all`，同名文件以 `./all` 区分 |
| `/context ` | 固定、取消固定、排除或解除排除。继续输入 `unpin ` 或 `include ` 后按 Tab 可选择已有规则 |
| `/undo op `、`/undo hunk `、`/undo task ` | 可选择操作号、块号或任务号。使用 `/checkpoint drop ` 可选择要移除的检查点 |
| `/git `、`/branch `、`/history ` | 补全子命令。可补全已加载的本地分支、变更路径和近期提交号。使用 `@git:` 后按 Tab 补全补丁来源 |
| `/review `、`/commit ` | 补全审查来源、已加载的提交号、按功能拆分和中英文选项 |
| `/image ` | 补全文件、剪贴板、截图、本次视觉模型、移除和清空操作。F4 管理图片 |
| `/lsp ` | 补全状态、启停、重启和语义查询。查询结果可按 Enter 跳转源码，F5 刷新 |
| `/index ` | 补全建库、状态、搜索、跨文件关联、流程和任务选码。普通任务草稿按 F6 推荐代码 |
| `/memory ` | 补全管理操作。`add`、`list` 可补全分类，`edit`、`pin`、`private`、`delete` 可补全短编号 |
| `/route ` | 补全 `auto`、`chat`、`coding`、`architecture`。不带参数时查看当前目标、冷却和请求额度 |
| `/models `、`/models use `、`/models show ` | 补全新增、查看、切换操作以及已有配置名称。选中配置后仍需确认才能切换 |
| `/settings `、`/settings project ` | 补全范围、分组或字段，例如 `/settings project ui.language`。值在面板内编辑 |
| `/ui ` | 补全界面配置字段。`/keys` 查看实际绑定，F10 默认打开外观与输入设置 |
| `/usage ` | 补全会话、项目、模型、供应商、日期和来源等维度及预算和周期。F9 打开统计面板 |
| `/projects ` | 补全打开、新建、固定、额外目录和最近记录管理。F8 打开项目列表，按 `/` 筛选路径 |
| `/subagents ` | 补全操作，`show`、`cancel`、`retry` 可选任务编号，`model` 可选角色名。运行中按 F7 查看并发任务 |
| `/skills ` | 补全启停、重载、历史、插件、MCP 和诊断。`show`、`enable`、`disable`、`history` 可选技能名，`mcp` 可选服务名 |
| `/permissions ` | 补全查询、撤销、MCP 信任和启停选项。输入 `revoke ` 可选授权编号，`enable ` 或 `disable ` 可选已发现的服务 |
| `/kill ` | 仍运行中的后台作业 ID，不自动停止作业 |
| `/btw --no` | `--no-context` |
| `/help 验证` + Tab | 打开带筛选条件的帮助 |

如误输入 `/verfy plan`，会提示相近的 `/verify` 并保留原输入。未知命令不会被当作普通问题发给模型。对 `/verify`、`/todo` 和 `/experts` 的选项会提示可用写法。自由文本目标仍按原文处理。例如提交 `/plan <目标>` 时，程序不会根据相似度推断你本来想批准计划。

## 4. 命令行参数校验

使用 `-C <目录>` 或 `--cwd <目录>` 选择主目录，子命令前也可指定。`--add-dir <目录>` 仅对 TUI 和一次性任务有效。`baiji projects list --json` 离线查看最近项目。详见[多项目管理](projects.md)。

在加载用户配置、创建会话、启动项目工具或请求模型之前检查输入。未知参数、错误子命令、缺失必需参数、重复选项及冲突模式返回退出码 1。普通模式在 stderr 显示诊断。识别为结构化一次性请求时，stdout 返回 `invalid_arguments` 结果。相近项只用作建议。帮助、版本等合法只读操作仍返回 0。

| 输入 | 预期行为 |
|---|---|
| `baiji --sesions` | 建议 `--sessions`，不进入 TUI |
| `baiji session sumary ID` | 建议 `summary`，不修改会话 |
| `baiji -e "检查" --plna` | 提示拼写错误，防止原本想只读的命令直接执行 |
| `baiji --continue --session ID` | 拒绝同时指定两种恢复来源 |
| `baiji --sessions --search` | 提示缺少搜索关键词 |
| `baiji -e "问题" --yes -y` | 拒绝同一选项的重复别名 |
| `baiji --doctor --json` | 离线诊断，允许 JSON 输出。诊断结果仍决定最终退出码 |
| `baiji -e "--help"` | 把 `--help` 作为消息正文，可能请求模型 |
| `baiji init --help`、`baiji serve --help`、`baiji session --help` | 显示用法，不启动相应流程 |

`--search`、`--favorites`、`--archived` 只能搭配会话列表。`--json` 支持诊断、会话列表、会话摘要、索引、技能清单、语言服务器和一次性执行。`--stream-json`、`--output`、`--model` 需要 `-e`，两种 JSON 输出模式互斥。`--yes`、`--refs`、`--preview-refs`、`--continue-until-done`、`--verify` 都要求一次性执行消息。`--plan` 不能与自动接力或自动验证组合。单次参数按位置解析，紧跟 `-e` 的一个参数会作为消息读取，即使它看起来像一个命令行选项。

## 5. 回归检查

| 场景 | 判据 |
|---|---|
| 主模型仍在生成时使用临时问答 | 临时面板可接收回答。退出面板后主任务仍能正常完成 |
| 取消临时问题 | 主任务取消令牌、引导队列和工作流状态不变 |
| 同一个问题分别带和不带上下文 | 前者可参考最近正文，后者的用户消息只有当前问题 |
| 模型返回推理或工具参数 | 不把独立推理块或参数显示为回答，不执行工具 |
| 上下文在多字节字符边界截断 | 保留合法文本，不拼入更早消息的零碎字节 |
| 主任务在搜索期间发起审批 | 帮助显示提醒。搜索输入不会批准工具 |
| 错误参数与拼写 | 不创建配置、日志、会话，不触发 MCP 或模型 |
| 暂存草稿和组合补全 | 取消保留原文，选择只改变输入框，操作需另行提交 |

[CLI 解析与单测](../src/cli.rs) · [临时请求](../crates/baiji-app/src/side_question.rs) · [TUI 问答面板](../crates/baiji-tui/src/app/btw.rs) · [命令目录与补全](../crates/baiji-tui/src/app/commands.rs) · [交互回归](../crates/baiji-tui/src/app/command_tests.rs) · [离线 CLI 回归](../tests/preflight.rs) · [智谱实测入口](../tests/live_glm.rs)
