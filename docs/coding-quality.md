# 智能编码质量评测与可靠性

[产品路线](product-roadmap.md) · [自动化输出](cli-automation.md) · [验证与修复](changes-and-verification.md) · [多代理协作](large-project-collaboration.md) · [用量](usage.md)

## 1. 让验证检查实际业务结果

假设 `capacity.py` 处理容量判断，`api.py` 将申请量传给它。验收需要覆盖恰好满额、超额、零申请和已满后新增申请。项目中可以增加一个固定的 `cases.py`，让它只在标准输出打印一份 JSON。诊断消息可以写到标准错误。

```python
import json
from api import allow

cases = [(2, 4, 2), (2, 4, 3), (4, 4, 0), (4, 4, 1)]
print(json.dumps({"results": [allow(*case) for case in cases]}))
```

在开始会话前配置 `.baiji/verify.json`。

```json
{
  "commands": ["python3 -B -c 'import api'"],
  "rules": [
    {
      "name": "capacity",
      "paths": ["capacity.py", "api.py"],
      "commands": [
        {
          "command": "python3 -B cases.py",
          "expect_json": {"results": [true, false, true, false]}
        }
      ]
    }
  ]
}
```

`baiji --verify-plan` 或 TUI 的 `/verify plan` 显示完整计划，带 `[JSON]` 的命令会核对输出。`/verify scope` 查看本次改动实际触发的检查。继续使用原有审批、超时、取消、钩子及修复预算。自定义命令仍须经过审批。不要自动批准不可信项目提供的命令。

| 检查类型 | 通过条件 |
|---|---|
| 原有字符串命令 | 进程成功退出 |
| 含 `expect_json` 的对象 | 进程成功退出，完整的原始标准输出恰好是一个 JSON 值，并与期望值匹配 |

- 在移除 ANSI、压缩和截断之前比较。对象字段顺序可不同，数组顺序、值和类型必须相符。不进行字符串转数字或数值容差匹配。显式 `null` 是合法期望值。
- 重复键、额外日志、非法 UTF-8、多个 JSON 文档、超过 1 MiB 的输出或未读到完整管道结尾都无法通过。`stderr` 不参与比较。
- 输出不符时会给出行为检查失败提示。允许修复时，模型会收到失败类别与简短诊断。比较器不回传原始输出和期望值。命令文本、项目文件和原有工具记录仍遵循既有的可见范围，请勿写入凭证。
- 验证计划标识包含命令和期望值。修复后的检查不能用同名的普通命令替代 JSON 断言，也不能减少原有重复检查的次数。变更项目验证配置后需重新打开会话。
- CLI 的 `verification` 增加 `behavior_planned`、`behavior_passed`、`plan_id`，各检查含 `expects_json`。TUI 的 `/verify last` 和 `/progress` 显示行为检查计数。桌面协议 2 使用 `behaviorPlanned` 和 `behaviorPassed`。

行为断言只能证明已列举的输入符合预期。覆盖边界、异常和业务不变量仍需要设计独立测试。计划一致也无法证明命令引用的测试文件内容相同。

## 2. 用同一组任务比较模型

用 [`models[].model_timing`](model-reliability.md) 对比各模型的累计等待、推理阶段耗时和最长无进展间隔。`timeout_inputs` 指向原始输入序号，便于定位发生过超时的运行。

对于[重复采样](adaptive-execution.md)，可用 `--min-runs N` 检查每个用例是否有足够的独立记录且全部通过行为验收。`repetitions[].failed_inputs` 给出原始输入的序号。

对于实施过程，使用 `--require-first-pass` 检查本次命令内的行为验证、净变更、编辑失败和验证修复。旧报告仍可使用原有门槛。详见[首次实施验收](coding-efficiency.md)。

对于分阶段交付，使用 `--require-delivery` 同时检查完整阶段、审查文件数和独立项目检查。参见[交付门槛](staged-delivery.md)。

要比较同一模型在历次执行中的变化，使用 `--baseline` 加载历史报告。新报告的 `samples[].plan_id` 可供跨轮次比对。用例一致性、资源阈值和退出码详见[工程任务与历史评测](field-evaluation.md)。

为每个模型准备相同起点的独立工作目录，使用相同的任务描述、测试、权限、轮次和修复预算。保留每次运行的结果文件，包含失败尝试。写入类任务应使用隔离副本和已审查的审批策略。

```bash
baiji eval capacity=run-a.json capacity=run-b.json
baiji eval capacity=run-a.json capacity=run-b.json --json
baiji eval capacity=run-a.json capacity=run-b.json --require-behavior
```

`capacity` 是用户指定的用例名。同一任务使用同名，每次运行都要有不同的 `task_id`。可附加 `discount=...` 等其他任务。用例名最长 96 字节，支持字母、数字、点、短横线和下划线。输入路径相对 `-C` 所选目录解析，也可使用绝对路径。

输入来自 `baiji -e ... --verify --json --output run-a.json` 或 `--stream-json` 的完整事件流。`--stream-json --output` 写出的单个终结对象也可以使用。每个文件只表示一次 CLI 调用，最多 128 个文件，单文件上限 4 MiB，总计上限 64 MiB。文件应是常规文件。导入拒绝重复任务、缺失终结事件、混入其他任务或会话的事件流，以及不一致的检查计数。无法归属供应商和模型的启动错误要单独排查。

命令只在本地读取明确指定的文件，不加载模型或运行项目命令。报告按最终主模型及供应商分组，不包含回答、源码、命令、原始诊断和子代理说明。输入结果仍可能有完整会话内容，请按项目隐私要求保存。只使用可信执行器生成的结果文件，报告不提供签名验证。

### 如何解读指标

| 字段 | 含义 |
|---|---|
| `runs`、`verified`、`pass_rate` | 有效样本总数、具备完整通过证据的次数和比例。分母包括失败、拒绝、取消和未验证的有效样本 |
| `implementation` | 含工具计数的样本数、首次实施通过数、读取和编辑汇总。历史对比按用例列出各轮汇总 |
| `first_pass`、`repaired` | 首次正式验证即通过的次数和经验证修复后通过的次数。首次通过允许模型在正式验证前自行纠错 |
| `behavior_verified` | 全部检查通过且至少一项 JSON 行为断言通过的次数 |
| `review_required` | 有分歧、共同反对、证据不足或子任务记录被淘汰的样本数。独立于自动化验证结果 |
| `median_ms`、`p95_ms` | 从本次 CLI 调用的总耗时计算，采用最近秩分位数。样本少时不宜据此下性能结论 |
| `total_tokens` | 优先使用包含子代理等来源的 `accounting.totals`。账本未启用时回退到主模型 `usage`，并计入 `main_only_runs` |
| `estimated_runs`、`cost` | 含估算用量的样本数和按已有单价记录的汇总估算费用。缺价、币种混合或记录不完整时汇总费用为 `null` |
| `samples` | 每次运行的结果、失败类别、行为检查数、耗时和用量，便于定位异常样本 |
| `comparable`、`incomparable_cases` | 各模型是否覆盖相同用例、相同次数和一致的最终检查计划，以及需要复核的用例名 |

`verified` 会核对退出状态、任务完成情况、未解决的修改、变更冲突和检查明细。没有执行验证的成功回答不会计为通过。包含备用路由和子代理的用量反映整次任务的成本，不能单独归因于某个基础模型。

### 在 CI 中使用

| 条件 | 退出码 |
|---|---|
| 无额外要求且成功生成报告 | 0 |
| 参数或输入不合法 | 1 |
| 启用 `--require-behavior`，所有样本可比、均通过行为检查且没有待复核项 | 0 |
| 启用 `--require-behavior`，以上任一条件不满足 | 3 |

`meets_behavior_gate` 给出同一判断，未启用严格模式时也可在 JSON 中查看。缺少计划标识的旧数据可以做有限统计，无法通过严格评测。旧版结果若缺少任务质量或变更完整性证据，不计为已验证。

## 3. 对同一命题交叉复核

需要独立调查时，可以让主代理在同一轮调用两次或更多 `task`。使用相同的 `review_id`，给每个角色写清相同的可检验命题，并指定不同的核对依据。可以附加 `focus` 指定调查文件。以下为两个调用的参数示例。

```json
[
  {"review_id":"capacity-boundary","prompt":"判断恰好用满容量时是否允许申请。请从接口约定核对。","focus":["api.py"]},
  {"review_id":"capacity-boundary","prompt":"判断恰好用满容量时是否允许申请。请从实现和边界测试核对。","focus":["capacity.py","tests/test_capacity.py"]}
]
```

`review_id` 最长 48 个字符，只接受 ASCII 字母、数字、点、下划线和短横线。被分派的角色会收到结构化回答要求，需只返回 `verdict` 和 `evidence` 两个字段。证据需要提供具体代码位置或可核对的测试观察。

```json
{"verdict":"fail","evidence":"capacity.py:2 使用严格小于，申请后数量等于容量时返回 false。"}
```

- `confirmed` 和 `rejected` 分别表示至少两个有效回答一致支持或一致反对。
- `disputed` 表示支持和反对并存。即使是两票对一票，仍需回查原始依据。
- `inconclusive` 表示证据不足，包括只有一项、角色返回 `uncertain`、缺少证据、输出格式不合法或任务未成功等情况。已同时存在支持和反对时优先标记分歧。
- 在 F7 第 3 页或 `/subagents summary` 核对每组的支持、反对和缺失数量。CLI 的 `subagents.reviews` 只输出各结论的组数。重试沿用最新一次结果，跨批次不混合。
- 主模型下一次请求会收到临时复核提示，最多展示 8 组。它应核对原始位置、补做针对性检查并说明未解决的问题。提示不写入原会话工具结果。系统检查格式和分歧，未自动验证证据中提及的行号和事实。相同模型的两个角色也不代表两个独立供应商。

自动化测试和复核结论分别报告。即便测试已通过，严格评测仍保留含争议的样本供人工检查。确认问题得到解决后，在新的独立样本中复测，原始记录保持不变。

## 4. 复现评测

```bash
cargo build --release --offline --locked -p baiji
python3 -B scripts/verify_quality.py
```

[隔离脚本](../scripts/verify_quality.py)使用回环模型和临时项目，先修改跨文件容量逻辑，运行 Python 检查，再模拟错误结果、修复、拒绝和分歧。它还检查 JSON 与 JSONL、计划差异、重复任务、合成单价和真实终端显示。安装了 jsonschema 时可设置 `BAIJI_VALIDATE_SCHEMA=1` 复核输出协议。

下列命令会使用已配置的智谱 Coding 接口并消耗配额。`BAIJI_COMPARE_GLM=1` 允许从同一接口返回的目录中再选择一个支持的文本模型。省略此变量时仅测试已配置模型。

```bash
BAIJI_LIVE_GLM=1 BAIJI_COMPARE_GLM=1 cargo test --release --locked --offline -p baiji \
  --test live_glm -- --ignored --nocapture --test-threads=1 coding_quality_on_two_synthetic_modules
```

[真实模型测试](../tests/live_glm.rs)创建两个只有 `core.py` 和 `api.py` 的独立项目。模型只可使用 `read` 和 `edit`，每题最多 6 轮，单轮最多输出 1,536 Token。每题要求同时修正核心计算和调用方传参。[独立检查器](../tests/live_quality/check.py)读取受限的 Python 表达式并核对每题 6 组输入，同时检查调用方按原顺序传递参数。检查器不导入或执行模型生成的文件。该测试测量的是受限任务的完成情况，与 `baiji eval` 统计完整 CLI 验证记录的口径不同。

## 5. 本阶段验收记录

2026-12-30，macOS 本机。真实接口使用已有智谱 Coding 配置。每个模型在每道题上独立尝试一次，结果反映本次请求。耗时从启动该次运行时调用到返回最终回答，不含目录发现和独立检查器耗时。

| 模型 | 任务 | 行为检查 | 模型轮次 | 耗时 | Token |
|---|---|---|---:|---:|---:|
| glm-5.3-flash | 容量边界 | 通过 | 3 | 5,429 ms | 3,703 |
| glm-5.3-flash | 整单优惠 | 通过 | 3 | 6,705 ms | 3,940 |
| glm-4.7 | 容量边界 | 通过 | 3 | 5,691 ms | 3,915 |
| glm-4.7 | 整单优惠 | 通过 | 4 | 5,040 ms | 5,141 |

两题合计，glm-5.3-flash 用时 12.134 秒、7,643 Token，glm-4.7 用时 10.731 秒、9,056 Token。四次用量均由供应商返回。全局没有配置对应单价，真实费用未知。两道合成题不足以给出通用模型排名。

| 范围 | 结果与边界 |
|---|---|
| 工作区 | 28 组共 1,357 项通过，0 项失败，另有 28 项真实接口测试默认忽略 |
| 真实智谱 | 单独选跑 6 个测试函数并通过，其中跨文件评测包含上表 4 次执行。另覆盖多代理分歧、同批调查、间接测试检索、调序和跨进程工单 |
| 本地端到端 | 真实 Python 验证发现命令退出 0 但容量边界错误，随后按诊断修复并复查。两票支持、一票反对仍标记分歧，终端与结构化结果一致 |
| 离线报告 | 单个终结对象、完整事件流、模型对比、缺价处理、合成价格、不同计划、残缺事件、重复任务和严格退出码均已复测 |
| Release 与稳定性 | 42 项 CLI 测试通过。298 个 Rust 文件的工作区副本完成真实模块回归，检查从 3/4 修正为 4/4。连续 61 轮生成 18 次摘要，独立稳定性测试完成 240 次运行 |
| 工程检查 | 格式、Clippy、Rustdoc、构建及 Linux x86-64 musl 静态检查通过。桌面协议与隔离 Pet Host 已回归，未运行完整 Pet.app 窗口或 Linux 实例 |

跨文件实测只使用临时合成文件。自动修复和严格评测的失败注入采用回环模型。首次集成检查发现 `eval` 未进入子命令分派，修复后重新跑通了参数解析、单文件和流式结果导入。
