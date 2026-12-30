# 工程依赖分析与自主任务执行

[开发路线](product-roadmap.md) · [项目索引](code-index.md) · [跨文件协作](intelligent-coding.md) · [任务生命周期](task-lifecycle.md) · [自动化输出](cli-automation.md)

## 1. 从一项改动找到受影响的调用方

假设要修改 `billing.py` 里的 `price`。`service.py` 的 `quote` 调用它，`api.py` 的 `checkout` 调用 `quote`，测试只调用 `checkout`。只检索 `price` 容易漏掉最后一层测试。先在项目根目录执行以下命令。

```bash
baiji index impact 'billing.py#price'
baiji index impact billing.py --json
baiji index task price --json
```

第一条按声明查询。示例项目中，`service.py` 是直接调用方，`api.py` 和 `tests/test_checkout.py` 是间接调用方。测试路径的 `depth` 为 3。阅读 `impact.affected[].via` 时从使用方开始，依次是 `test_checkout → checkout → quote → price`。每一条边都带起点、终点、关系类型和行号，文件级导入没有具体行号，JSON 使用 0。

第二条按文件查询。它合并同文件内不同声明的依赖，适合检查整个模块改动，范围可能更宽。第三条以任务选码为目的。首选符号匹配度高且明确时，系统会尝试在原有的 8 个引用位置内补入关联测试。用 F6 和 Enter 可以复核实际片段。

### 选择起点

| 操作 | 适用场景 | 结果与边界 |
|---|---|---|
| `baiji index impact --json` | 核对当前 Git 改动 | 使用当前工作区下的暂存、未暂存和未跟踪路径。重命名会考虑新旧路径，按路径去重 |
| `baiji index impact src/lib.rs` | 整个文件变动 | 沿文件间导入、调用和类型引用反查，排除起点文件 |
| `baiji index impact price` | 确定声明名称 | 同名时显示候选并设置 `ambiguous=true`，等待缩小范围 |
| `baiji index impact 'billing.py#price'` | 指定文件中的声明 | 仅跟踪能够关联到该声明的引用 |
| `baiji index impact 'billing.py#L8'` | 进一步区分重名声明 | 使用声明起始行，文件变化后需重新核对行号 |
| `/index impact [目标]` | 在 TUI 查看 | 选中已有索引结果按 `i` 可直接追溯，PgUp 和 PgDn 翻页，Esc 返回 |
| `imports` 工具 | 让模型检查依赖 | `direction=impact`，`target` 必须明确指定项目内文件或声明。模型工具不会自动读取 Git 状态 |

无参数查询需要 Git 仓库。查询按磁盘上当前可见的源码建立关系，无法从已删除文件还原历史依赖。即便路径来自暂存区，也要另用 `/git staged` 核对实际暂存内容。索引遵循扫描范围和排除规则，未命中与没有调用方需要分开看。

### 判断分析是否完整

- `impact.targets` 统计实际参与查询的起点，`unmatched` 统计未匹配项。干净的 Git 范围两者都为 0。
- `direct` 和 `indirect` 按受影响文件去重。`modules` 给出涉及的目录分组，`tests` 按常见测试目录和文件名识别候选。文件内联测试、特殊命名和运行时注册可能漏掉。
- 每个受影响文件给出一条最短的静态依赖路径。搜索最多 4 跳、1,024 个节点、64 个起点和 64 个受影响文件。`more=true` 表示结果有截断，`stats.truncated=true` 表示建索引时触及安全限制。可改用精确声明缩小范围。
- Rust 的 `crate::` 优先在本包源码下解析，常见 `crates/` 和 `packages/` 目录支持包名短横线到下划线的映射。宏、动态派发、别名重导出、生成代码和复杂工作区布局仍可能影响准确性。
- 查询本身不运行测试。需要确认时检查具体调用点和差异，用 `/verify plan` 核对验证命令，再执行适用的验证。

## 2. 调整依赖顺序，保留原进展

假设待办 #2 已经完成，#4 正在修改调用方，#5 是更新接口，#8 是验收。新发现的依赖要求先完成 #5。在终端中可以按以下顺序操作。

```text
/todo
/todo next 5
/progress
/continue
```

`/todo next 5` 保存优先顺序并暂停。目标项移到当前任务范围内第一处未完成的位置，其他未完成项保持相对顺序。被推迟的进行中工作恢复为待处理，编号、内容和备注保留。已完成、已终止或不属于当前实施规格的目标不可选。运行中会先检查目标是否合法，避免无效请求打断前台操作。

普通任务中，模型可通过一次 `todo` 调用重排所有未完成项。下面仅展示工具参数。

```json
{
  "action": "replan",
  "order": [5, 4, 8],
  "reason": "调用方依赖更新后的计价接口，最后执行验收。"
}
```

`order` 必须覆盖当前全部未完成编号，每项恰好出现一次。`reason` 是 1 到 240 个字符的单行说明。缺项、重复、编号失效或说明无效时整次拒绝，旧顺序不变。应先重新读取清单再决定如何调整。调序不会完成任何步骤，也不增加自动接力预算。暂停、规格流程和只读规划期间禁止模型使用 `replan`。验收项放在最后是模型操作指引，用户仍可明确调整顺序。

若任务需要先完成新发现的前置工作，`replan` 可同时提供 `id` 和 `steps`。`order` 仍只列当前全部未完成 ID。详见[动态调整示例](adaptive-execution.md)。

## 3. 识别未完成的修改

内置 `edit` 和 `write` 失败或超时时，系统按可识别的目标路径记录未解决项。`billing.py` 和 `./billing.py` 计为同一项。钩子改写参数后按实际传给工具的路径跟踪。拒绝、取消和跳过沿用各自的状态。失败的批量预检可能让同组多个文件都处于未完成状态。

当某个目标后续修改成功时，仅清除对应目标的标记。变更记录启用时，写回完全相同的内容不会清除标记。没有活动变更记录的调用只能依据工具的成功状态判断。路径比较不主动读取文件或跟随软链接，外部编辑、命令行写入和不同别名也不会自动证明原目标已修正。

任务检查点中仅新增路径指纹，原有会话工具记录仍遵循原有保存规则。恢复时用 `/changes` 查看已写入内容，结合失败的工具输出和实际文件决定还缺什么。跨进程可以这样继续。

```bash
baiji session summary "$id" --json
baiji --session "$id" -e /continue --verify --json
```

明确继续会保留未解决项并提示先检查现状，审批重新判断。系统不会自动重放整批操作。普通的新输入会开始新的执行范围，暂停的历史任务仍保持隔离。要接续原任务请使用 `/continue`。验证命令仍受项目配置和审批限制，未获授权时只能得到受阻结果。

## 4. 根据证据决定下一步

CLI 的 `result.task` 和 `session summary --json` 提供 `quality`、`next_action` 和 `unresolved_edits`。桌面协议 2 对应 `quality`、`nextAction` 和 `unresolvedEdits`。这些信息在读取任务时根据已保存状态计算，不额外调用模型。

| 看到的值 | 建议处理 |
|---|---|
| `verified / none` | 任务已完成，范围内待办均完成，至少一条检查且计划内全部通过。仍需确认验证计划覆盖了业务约束 |
| `unverified / verify` | 已结束但缺少充分验收证据。检查 `/verify plan`，按需执行 `/verify` |
| `incomplete / inspect_edits` | 检查已写入内容和未修正文件，按剩余范围继续 |
| `incomplete / verify` | 查看 `/verify last`，处理验证失败或受阻原因 |
| `incomplete / continue` 或 `inspect_checkpoint` | 查看 `/progress`、任务备注和工作区状态，再决定是否明确继续 |
| `blocked / review_permissions` 或 `review_spec` | 复核权限或规格，不继承上次授权 |
| `blocked / replan` 或 `review_budget` | 重复操作、没有进展或达到预算时，先调整执行方式或核对用量 |
| `in_progress`、`awaiting_approval`、`cancelled`、`idle` | 分别表示运行中、等待审阅、已终止和空闲 |

CLI 若仅因存在未解决文件而受阻，退出码为 2，`status=blocked`，`error.code=unresolved_edits`。`--verify` 此时停止自动检查，防止旧代码的通过结果掩盖本次修改失败。桌面协议 2 发出 `failed`，协议 1 保留原行为。成功结束一次模型对话后仍可能有未完成待办，自动化要同时检查退出码、任务状态和验证结果。

## 5. 复测方法

```bash
cargo build --release --locked --offline -p baiji
python3 -B scripts/verify_engineering.py
```

[专项脚本](../scripts/verify_engineering.py)在临时工作目录和独立 HOME 内使用回环模型、Git、伪终端与真实 Python 单元测试。它验证了三跳调用链、变更范围、模型调序和错误计划拒绝。两个文件预检失败后，只修正一个，写回相同内容，再由模型声称完成，剩余数依次为 `2 → 1 → 1 → 1`。明确继续并修正第二个文件后，剩余数降至 0，实际单元测试通过，评估变为 `verified`。

[真实订阅测试](chatgpt-subscription.md)需要已登录 ChatGPT 的 Codex CLI，可复测重排场景。

```bash
BAIJI_LIVE_CHATGPT=1 cargo test --release --locked --offline -p baiji --test live_chatgpt -- \
  --ignored --test-threads=1 replan_a_saved_task
```

影响分析用例验证一次模型工具调用能否找到未知随机文件名的间接测试。计划恢复用例验证模型能否根据新增依赖调整非连续待办编号，保留已完成项和原进展。真实接口只接收合成材料，未向模型提供 Baiji 工作区内容。

## 6. 本阶段验收记录

以下为本地 macOS 的一次验收，后续源码或模型变化可能影响结果。

| 范围 | 实测结果 |
|---|---|
| Rust 工作区 | 28 组，1,343 项通过，0 项失败。另有 25 项真实接口测试默认忽略 |
| 真实智谱 Coding | 单独选跑 7 项并通过。覆盖间接测试定位、恢复后调序、初始计划、目标恢复、跨进程工单、索引选码和行范围引用 |
| Release 回归 | 会话、基础检查、诊断、并行只读共 42 项通过。工程任务、跨文件、终端、桌面 Host、自动化、用量与路由等专项通过 |
| 工作区索引 | 在 293 个 Rust 文件的源码副本中查询 `todo.rs`，得到直接 3 个、间接 61 个文件。限定到 `TodoStore` 后为直接 1 个、间接 3 个。两次均有 `more=true`，不能据此推断全部依赖数 |
| 连续运行 | 隔离副本中真实模块的初次检查通过 3/4，修正后通过 4/4。连续使用 61 轮生成 18 次摘要。独立稳定性用例完成 240 次运行，并发峰值为 4 |
| 静态检查 | 格式、Clippy、文档构建、工作区构建和 Linux x86-64 musl 目标检查通过 |

连续运行和失败注入使用回环模型，Rust、Python 检查实际执行。桌面端验证范围包括独立的 Pet Host 和协议交互，未验证完整 Pet.app 窗口。Linux 未进行运行时验收。
