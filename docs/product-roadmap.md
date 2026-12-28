# Baiji 产品功能开发路线

本路线按功能依赖和日常使用场景分阶段执行。阶段编号不对应版本号。完成一个阶段后可以直接进入下一阶段，无需打包、打标签、提交或发布。提交、推送和发布分别按明确授权执行。

**当前进度**　已完成阶段 01～22 的基础实现。下一阶段为 23「LSP 集成」。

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
- 用 `/todo add|edit|done|remove` 干预待办，支持用户中途调整目标。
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

### 23　LSP 集成

管理语言服务器生命周期，支持定义跳转、引用、类型、文档及编译诊断。编辑后复查诊断并用于修复。优先覆盖 Rust、Java、TypeScript 和 Python。

## 24～29　扩展能力与用户体验

### 24　Skills 与扩展管理

`/skills` 展示已安装技能、启停、重载和调用记录，整合插件状态、MCP 工具浏览及扩展故障诊断。

### 25　子代理管理增强

展示实时进度、独立输出、耗时及 Token。支持独立模型、单独取消、并行任务管理、失败重试和结果汇总。

### 26　多项目管理

维护最近项目并快速切换工作目录，隔离各项目的配置、会话、权限与记忆，支持多工作目录。

### 27　使用量与成本统计

增强 `/usage`，按会话、项目、模型、供应商及日期汇总 Token、工具调用、压缩节省量和估算费用，增加预算和预警。

### 28　TUI 交互与个性化

自定义主题、快捷键和布局，支持消息与工具调用折叠、历史搜索、代码块复制、长输出查看和鼠标操作，保持中英文界面一致。

### 29　桌面端集成增强

与 Pet 客户端协同完善文件审批、任务进度和验证结果同步、暂停恢复、多会话与模型切换、断线恢复和协议兼容测试。

## 每阶段的执行与验收

1. 核对当前代码、上阶段停点和可复用能力，保留已有改动。
2. 明确功能边界、兼容策略和验收场景，按现有 crate 依赖方向实现。
3. 补充正常、异常、取消、权限及旧数据回归测试。
4. 使用隔离项目做真实场景验证，需要真实模型时使用已授权的智谱接口。
5. 执行格式、Clippy、构建和工作区测试，分别记录模拟验证、真实联调与未验证项。
6. 更新文档和阶段进度。后续“继续下一阶段”按编号推进，除非用户重新指定优先级。
