# 大型项目智能编码与多代理协作

[开发路线](product-roadmap.md) · [项目索引](code-index.md) · [子代理管理](subagents.md) · [变更与验证](changes-and-verification.md) · [任务恢复](engineering-execution.md)

## 1. 先缩小检索范围

假设计价接口在 `pkg/core.py`，调用方在 `pkg/api.py`，验收用例在 `tests/test_quote.py`。仓库还有大量其他模块。把实现、调用方和测试放进同一次查询，能保留这些模块间的静态关系。

```bash
baiji index build in:pkg in:tests
baiji index impact in:pkg in:tests 'pkg/core.py#price' --json
baiji index task in:pkg in:tests 'pkg/core.py#price'
baiji index refresh in:tests in:pkg
baiji index status in:pkg in:tests --json
```

TUI 使用同样的参数，例如 `/index impact in:pkg in:tests pkg/core.py#price`。按 `i` 继续追踪、按 F5 刷新或在这个面板里查看概览时，保留当前范围。退出后重新打开 `/index` 可以回到全库。面板会提示范围之外的模块未参与分析。

- 把 `in:` 放在子命令后、查询内容前。最多 8 个工作区相对路径，逐个用空格分隔。当前语法不支持含空格的范围名、通配符、绝对路径、隐藏路径或父目录跳转。
- 目录按路径组成部分匹配。重复项和被父目录覆盖的子项会合并。`in:pkg` 不会匹配 `pkg-old`。相同路径组合不受输入顺序影响。
- 从工作区根目录遍历时提前跳过不相关的子树，保留原有的忽略、深度、文件大小和符号链接限制。单次索引仍最多 2,000 个源文件。范围仍过大时应继续拆分。
- 每个组合有独立快照，显式 `build`、`refresh` 或 `rebuild` 才会首次落盘。内容摘要相同且记录通过校验的文件可以复用语法分析结果，依赖图按当前可见文件重建。查询遇到写锁时可读取上次完整快照，在内存中复核内容，避免覆盖写入者。
- `scopes` 列出查询范围。`stats.truncated` 表示扫描未覆盖全部文件，`more` 表示结果仍有截断。未包含的模块可能还有其他调用方。无具体目标的 `index impact in:pkg` 仅分析范围内的 Git 变更。
- 模型在项目根目录使用 `search` 的 `related`、`flow`、`task` 模式时，可以在 `query` 前加入范围。`imports` 的 `direction=impact` 支持相同前缀，仍需明确的 `target`。

## 2. 拆分并行调查

`index impact` 的 JSON 在 `impact.review_groups` 中列出建议分组，每组按目录模块、依赖距离、是否为候选测试分类，最多 8 个文件。`depth=0` 是原始目标，距离 1 表示直接引用。各文件只分入一组，测试组排在源码组后。依赖距离适合安排调查顺序，无法单独决定实际编译顺序。

可以向主代理这样描述任务。

> 请在 pkg 和 tests 内评估 price 改名的影响。允许用两个只读子代理并行检查接口和调用方，分别给出文件、行号、遗漏风险和测试建议。主代理先核对重叠的文件，登记实施步骤，分批修改并运行相关验证。不要改动其他目录。

模型可以在同一轮发出两次 `task` 调用。下面是两份独立调用的参数示例，用户无需直接提交 JSON。

```json
[
  {
    "prompt": "核对计价接口的定义、参数和返回值。",
    "focus": ["pkg/core.py", "pkg/api.py"],
    "max_turns": 3,
    "summary_chars": 800
  },
  {
    "prompt": "检查调用方及回归测试，指出可能遗漏的行为。",
    "focus": ["pkg/api.py", "tests/test_quote.py"],
    "max_turns": 4,
    "summary_chars": 1000
  }
]
```

| 字段 | 作用 |
|---|---|
| `focus` | 1～8 个相对文件路径，单项最多 512 字节，合并重复项和 `./` 别名。用于提示调查重点和识别重叠。它不会自动读取文件、授予权限或限制其他合法的只读查询 |
| `max_turns` | 正整数。只能降低本次子任务的轮次上限，保留角色和运行时原有限制 |
| `summary_chars` | 256～16,384 个字符。提示子代理精简回答，过长时截断后另附提示。控制交给主代理的内容长度，无法追回模型已消耗的 Token |

子代理仍使用独立上下文，只读且不能嵌套分派。是否调度由主模型结合用户要求、权限和任务规模判断。实际并行度受审批、共享执行名额、会话并发上限和预算共同限制。

**如何汇总**　同轮多项任务声明关注文件时，主模型下一次请求会得到成功数量、声明的不同文件数和重叠数，并被提醒检查未覆盖范围。临时提示不会写入原有工具结果或会话历史。重叠说明多项调查关注同一个路径，实际意见是否冲突仍要核对代码和证据。

按 F7 查看任务详情中的关注文件，在第 3 页或 `/subagents summary` 查看同批次的重叠路径和执行编号。汇总只计算每个任务的最近一次尝试，其余尝试的实际用量仍保留。手动重试不会改变已经交付的父会话结果。

对于同一命题，可以给多个子任务指定相同的 `review_id`。复核结果会单独报告有争议和缺少证据的组。详见[多代理交叉复核](coding-quality.md)。

## 3. 主代理根据文件版本写入

长时间调查之后，文件可能被用户、格式化器或另一项任务修改。主代理可以先读取带版本标记的最新内容，再把原样返回的标记交给 `edit` 或 `write`。

```json
{"path":"pkg/core.py","mode":"versioned","offset":1,"limit":12}
```

即使只显示指定行，`[revision r1_…]` 也对应同一次读取的完整文件内容和解析后的目标路径。该模式跳过普通重读缓存，需要读取完整文件，适用于准备修改的关键文件。下面的占位文字应替换为实际返回的标记。

```json
{
  "path": "pkg/core.py",
  "expected_revision": "<读取结果中的完整版本标记>",
  "old_string": "def price(n):",
  "new_string": "def total(n):"
}
```

- 版本不匹配时返回 `[Revision conflict]`。即使旧字符串仍然存在，文件其他位置发生变化也会阻止本次修改。内容相同的不同目标不能互换标记。
- 连续跨文件 `edit` 会执行整组预检。任一目标的版本已变化时，整组在第一笔写入前停止。重新读取变化文件，保留外部修改，核对相邻模块和 `/changes`，再根据当前状态继续。
- `write` 可指定 `expected_revision="absent"`，仅当目标尚不存在时创建。提供版本条件后，自动批准路径也会检查条件。钩子不能撤销或替换已有的版本条件与目标。
- 版本条件可选。未带条件的旧调用沿用原行为。保护范围不包括任意 Shell 命令，也不提供跨文件事务。正式写入中途发生 I/O 故障时仍可能已有部分成功，恢复前应检查工作区。

## 4. 为重构登记下游验证

项目的 `.baiji/verify.json` 可以用 `name` 和 `depends_on` 表达检查组之间的依赖。示例中的应用依赖接口，验收用例又依赖应用。

```json
{
  "rules": [
    {
      "name": "contract",
      "paths": ["pkg/core.py"],
      "commands": ["python3 -B -m unittest tests.test_contract"]
    },
    {
      "name": "api",
      "depends_on": ["contract"],
      "paths": ["pkg/api.py"],
      "commands": ["python3 -B -m unittest tests.test_api"]
    },
    {
      "name": "checkout",
      "depends_on": ["api"],
      "paths": ["tests/test_quote.py"],
      "commands": ["python3 -B -m unittest tests.test_quote"]
    }
  ]
}
```

| 本次修改 | 受影响检查顺序 |
|---|---|
| `pkg/core.py` | contract → api → checkout |
| `pkg/api.py` | api → checkout |
| `tests/test_quote.py` | checkout |
| 选择完整检查 | 所有组按依赖顺序执行 |

多条路径触发同一组时只执行该组一次。相互独立且可执行的检查按配置先后选择。公共 `commands` 仍优先执行。名字必须唯一，最多 64 字节，可用字母、数字、点、短横线和下划线。未知依赖或循环会使计划失效。原有总计最多 12 条命令、会话快照校验与授权流程保持不变。

在 TUI 中先看 `/verify scope`，确认后使用 `/verify affected`。完成后核对 `/verify last` 和 `/progress`。静态索引不会自行生成或执行验证命令。

## 5. 控制协作成本

在用户级 `~/.baiji/config.json` 的现有 `policy` 中合并选项，示例数值只用于说明。

```json
{
  "policy": {
    "max_task_tokens": 100000,
    "max_subagent_tokens": 24000
  }
}
```

- `max_task_tokens` 管理主任务，`max_subagent_tokens` 管理同一主任务下所有子代理的共享额度。两者默认 0，分别表示不启用该限制。项目配置不能改写它们。
- 每次子模型请求先估算输入和工具定义，预留输出额度。并发请求暂时占用额度时，后续请求会等待结算。只剩较少额度时压低输出上限，连输入都放不下时停止发出该请求。成功回复按供应商用量或估算值结算，取消时释放未结算的预留。
- 新的手动任务和明确继续会开启新额度。自动接力、验证修复和子任务重试不会自行重置共享额度。用 `/subagents limit 2` 可以进一步限制并行数量。
- F7 中的子任务预算按“已计入 + 预留 / 上限”展示。CLI 的 `subagents` 提供 `token_limit`、`budget_used`、`shared_files`，单次记录另有 `focus_count`、`max_turns` 和 `truncated`。统计字段不包含关注文件路径或模型回答。普通工具调用参数仍按原有会话规则保存。
- 预算用于请求调度，无法保证实际账单金额。供应商可能返回超出估算的用量，中断、失败和重试也可能计费。预算关闭时 `budget_used` 为 0，统计实际用量请看 `accounting` 和 `subagents.input_tokens / output_tokens`。需要限制实际请求次数时可另设 `routing.max_requests_per_task`。

## 6. 复测

```bash
cargo build --release --offline --locked -p baiji
python3 -B scripts/verify_collaboration.py
```

[专项脚本](../scripts/verify_collaboration.py)使用临时 HOME、工作区、回环模型和伪终端。另有[真实接口场景](live-integration.md)，需单独启用，消耗已配置智谱 Coding 接口的额度。

```bash
BAIJI_LIVE_GLM=1 cargo test --release --offline --locked -p baiji --test live_glm -- \
  --ignored --test-threads=1 parallel_focused_reviews
```

## 7. 本阶段验收记录

| 验收范围 | 结果 |
|---|---|
| 工作区与 Release | 工作区 28 组共 1,349 项通过，0 项失败。默认忽略 26 项真实接口测试。Release CLI 选跑 42 项通过 |
| 真实智谱 Coding | 单独选跑 6 项并通过。两个禁用工具的合成角色同批返回随机编号，父模型合并了两项结果，共同关注文件数为 1。另覆盖角色用量、间接测试检索、索引选码、恢复调序与连续工单 |
| 2,053 个合成源文件 | 全库按 2,000 文件上限截断。选定两个目录后完整覆盖目标 3 个文件，热查询复用 3 个，同长度编辑后只解析 1 个 |
| Baiji 实际源码副本 | 从 294 个 Rust 文件中选中 agent 和 app 的 79 个文件。4 个并发查询各复用 79 个文件，得到一致结果。以 `subagent.rs` 为起点，报告 3 个直接和 36 个间接关联文件，共 10 个调查组。`more=true`，结果有截断 |
| 受控并发与冲突 | 回环模型中两个子请求实际重叠，逆序完成后工具结果按原序交付。预算降至 1 Token 时两个子请求均在发出前停止。外部改动触发跨文件预检失败，重新读取后保留外部内容并通过三项实际 Python 检查 |
| 终端与长程回归 | PTY 检查范围查询、F7、取消、重试和会话重置。真实 Rust 模块在隔离副本中从 3/4 项通过修正至 4/4，连续 61 轮生成 18 次摘要，稳定性回归完成 240 次运行 |
| 工程检查 | 格式、Clippy、Rustdoc、工作区构建及 Linux x86-64 musl 静态检查通过 |

初次并行回归出现索引锁占用，随后改为显式解锁，并在查询侧支持校验并复用完整快照。补齐了示例配置遗漏的预算字段，修正了模拟供应商对轮次提醒的识别，相关用例均已复测。真实模型测试只使用合成材料，文件改写与故障注入由隔离脚本控制。Linux 运行时和完整 Pet.app 窗口未在本阶段验证。
