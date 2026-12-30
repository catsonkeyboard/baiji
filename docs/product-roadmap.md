# Baiji 产品功能开发路线

本路线按功能依赖和日常使用场景分阶段执行。阶段编号不对应版本号。完成一个阶段后可以直接进入下一阶段，无需打包、打标签、提交或发布。提交、推送和发布分别按明确授权执行。

**当前进度**　已完成阶段 01～29 的基础实现。[整体产品验收记录](product-acceptance.md)汇总了跨入口复测、已修复问题和待验收边界。后续已完成[真实项目连续使用与性能专项](daily-use.md)、[产品精细化验收](product-polish.md)、[智能编码增强](intelligent-coding.md)、[工程依赖分析与自主任务执行](engineering-execution.md)、[大型项目智能编码与多代理协作](large-project-collaboration.md)、[智能编码质量评测与可靠性](coding-quality.md)、[真实工程任务评测与自主编码](field-evaluation.md)、[自主软件工程与规格验收](autonomous-delivery.md)、[跨模块分阶段交付](staged-delivery.md)、[复杂工程任务与自主编码效率](coding-efficiency.md)、[复杂任务自主决策与持续纠错](adaptive-execution.md)、[真实模型可靠性与执行效率](model-reliability.md)、[智能编码与跨模块实战](coding-core.md)、[ChatGPT 订阅与端到端交付](chatgpt-subscription.md)和[订阅效率与长任务执行](chatgpt-subscription.md#6-订阅效率与长任务执行)。完整 Pet.app 窗口与 Linux 运行时仍待验证。

**阅读方式**　已完成表示该阶段的基础范围已实现。后续增强仍按下列顺序推进。命令和交互示例在对应阶段完成前属于设计目标，现有功能以 [使用说明](../README.md) 为准。

## 01～07　已完成的产品基础

[阅读七阶段完整手册](product-foundations.md) · [完整操作示例](product-foundations.md#完整操作示例) · [数据与权限速查](product-foundations.md#数据与权限速查)

下表的主题链接可直接打开各阶段的操作步骤、异常处理和实现入口。手册收录了 50 个验收场景，附有[验收记录模板](product-foundations.md#记录一次验收)。

| 阶段 | 主题 | 成果 |
|---|---|---|
| 01 | [基础功能修复](product-foundations.md#01-计划与任务清单) | 保留 Plan 和 Spec 参数大小写，结构化计划需明确批准，Spec 任务与已有 Todo 合并 |
| 02 | [文件编辑审批](product-foundations.md#02-文件编辑审批) | 以磁盘原文和实际写入结果生成差异，区分新增、覆盖、编辑，检测审批期间的冲突 |
| 03 | [首次启动向导](product-foundations.md#03-首次启动与配置) | 配置语言、供应商、端点、密钥与模型，支持连接检查、掩码和取消 |
| 04 | [会话管理](product-foundations.md#04-会话管理) | 自动标题、重命名、搜索、收藏、置顶、归档、摘要、导出和按项目恢复 |
| 05 | [上下文引用](product-foundations.md#05-上下文引用) | 文件和目录引用、路径补全、快照预览、大小与权限限制 |
| 06 | [代码变更管理](product-foundations.md#06-代码变更与撤销) | 按任务或文件审查差异，单次或批量撤销，会话内检查点与冲突保护 |
| 07 | [任务自动验证](product-foundations.md#07-任务完成验证) | 识别项目与修改范围，授权后执行检查，输出报告并按用户设置限次修复 |

## 08～12　任务可靠性与用户控制

### 08　长程任务持久化与恢复（已实现）

[使用说明](../README.md#recover-an-unfinished-task) · [持久化实现](../crates/baiji-harness/src/recovery.rs) · [验收用例](../scripts/stability.py)

- 保存 Goal、Spec 草稿或实施阶段、Spec 关联的 Todo ID 和 Experts 模式。
- 保存任务进度、阻塞原因、最近一次验证结论，区分正常完成、等待处理和意外中断。
- 重新打开或切换会话时先展示恢复摘要。用户明确输入 `/continue` 后才能继续未完成的任务。恢复不继承审批授权，也不重放上次工具调用。
- 保持旧 JSONL 可读，隔离项目和分支。验证进程重启、异常中断、损坏尾行、并发写入及旧会话兼容。
- 例如，重启后看到“重构用户权限模块 · 已完成 4/7 · 上次执行中断 · 尚未验证”，检查未完成项后再决定是否继续。

### 09　任务生命周期与执行干预（已实现）

[操作与验收手册](task-lifecycle.md) · [任务状态处理](../crates/baiji-harness/src/task.rs) · [预算与重复检查](../crates/baiji-agent/src/runtime/budget.rs)

- 统一等待、运行、暂停、阻塞、验证、完成、失败、取消和中断状态，补齐 `/pause`、`/continue`、`/stop`、`/progress`。
- 用 `/todo add|edit|next|done|remove` 干预待办，支持用户中途调整目标。
- 限制轮次与 Token 预算，检测重复工具调用和连续无进展，说明失败原因并停止无效接力。

### 10　命令体系与临时问答（已实现）

[命令操作与验收手册](commands-and-btw.md) · [CLI 参数校验](../src/cli.rs) · [临时问答](../crates/baiji-app/src/side_question.rs) · [帮助和补全](../crates/baiji-tui/src/app/commands.rs)

- 实现 `/btw`。可参考当前上下文，问答不写入主会话，不干扰正在执行的任务。
- 检测未知 CLI 参数和冲突组合，提供相近命令建议。完善斜杠命令分类、搜索、参数补全和交互式 `/help`。

### 11　上下文管理增强（已实现）

[上下文管理与验收手册](context-management.md) · [行范围与快照](../crates/baiji-app/src/references.rs) · [会话内规则](../crates/baiji-app/src/references/selection.rs) · [用量统计](../crates/baiji-harness/src/context.rs)

- 支持 `@src/main.rs#L10-100`、文件名模糊搜索、跨目录定位、最近文件和多选。
- 支持逐项移除、固定引用和排除文件或目录。用 `/context` 查看系统提示、历史、工具结果、附件和项目指令的 Token 构成、可用空间与压缩情况。

### 12　权限与信任管理（已实现）

[操作与验收手册](permissions-and-trust.md) · [授权门控](../crates/baiji-agent/src/confirmation.rs) · [范围与撤销](../crates/baiji-agent/src/permissions.rs) · [项目信任](../crates/baiji-app/src/project.rs)

- 用 `/permissions` 管理单次、按任务、目录、工具及命令类型的授权，支持查询、撤销和查看危险操作审批记录。
- 管理项目信任、MCP 服务状态和信任来源。普通授权不能扩大到不可逆操作。

## 13～16　专业编码与工程协作

### 13　变更管理与验证增强（已实现）

[操作与验收手册](changes-and-verification.md) · [选择性撤销](../crates/baiji-tools/src/changes/selective.rs) · [恢复与补偿](../crates/baiji-tools/src/changes/restore.rs) · [模块选择](../crates/baiji-app/src/verification/planner.rs) · [真实工具链验收](../scripts/verify_projects.py)

- 查询任务变更历史，按文件、操作或代码块撤销，支持重做。用户主动开启检查点持久化后提供容量管理、清理和多文件恢复失败补偿。
- 识别多模块及 Monorepo，缩小相关测试范围。增加验证历史与结果对比、失败分类、自定义策略和修复预算。
- 分别使用真实 Rust、Java、Node.js 和 Python 项目验收构建与测试流程。

### 14　原生 Git 集成（已实现）

[操作与验收手册](git-integration.md) · [Git 服务](../crates/baiji-app/src/git/mod.rs) · [分支确认](../crates/baiji-app/src/git/branch.rs) · [终端交互](../crates/baiji-tui/src/app/git.rs)

- `/git`、`/git diff`、`/git staged` 查看仓库、工作区与暂存区。用 `/branch`、`/history`、`/blame` 管理分支和定位修改来源。
- 增加 `@git:diff`、`@git:staged`、`@git:last`。区分用户已有修改、Baiji 写入、已暂存和未跟踪文件。

### 15　代码审查与智能提交（已实现）

[操作与验收手册](review-and-commit.md) · [审查与草稿校验](../crates/baiji-app/src/git/advice.rs) · [本地提交](../crates/baiji-app/src/git/commit.rs) · [终端面板](../crates/baiji-tui/src/app/advice.rs)

- `/review`、`/review staged`、`/review <commit>` 定位缺陷、回归风险、安全及性能问题和测试遗漏，给出文件与行号。
- `/commit` 和 `/commit split` 生成中英文 Conventional Commits 信息与按业务功能拆分的建议，保留无关改动。
- 实际提交、分支变更、推送和变基单独授权。

### 16　CLI 自动化与结构化输出（已实现）

[接入手册与示例](cli-automation.md) · [JSON Schema](cli-output.schema.json) · [输出实现](../src/headless/output.rs) · [端到端脚本](../scripts/verify_automation.py)

- 为一次性执行增加 `--json`、`--stream-json`、`--output`、`--model`。
- 输出会话及任务 ID、最终回答、执行状态、文件变更、工具明细、Token、耗时、验证报告和标准错误码。重试后脚本仍能取得唯一可靠的最终结果。

## 17～20　模型与多模态

### 17　配置管理中心（已实现）

[操作与验收手册](settings-center.md) · [分层预览与保存](../crates/baiji-app/src/preferences/mod.rs) · [终端操作](../crates/baiji-tui/src/app/preferences.rs) · [隔离验收](../scripts/verify_settings.py)

- `/settings` 查看全局、项目、合并和当前运行值，标明来源、覆盖关系与重启要求。支持搜索、实时校验、逐项确认和恢复默认值。
- 独立编辑密钥、绑定已有环境变量，沿用项目白名单。保存保留原始引用和未知字段，文件冲突时停止写入。
- 集中管理工具策略、自动验证、技能、Hooks 与网络，连接 MCP 信任管理、验证计划和供应商向导。

### 18　多供应商与多模型管理（已实现）

[使用手册](model-profiles.md) · [配置管理](../crates/baiji-app/src/profiles/mod.rs) · [模型面板](../crates/baiji-tui/src/app/profiles.rs) · [双网关验收](../scripts/verify_models.py)

- `/models` 维护独立供应商配置，支持同一供应商多端点、自定义网关、按配置切换与独立凭证。
- 按模型名称、所属方、能力、已确认的长上下文和收藏筛选。展示上下文窗口、最大输出和能力来源。
- 分别确认模型列表查询与最小推理检测。显示耗时和错误类别，检测不携带会话内容。

### 19　图片与多模态输入（已实现）

[图片输入手册](image-input.md) · [图片读取与模型选择](../crates/baiji-app/src/vision/mod.rs) · [终端操作](../crates/baiji-tui/src/app/images.rs) · [隔离验收](../scripts/verify_images.py)

- TUI 支持图片路径、剪贴板、选区截图、多图预览和逐张移除。图片与文本附件分别确认。
- CLI 使用可重复的 `--image` 参数，可离线预览元数据。带图请求支持临时指定同厂商模型。
- 统一数量和容量限制，检查格式、解码尺寸与工作区边界。会话仅保留用户文字和文件名占位符，图片不会自动进入追问。

### 20　模型路由与故障切换（已实现）

[配置与使用手册](model-routing.md) · [路由实现](../crates/baiji-app/src/routing/mod.rs) · [故障切换](../crates/baiji-app/src/routing/chain.rs) · [隔离验收](../scripts/verify_routing.py)

- 支持问答、编码、架构、视觉、摘要、子代理和审查七类路由。`/route` 查看状态及切换会话类型，`--route` 选择本次任务类型，`/settings routing` 管理全局设置。
- 首次有效响应前发生临时故障时按顺序切换，支持限流冷却、后续请求恢复主模型、请求次数与输出预算。
- 默认禁止跨配置和跨供应商自动转发。项目配置不能开启相关权限。CLI 结果可核对实际目标和各类请求数。

## 21～23　项目理解与智能开发

### 21　项目记忆管理（已实现）

[操作与隐私手册](project-memory.md) · [记忆管理](../crates/baiji-harness/src/memory/manage.rs) · [导入导出](../crates/baiji-harness/src/memory/transfer.rs) · [隔离验收](../scripts/verify_memory.py)

- `/memory` 查看、搜索、分类、增删、编辑和固定项目记忆，可单独设置有效期、续期或标为仅本地。
- 共享记忆按固定状态和更新时间参与系统提示。仅本地和过期条目不注入模型、不通过记忆工具读取、不导出。
- 支持 JSON 和 JSONL 导入导出。逐条解决编号与内容冲突，预览重复合并和过期清理，保存前核对项目与文件版本。

### 22　项目知识库与代码索引（已实现）

[操作与限制](code-index.md) · [增量索引](../crates/baiji-tools/src/knowledge/store.rs) · [跨文件关联](../crates/baiji-tools/src/knowledge/graph.rs) · [隔离验收](../scripts/verify_index.py)

- `/index` 和 `baiji index` 提供离线建库、增量更新、架构概览和符号检索，覆盖 Rust、Java、Python、JavaScript、TypeScript 和 Go。
- 查询导入、调用和类型引用，按静态调用关系生成流程候选。可用 `.baiji/flows.json` 记录业务名称和入口。
- F6 从草稿推荐相关代码，沿用引用预览和确认。CLI 通过 `--auto-refs` 显式选择，可配合 `--preview-refs` 离线核对。

### 23　LSP 集成（已实现）

[操作与权限](lsp.md) · [语言服务器管理](../crates/baiji-tools/src/lsp/mod.rs) · [隔离验收](../scripts/verify_lsp.py) · [真实服务器验收](../scripts/verify_lsp_servers.py)

- `/lsp` 管理 Rust、Java、TypeScript 和 Python 语言服务器。`baiji lsp status` 被动发现，单次查询无需模型凭证。
- 支持定义、引用、类型定义、悬浮文档、签名和文件诊断。选择位置可查看对应源码。实际可用操作取决于服务器和项目配置。
- 本地确认或全局信任后，模型可查询对应语言。写入和编辑成功后复查诊断，供后续修复使用。保留审批、取消和验证流程。

## 24～29　扩展能力与用户体验

### 24　Skills 与扩展管理（已实现）

[操作与隐私手册](skills-and-extensions.md) · [技能状态](../crates/baiji-harness/src/skills/registry.rs) · [扩展清单](../crates/baiji-app/src/skills.rs) · [隔离验收](../scripts/verify_skills.py)

- `/skills` 展示用户和项目技能来源、启停状态、同名覆盖及调用记录。支持临时启停，重载后同步更新系统提示和工具可用性。
- 插件页显示实际注册的工具和钩子。MCP 页浏览服务状态和工具参数。诊断页提示技能文件、信任和服务启动异常。
- `baiji skills list`、`show` 和 `doctor` 支持离线查询与 JSON 输出，浏览过程不会启动外部服务。

### 25　子代理管理增强（已实现）

[操作与限制](subagents.md) · [执行记录](../crates/baiji-agent/src/subagent/runs.rs) · [并发调度](../crates/baiji-agent/src/runtime/scheduler.rs) · [隔离验收](../scripts/verify_subagents.py)

- F7 或 `/subagents` 打开实时任务、角色和汇总面板。查看独立回答、轮次、耗时、模型、工具和 Token。
- 支持会话内角色模型覆盖、并发限额、排队或运行中单独取消。失败重试重新检查权限，保留原会话的调用配对。
- 汇总按批次展示最新结果，用量统计包含此前尝试。结构化 CLI 提供独立的子任务元数据。

### 26　多项目管理（已实现）

[多项目手册](projects.md) · [项目清单与目录校验](../crates/baiji-app/src/projects.rs) · [终端切换](../crates/baiji-tui/src/app/projects.rs) · [隔离验收](../scripts/verify_workspaces.py)

- F8 和 `/projects` 提供最近项目、固定、筛选、打开、新建及移除记录。支持切换失败时保留原项目。
- `-C`、`--cwd` 选择主工作目录。`--add-dir` 和交互式目录授权支持同时访问多个目录，切换项目时清除临时授权。
- 新工作区重新装配配置、工具、审批、记忆与会话。输入历史、模型会话检索和工具输出缓存按项目隔离。

### 27　使用量与成本统计（已实现）

[计量与预算手册](usage.md) · [本地账本](../crates/baiji-app/src/usage/store.rs) · [分组与预算](../crates/baiji-app/src/usage/report.rs) · [隔离验收](../scripts/verify_usage.py)

- F9、`/usage` 和 `baiji usage` 支持按会话、项目、模型、供应商、UTC 日期和来源统计请求、Token、工具调用、压缩节省量及估算费用。
- 主任务、子代理、摘要与临时分析分别计量。按实际服务目标和配置单价记录金额，区分未计价及估算用量。
- `/settings usage` 配置全局价格、日月预算及预警阈值。预警不影响现有任务硬上限，CLI 终结结果提供独立统计。

### 28　TUI 交互与个性化（已实现）

[操作手册](tui-personalization.md) · [配置与快捷键校验](../crates/baiji-app/src/config/interface.rs) · [会话阅读器](../crates/baiji-tui/src/app/reader.rs) · [隔离验收](../scripts/verify_tui.py)

- F10 或 `/ui` 调整主题、自定义颜色、紧凑或专注布局、输入高度、待办显示、快捷键及鼠标捕获。
- F2、F3 和 Ctrl+R 分别浏览会话、搜索消息与工具输出、回填历史输入。支持分组折叠、详情翻页和定位原消息。
- F5 或 `/copy` 预览并确认复制代码块。支持系统剪贴板工具和终端请求，审批按键与面板操作隔离。

### 29　桌面端集成增强（已实现）

[操作与兼容手册](desktop-integration.md) · [桌面协议](../src/serve/desktop.rs) · [跨项目联调](../scripts/verify_desktop.py) · [验收记录](stability.md#桌面端集成复测)

- Pet 按连接协商协议，旧客户端保留原有事件。文件审批展示改动类型、字节数和替换次数，验证审批只授权本次执行。
- 会话面板同步轮次、待办和验证结果。可在不同会话间切换，临时指定文本模型，读取当前配置的收藏项。
- 暂停后保存检查点，断线后重新读取进度。明确区分继续未完成任务、重新验证和主动取消，禁止自动重放原请求。

## 智能编码增强（已实现）

[操作与验收手册](intelligent-coding.md) · [跨文件预检](../crates/baiji-agent/src/runtime/executor/batch.rs) · [隔离复测](../scripts/verify_coding.py)

- 一次登记多个实施步骤和最终验收项，保留原待办编号及进展。
- 关联文件逐项审批，写入前复核整组快照，执行失败后核对已完成部分。
- 自动修复识别重复失败，优先提取长日志中的关键诊断，沿用已有修复预算。
- 索引优先考虑关联测试和调用方，按已选行范围补充上下文，缩减当前请求中重复的大段搜索结果。

## 工程依赖分析与自主任务执行（已实现）

[操作与验收手册](engineering-execution.md) · [变更影响分析](../crates/baiji-tools/src/knowledge/impact.rs) · [任务评估](../crates/baiji-harness/src/recovery.rs) · [隔离回归](../scripts/verify_engineering.py)

- 从当前 Git 改动、文件或声明追溯直接与间接依赖，按文件展示最短路径和候选测试。
- 遇到新的依赖时，模型可重排全部未完成步骤。用户可用 `/todo next <编号>` 指定优先项。
- 按文件保留未修正的修改记录。跨进程继续时核对剩余工作，成功的验证需要有实际通过的检查。
- CLI 和桌面协议分别提供任务评估、推荐操作与未修正文件数，终端提供对应的恢复提示。

## 大型项目智能编码与多代理协作（已实现）

[操作与验收手册](large-project-collaboration.md) · [子任务记录](../crates/baiji-agent/src/subagent/runs.rs) · [共享预算](../crates/baiji-agent/src/runtime/pool.rs) · [隔离验收](../scripts/verify_collaboration.py)

- 选择多个目录独立建库和增量更新，按模块、依赖距离和候选测试推荐调查分组。
- 同轮只读子任务可以声明关注路径，F7 显示分工重叠，主模型收到批次完成情况和核对提示。
- 主代理可按读取时的文件版本发起受保护的修改，在跨文件预检时识别外部改动。
- 自定义验证规则支持按依赖顺序执行下游检查，子代理可配置共享 Token 预算和每项轮次、摘要限制。

## 智能编码质量评测与可靠性（已实现）

[使用与验收手册](coding-quality.md) · [离线评测](../crates/baiji-app/src/evaluation.rs) · [交叉复核](../crates/baiji-agent/src/subagent/review.rs) · [端到端回归](../scripts/verify_quality.py)

- `baiji eval` 比较同一组用例的首次通过、修复后通过、行为检查、耗时、Token 和估算费用。
- 自定义验证可指定 `expect_json`。即使命令成功退出，实际输出与约定不符仍会触发失败处理。
- 多个只读角色按相同 `review_id` 独立复核命题，汇总支持、反对和缺失证据。分歧时提示回查源码和测试。
- 可选的智谱实测在独立合成项目中修改核心实现和调用方，使用固定的边界输入核对结果。

## 真实工程任务评测与自主编码（已实现）

[使用与验收手册](field-evaluation.md) · [工程任务集](../scripts/verify_field.py) · [历史对比](../crates/baiji-app/src/evaluation/history.rs) · [工作区依赖](../crates/baiji-app/src/verification/workspace.rs)

- 通过 `todo split` 拆解过大的任务，保留父项、已有证据和独立验收，明确继续后按剩余子项执行。
- 识别编译器、断言和运行时栈帧中的工作区位置，在修复时提示回查调用方。
- 按 Rust 本地包依赖关系检查间接消费者，支持离线预览受影响的命令。
- 通过 `baiji eval --baseline` 比较多轮报告，识别功能退化、样本变化和可选资源阈值超限。

## 自主软件工程与规格验收（已实现）

[使用与验收手册](autonomous-delivery.md) · [结构检查](../crates/baiji-harness/src/design.rs) · [回环测试](../scripts/verify_delivery.py) · [ChatGPT 订阅实测](../tests/live_chatgpt.rs)

- 结构化设计模式梳理可观察需求、跨模块设计、待办和验收数据，起草阶段只允许修改本次草稿。
- 批准前核对每条需求是否关联任务和用例，命令行按文件摘要确认审批范围。
- 实施、生成回归测试后，项目预设的用例运行程序按顺序接收输入，验证结果可用于后续修复和独立复查。

## 复杂工程自主交付与项目级协作（已实现）

[分阶段交付手册](staged-delivery.md) · [阶段策略](../crates/baiji-harness/src/delivery.rs) · [隔离回归](../scripts/verify_stages.py) · [真实模型用例](../tests/live_chatgpt.rs)

- 规格声明阶段、前置依赖、需求和必改文件，核对依赖图与文件归属后再批准。
- 按依赖顺序推进任务，记录已审查文件的内容指纹，恢复和交付时检查外部改动。
- 在写入前检查新增冲突标记、未实现占位、部分调试和测试问题及语法错误。
- `baiji eval --require-delivery` 要求具备阶段完成、已审查文件、规格用例和额外项目检查证据。

## 复杂工程任务与自主编码效率（已实现）

[操作与验收手册](coding-efficiency.md) · [按行编辑](../crates/baiji-tools/src/tools/edit/lines.rs) · [请求去重](../crates/baiji-agent/src/runtime/read_pages.rs) · [多文件迁移](../tests/live_quality/migration.rs)

- 根据版本和完整行范围替换重复片段，冲突后重新核对文件。审批前的错误提示不返回原文。
- 当前阶段完成后由运行时结束中间轮次，减少越界尝试。最后阶段保留总结和独立验证。
- 合并请求内重复的行区间，记录重复读取、编辑失败类别和上下文节省估算。
- 增加首次实施验收、真实工程副本的三文件功能改造，以及智谱隔离 Rust 和 TypeScript 迁移任务。

## 复杂任务自主决策与持续纠错（基础功能已实现，真实模型澄清稳定性待验收）

[操作与验收手册](adaptive-execution.md) · [规格检查](../crates/baiji-harness/src/design.rs) · [修复策略](../crates/baiji-app/src/verification/repair.rs) · [重复评测](../scripts/repeat_coding.py)

- 对结构化规格的未决问题提供明确反馈，允许回答后仅修改草稿，等待重新审阅。
- 同一次重排可补充前置工作，保留已有任务编号和完成证据。失败时整次回退。
- 根据错误类别、重复位置和检查退化调整排查方向。重复编辑失败时提示缩小读取范围。
- 统计实际变更路径与项目验证规则的匹配情况，支持显式要求全部匹配。
- 离线比较相同用例的多份结果。真实模型隔离任务可重复采样并按已知场景重跑失败项。

智谱隔离双轮采样中，动态重排、Rust 和 TypeScript 迁移均通过。需求澄清最后两次复测通过一次，需继续排查起草阶段的运行时失败。详情见[验收记录](adaptive-execution.md)。

## 真实模型可靠性与执行效率（已实现，持续采样）

[操作和验收手册](model-reliability.md) · [流式计时](../crates/baiji-agent/src/runtime/timing.rs) · [故障注入](../scripts/verify_reliability.py) · [订阅采样](../scripts/repeat_coding.py)

- 区分等待首个有效输出、推理、文本、工具参数及收尾时间。全局可设置空闲与单次响应等待上限。
- 在有效写入之后直接检查完整草稿，不再要求模型额外总结。未完成的结构化草稿支持显式恢复，仍需单独审批。
- 允许单独配置草稿推理强度，明确记录各轮结果。重复读取触发停止保护前先提示一次，保留原有阈值。
- 对仅有心跳、推理过长、半截工具参数和已完成写入后的超时进行隔离回归。

智谱容量澄清场景的默认强度对照中有一次达到 150 秒的阶段上限。单独请求 `low` 后五次通过，起草加修订的耗时中位数为 18.17 秒。默认设置继续继承通用推理强度，详见[实测记录](model-reliability.md)。

## 智能编码与跨模块实战（基础能力已实现，持续实测）

[操作和实测记录](coding-core.md) · [推理选择](../crates/baiji-agent/src/runtime/effort.rs) · [任务选码](../crates/baiji-tools/src/knowledge/task.rs) · [接口迁移](../crates/baiji-tools/src/knowledge/migration.rs)

- 在用户指定的思考上限内，结合任务类型、实际编辑范围和失败信号选择请求档位。
- 从多个业务入口或符号定位实现、调用链和测试，区分同名接口和模块范围。
- 从迁移前报告核对旧调用方是否仍存在并改用新接口，覆盖保留或移除旧入口两种需求。
- 用运费计算和预约窗口任务检验真实模型自行选码、修改及纠错。另在 Rust 工程副本中比较改名前后的实际调用方。

## ChatGPT 订阅与端到端交付（已实现）

[使用与验收手册](chatgpt-subscription.md) · [订阅适配器](../crates/baiji-ai/src/chatgpt.rs) · [隔离测试](../scripts/verify_chatgpt.py) · [真实交付](../tests/live_chatgpt.rs)

- 新配置默认使用 ChatGPT 订阅。首次向导、配置切换、诊断和桌面端状态支持 Codex 登录。
- 复用 Baiji 的工具注册、审批、文件变更和任务恢复流程。只在完整结构化响应确认后执行工具。
- 通过已批准的测试输入检查预设错误实现，记录是否检出缺陷。完整交付依旧需要额外项目验证。
- 实战抽样和综合验收的真实模型入口使用 ChatGPT。旧阶段的其他供应商实测数据只保留为历史记录。

## 每阶段的执行与验收

1. 核对当前代码、上阶段停点和可复用能力，保留已有改动。
2. 明确功能边界、兼容策略和验收场景，按现有 crate 依赖方向实现。
3. 补充正常、异常、取消、权限及旧数据回归测试。
4. 使用隔离项目做真实场景验证，需要真实模型时使用已授权的 ChatGPT 订阅，保留隔离数据和独立检查。
5. 执行格式、Clippy、构建和工作区测试，分别记录模拟验证、真实联调与未验证项。
6. 更新文档和阶段进度。后续“继续下一阶段”按编号推进，除非用户重新指定优先级。

## 订阅效率与长任务执行（已实现，持续实测）

[使用与验收记录](chatgpt-subscription.md#6-订阅效率与长任务执行) · [请求精简](../crates/baiji-agent/src/runtime/request_view.rs) · [阶段约束](../crates/baiji-harness/src/delivery.rs) · [实战评测](../scripts/repeat_coding.py)

- 逐行处理 Codex 事件，用真实活动更新等待状态。保留完整回答和工具批次的校验。
- 精简内置工具说明，按需取回较早的读取结果，保留当前编辑、失败记录和最近的工具批次。
- 根据已批准的输出文件、未完成任务和直接依赖指导下一次调用。阶段结束后收回写入工具。
- 分开记录请求字节数、实际 Token、首个信号、最长等待间隔和独立验收结果。
