# 桌面端集成与恢复

Baiji 与 Pet 使用一条本地标准输入输出连接。Pet 保管自己的会话和审批卡，Baiji 在项目会话日志中记录任务、待办和验证摘要。两边都要使用支持桌面协议 2 的构建，才能显示新增控件。协议号只用于协商能力，与产品版本和发布节奏无关。

## 在 Pet 中使用

1. 在会话面板选择 Baiji，或打开一个已有的 Baiji 会话。Pi 等其他 Agent 继续使用各自原来的流程。普通会话的控制条在输入框上方。
2. 可在「本次模型」里选全局默认模型、当前配置的收藏模型，或输入当前供应商的文本模型 ID。留空走通常的项目配置和路由。发送或继续任务后清空选择。切换会话也会清空选择。此操作不保存配置，不切换密钥或网关。图片仍走 `vision_model`。
3. 运行时查看模型、轮次和待办完成数。另一会话可以独立运行。Pet 打开面板时从 Host 快照恢复活动状态和待审批卡，空闲时从 Baiji 读取保存的进度。「刷新」只读检查点。
4. `write` 或 `edit` 需要审批时，核对类型、字节数、替换次数和目标路径。审批卡只显示变更元数据。文件前后正文仍留在执行端。普通工具沿用既有授权策略。高风险命令和需审批的验证命令只允许单次决定。
5. 已完成的任务存在可追踪文件变更且 `policy.auto_verify` 开启时，自动执行一轮验证。也可在已有会话点「验证」。验证只复用已有检查流程，桌面端不会自行生成修复请求。检查被拒绝或失败会在 Pet 显示错误，无适用检查会标为未验证。检查命令需审批时可以在卡片内查看全文。
6. 暂停后等待「已暂停」，再点「继续任务」。这会在同一会话中开启一次新运行。暂停验证后用「重新验证」，重新计算检查计划并重新审批。正在编辑的输入草稿在这些操作中保留。

### 中断时怎么处理

| 现象 | 处理 |
|---|---|
| 刚开始准备，暂时不能暂停 | 等到有运行进度再点暂停，或直接取消 |
| 主动取消 | 本轮结束，已执行的外部操作不会回滚。已保存为取消的任务不能通过「继续任务」重新执行 |
| Baiji 进程退出 | Pet 结束旧运行、关闭失效审批卡。重新连接后刷新原会话，确认已完成的操作，再决定是否继续 |
| Pet Host 退出 | 使用面板重连入口，回到原会话检查 Baiji 的持久状态。避免同时提交恢复草稿和继续任务 |
| 找不到原会话或目录不匹配 | 核对原项目和会话 ID。恢复与验证不会降级成一次新的普通提问 |
| 任务阻塞或规格等待审批 | 根据阻塞原因在原项目处理。规格审阅、确认和修订仍使用 TUI |

`run/start` 的响应交付之前，Pet 可能尚未拿到会话引用。此时不能保证自动找回，可在原目录用 `baiji --sessions` 核对。临时图片、审批决定、文件快照和工具进程不会随检查点恢复。重新检查时可能需要手动提供附件。新版 Pet 将 Baiji 会话引用和规范化工作目录一起保存。原目录与当前 Host 不同时，需勾选「本次使用原目录」才能继续、验证或在原会话发送。旧记录缺少目录时按原先的默认目录查询，无法推断原项目。独立 CLI 会话不会自动导入 Pet。团队工作区和定时工作流沿用自己的运行控制。

## 行协议

编码沿用 [README 的基础协议](../README.md#desktop-pet-integration-baiji-serve)。每个 JSON 对象独占一行。以下仅为请求示例，实际发送时使用存在的绝对目录、真实会话 ID 和新运行 ID。

```json
{"id":1,"method":"status","params":{"protocolVersion":2}}
{"id":2,"method":"session/list","params":{"cwd":"/work/demo"}}
{"id":3,"method":"run/start","params":{"protocolVersion":2,"cwd":"/work/demo","runId":"r1","prompt":"检查当前改动","model":"my-model"}}
```

未声明协议号的 `status` 和 `run/start` 保留原接口。支持协议 2 的 `status` 返回 `protocolVersion`、`capabilities` 和 `favoriteModels`。收藏只取当前全局配置的前 64 项。Pet 按连接协商能力，缺少必需能力时保留基础对话，不发送控制命令。运行请求中不支持的协议号返回 `-32602`。

| 方法 | 参数和结果 |
|---|---|
| `session/list` | `cwd`。返回本项目未归档会话的 `sessionId`、`createdAt` 和当前进程的 `busy`。不列出无项目归属的旧日志 |
| `session/get` | `cwd, sessionId`。返回 `sessionId, busy, task`。忙时或没有进度时 `task` 为空。跨项目或不可用的记录返回 `-32004` |
| `run/start` | 基础参数加 `protocolVersion: 2`。可传一次性 `model`，与图片互斥 |
| `run/pause` | `runId`。`accepted` 仅表示已收到暂停请求。以最后的 `paused` 为检查点已保存的依据。准备中、已结束、已取消或旧协议运行返回 `false` |
| `run/resume` | `protocolVersion: 2, cwd, sessionId, runId`，可带 `model` 和 `extraRoots`。只继续允许恢复的任务。禁止传入 `prompt` 或 `images` |
| `run/verify` | 同样要求协议号、目录、会话 ID 和新运行 ID。禁止传入提问、图片或模型。使用原项目设置重新检查，不调用模型生成答案 |

```json
{"id":4,"method":"run/pause","params":{"runId":"r1"}}
{"id":5,"method":"session/get","params":{"cwd":"/work/demo","sessionId":"s1"}}
{"id":6,"method":"run/resume","params":{"protocolVersion":2,"cwd":"/work/demo","sessionId":"s1","runId":"r2"}}
```

等待上一次运行结束后再查询或继续。恢复时 Baiji 生成固定的继续指令，要求先检查上次操作的实际效果。相同会话不能并发执行。重复运行 ID 和错误参数返回 `-32602`，忙碌、准备失败或没有可继续任务返回 `-32000`。`run/start` 的普通续聊保留原来的缺失会话回退策略。

### 新增事件与边界

- `progress` 包含 `model`、`task`、[`effort`](coding-core.md) 和 [`modelTiming`](model-reliability.md)。后者报告主模型等待时间、流式阶段、工具批次和超时。任务快照的 `openQuestions` 表示待确认问题数量。分阶段规格的 `task.delivery` 另含 `current`、`ready`、`completed`、`total`、`reviewedFiles` 和 `plannedFiles`。任务快照包含 `status, turns, tokens, estimated, done, total, nextId, nextParentId, blocker, canResume, restartChecks, verification, quality, nextAction, unresolvedEdits`。协议 2 遇到尚未修正的文件操作失败时，发出 `failed` 终结事件。核对 `unresolvedEdits` 和 `nextAction` 后按[任务恢复指引](engineering-execution.md)处理。协议 1 保留原有行为。客户端不根据助手文字判断是否能恢复。
- `verification` 先报告 `checking`，结束后报告 `status, passed, planned, behaviorPassed, behaviorPlanned, casesPassed, casesPlanned, files, lines, failure, durationMs`。命令正文只在需要确认时发到审批卡，执行输出不进入这些事件。
- `paused` 为新增终态，`restartChecks` 指示下一步是否要重新验证。普通的 `completed` 表示回答结束，检查结果由验证事件单独给出。Pet 将验证失败和受阻映射为错误。暂停会结束当前 Pet 队列项，检查点属于原 Baiji 会话。
- `approval/request` 仍使用独立请求 ID。协议 2 的关联文件修改还会提供 `editGroup`，包含从 1 开始的 `index` 与总数 `total`，摘要中同步显示进度。审批完成后才会开始写入，详情见[跨文件编辑](intelligent-coding.md#同一轮多文件编辑)。验证没有模型工具调用，直接请求审批。已有的工具授权不能代替验证命令的单次人工审批。取消或断开后旧回复失效。
- 详细状态来自本地日志。持久化冲突、损坏或执行失败不会转成成功暂停。协议不会传输会话问答全文作为进度，正常的对话流、工具摘要和审批请求仍包含面向用户的内容。

## 复测

[整体产品验收](product-acceptance.md)还覆盖从指定项目启动、暂停、重启真实 Pet Host 后从独立 SQLite 库恢复原目录，以及从 CLI 读取桌面验证记录。

在 Baiji 仓库执行。跨项目检查需要已装好依赖的 Pet 源码、Bun 和 Python 3。脚本使用临时 HOME、内存数据库、合成项目和回环模型接口，启动并结束测试专用的 `baiji serve`。断线用例会终止自己的测试子进程。

```bash
cargo test --offline --locked -p baiji --bin baiji serve::
cargo build --release --offline --locked -p baiji
python3 -B scripts/verify_desktop.py --pet ../pet
```

另有真实模型测试，只在已配置智谱 Coding 接口并允许在线请求时运行。

```bash
BAIJI_LIVE_GLM=1 cargo test --release --offline --locked -p baiji --test live_glm -- --ignored desktop_stream_and_durable_snapshot_agree
```

实现见[协议解析](../src/serve/wire.rs)、[桌面事件与会话查询](../src/serve/desktop.rs)、[运行登记](../crates/baiji-app/src/registry.rs)和[跨项目验收脚本](../scripts/verify_pet.ts)。
