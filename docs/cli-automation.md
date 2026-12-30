# 阶段 16 · CLI 自动化与结构化输出

[开发路线](product-roadmap.md) · [JSON Schema](cli-output.schema.json) · [验证与修复](changes-and-verification.md) · [集成验收](live-integration.md)

## 1. 选择脚本入口

`--design --stages` 请求起草[分阶段规格](staged-delivery.md)。`task.delivery` 提供当前阶段、就绪列表、完成数及已审查文件数。离线评测可使用 `--require-delivery` 检查全部阶段、规格用例和额外项目检查，证据不足返回 3。

`--design` 在新会话起草结构化规格。`baiji spec check <规格名> --json` 离线返回覆盖情况、摘要和 `runner_configured`。用 `--session <id> --approve-spec <摘要> -e <实施要求>` 批准已审阅的文件。`verification.cases_planned`、`cases_passed` 和 `checks[].spec_runner` 描述批量用例结果。详见[规格验收手册](autonomous-delivery.md)。

可用 `baiji eval capacity=run.json --baseline last.json --fail-on-regression` 比较历史评测。启用退化门槛后，不可比或退化均返回退出码 4。`task.next_id` 和 `task.next_parent_id` 提供后续步骤与关联父项，`verification.checks[].location` 可包含失败位置。详见[真实工程评测](field-evaluation.md)。

`--clarify` 只修订当前会话有待确认问题的结构化草稿。`task.open_questions` 给出数量，`next_action=answer_questions` 提示先回答。`verification.coverage` 和 `strategy` 提供路径覆盖和建议排查方向。见[操作手册](adaptive-execution.md)。

已有执行结果可用 `baiji eval capacity=run-a.json capacity=run-b.json --json` 离线比较。该命令有独立的报告格式和退出码。严格行为检查、输入限制与数据可比性见[编码质量评测](coding-quality.md)。

| 需求 | 用法 | 标准输出 |
|---|---|---|
| 在终端直接看回答 | `baiji -e "解释项目结构" --plan` | 原有文本流，诊断写入 stderr |
| CI 获取一次性结果 | `baiji -e "解释项目结构" --plan --json` | 一个 JSON 对象 |
| 按进度刷新界面 | `baiji -e "解释项目结构" --plan --stream-json` | JSON Lines，每行一个事件，最后一条为 `result` |
| 只保存最终回答 | `baiji -e "整理变更摘要" --output answer.txt` | 不打印回答，最终文本写入新文件 |
| 保存结构化结果 | `baiji -e "整理变更摘要" --json --output result.json` | 一个 JSON 对象，文件另存相同结果 |
| 显示过程并保存终态 | `baiji -e "分析项目" --stream-json --output result.json` | 全部事件，文件只保存最后的 `result` |
| [按任务选代码](code-index.md) | `baiji -e "检查 prepare_cancellable" --auto-refs --preview-refs` | 离线显示推荐的文件范围及内容。去掉预览参数后才向模型发送 |
| [附加图片](image-input.md) | `baiji -e "比较两张图" --image a.png --image b.png --json` | 使用视觉模型执行。无效图片返回 `images`，未选视觉模型返回 `vision_model` |
| [任务路由](model-routing.md) | `baiji -e "梳理边界" --plan --route architecture --json` | 按任务选择主备目标，`result.routing` 报告目标和请求统计 |
| 本次指定模型 | `baiji -e "解释项目结构" --plan --model glm-5.3-flash --json` | 按当前厂商和端点请求指定模型，示例需相应的模型访问权限 |

`--model`、`--output`、`--stream-json` 仅用于 `-e` 或 `--exec`。模型名不能含空白、控制字符或超过 256 字节。它覆盖本次解析出的模型，沿用用户已配置的厂商、凭证和路由规则，不修改全局或项目配置。自动接力和本次修复也沿用它。

`--json` 与 `--stream-json` 互斥。带图时，`--model` 覆盖当前命令的视觉模型。原有 `--doctor --json`、`--sessions --json` 和 `session summary ID --json` 保留各自格式。只读 `--preview-refs` 仍直接输出附件数组。`serve` 继续使用独立的桌面协议。紧跟 `-e` 的一个参数始终按消息读取，例如 `baiji -e "--json"` 发送的消息正文就是 `--json`。

启用任务路由时，`task_started` 记录首选目标，最终 `result` 的 `model` 和 `vendor` 记录最后尝试的主任务目标。`routing.by_purpose` 按任务统计请求，`routing.fallbacks` 统计备用调用，和普通 `retries` 分开。达到请求次数上限时返回 `request_budget`。`--route` 不能与 `--model` 或 `--image` 同用。

## 2. 脚本读取结果

**只把唯一的 `result` 作为最终结论。** 模型请求重试、中途工具调用、自动接力和失败修复都可能产生先前的临时文本。不要把多次增量直接拼接后当成最终回答。标准错误与标准输出分开读取，不要把 `2>&1` 的合并结果交给 JSON 解析器。

### Shell 示例

以下示例需要安装 jq。用新的临时目录存放结果，避免不同任务互相覆盖。

```bash
out_dir=$(mktemp -d) || exit 1
code=0
baiji -e '只读分析当前工程的测试入口' --plan --json \
  --output "$out_dir/result.json" > "$out_dir/stdout.json" || code=$?
jq '{task_id, session_id, status, exit_code, answer, error}' "$out_dir/stdout.json"
printf 'baiji exit %s\n' "$code"
exit "$code"
```

生产脚本应同时校验进程退出码、JSON 类型和字段。如果管道提前关闭、进程被强制终止或没有完整结果，应标记为未知并核查会话和文件。不要自动重复可能已经产生写入的任务。

### Python 流式示例

```python
import json
import subprocess
import sys

cmd = ["baiji", "-e", "只读分析工程结构", "--plan", "--stream-json"]
result = None
task_id = None
with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, encoding="utf-8") as proc:
    for seq, line in enumerate(proc.stdout, start=1):
        row = json.loads(line)
        if result is not None or row["schema_version"] != 1 or row["seq"] != seq:
            raise RuntimeError("Unexpected event order or schema")
        task_id = task_id or row["task_id"]
        if row["task_id"] != task_id:
            raise RuntimeError("Mixed task IDs")
        if row["type"] == "tool_started":
            print("tool", row["name"], file=sys.stderr)
        elif row["type"] == "result":
            result = row
    code = proc.wait()
if result is None or result["exit_code"] != code:
    raise RuntimeError("Missing or inconsistent result")
if result["status"] == "completed":
    print(result["answer"])
else:
    print(result["error"]["code"], file=sys.stderr)
sys.exit(code)
```

## 3. 结果字段

`--json` 的对象和 `--stream-json` 的最后一行共用 [JSON Schema](cli-output.schema.json)。结构标识 `schema_version` 用于解析输出，不对应产品版本。

| 字段 | 含义 |
|---|---|
| `type`、`schema_version`、`seq` | 结果类型固定为 `result`，结构标识为 1，序号从 1 开始。单 JSON 模式的序号固定为 1 |
| `task_id` | 本次 CLI 调用的唯一标识。同次调用的模型重试、自动接力、验证和修复共用此 ID。下一次调用获得新 ID |
| `session_id` | 可用于后续 `--session` 的会话 ID。创建或绑定会话前失败时为 null |
| `vendor`、`model` | 实际使用的厂商和模型。准备阶段失败时可能为 null |
| `status`、`exit_code`、`error` | 本次进程的结论、对应退出码与规范化错误。成功时错误字段为 null |
| `answer` | 最后一个成功收尾的运行返回的最终文本。模型或运行失败、取消时为 null。拒绝工具或验证失败时仍可能有回答 |
| `task` | 已保存的任务状态、阻塞类别、待办完成数、总数及能否继续。`quality`、`next_action` 和 `unresolved_edits` 分别表示任务评估、建议操作和未修正文件数。尚无任务状态时为 null。一次性调用成功后，长程任务仍可能处于 pending |
| `runs`、`turns` | 本次调用启动的运行数和所有运行的模型轮数。一次运行可包含多轮工具调用 |
| `retries`、`stream_resets` | 已安排的临时错误重试次数、作废文本流的次数。重试前没有输出时无需重置，文本格式修复也可能触发重置 |
| `repairs` | 实际启动的自动修复次数，不包含模型传输重试 |
| `duration_ms` | 自命令开始处理至生成结果的累计毫秒数 |
| [`accounting`](usage.md) | 启用记录时报告本次调用的综合统计、预算状态、币种和未保存记录数 |
| `usage` | 主模型输入、输出、总 Token、缓存读写 Token 和估算标记 |
| [`usage.effort`](coding-core.md) | 按主模型轮次统计请求的思考档位和最后一次选择依据。未指定档位的轮次不计入 |
| [`usage.model_timing`](model-reliability.md) | 可选。主模型等待、分阶段耗时、最长间隔、工具批次用时及最近一次超时的类别和环节。`baiji eval` 按模型汇总并定位发生过超时的样本 |
| [`usage.coding`](coding-efficiency.md) | 可选。成功读取、完全重复读取、请求省略的估算 Token、成功编辑次数及按原因汇总的失败次数。`baiji eval --require-first-pass` 可用于首次实施验收 |
| `tools`、`tool_count`、`tools_truncated` | 按结束顺序记录工具调用。结果最多保留前 1,024 条明细，计数仍覆盖全部 |
| `failed_tools`、`denied_tools` | 错误结果总数及其中被拒绝的调用数，两个数不能相加 |
| `changes`、`changes_complete` | 内置文件工具记录的文件变化及日志是否完整。仅覆盖本次手动输入与其接力和修复 |
| `verification`、`verification_history` | 最近一次验证报告及按时间排列的报告。未执行验证时通常为 null 和空数组 |

### 用量、工具与文件

- `usage.input_tokens` 与 `usage.output_tokens` 相加得到 `total_tokens`。`cache_read_tokens`、`cache_write_tokens` 为供应商上报的缓存信息，不要重复加入总量。主模型未上报用量时使用运行时估算，只要有一轮使用估算，`estimated` 就为 true。未返回用量的中断请求及其他服务的实际计费可能不同。
- `accounting.totals` 已包含本次主任务、子代理和摘要等来源。`estimated_requests` 标识估算用量的次数，`unpriced_requests` 为未计价次数，完全没有价格时 `estimated_cost` 为 null。`accounting.budgets` 使用当前日月的本地累计数据，`budget_unavailable` 和 `dropped_records` 提示读取或写入异常。请勿把 `accounting` 与 `usage`、`subagents` 相加。
- `verification.mutants_planned` 和 `mutants_detected` 记录已配置的错误实现及被识别数量。`checks[].spec_mutant` 表示故障对照检查，不计作独立项目检查。详见[交付验收](chatgpt-subscription.md)。
- `verification.behavior_planned` 和 `behavior_passed` 表示 JSON 断言总数和通过数，`checks[].expects_json` 标识具体检查。`plan_id` 是包含期望值的检查计划标识，存在检查时为 16 位十六进制字符串。`behavior` 表示行为检查失败类别。
- `subagents.reviews` 含 `confirmed`、`rejected`、`disputed`、`inconclusive` 四项批次复核组数，不导出复核命题和证据。
- `subagents.shared_files` 为各批次重叠关注路径数之和。`token_limit` 和 `budget_used` 是共享子任务预算与计入该预算的 Token。预算关闭时两者为 0。`attempts` 增加 `focus_count`、`max_turns` 和 `truncated`，不导出关注路径。详见[协作手册](large-project-collaboration.md)。
- `subagents` 在执行过子任务时出现。`attempts` 按编号列出最多 64 条记录，`discarded` 记录已移出的条数。每条包含批次、状态、角色、模型、工具次数、轮次、时间和用量，省略描述、提示及回答。`duration_ms` 包含 `queued_ms`。子任务的 Token 单独汇总，主任务 `usage` 不重复计入。详细规则见[子代理管理](subagents.md)。
- 工具明细包括 `run`、`turn`、`call_id`、`name`、`status`、`is_error`、`tool_duration_ms`、`output_bytes` 和可选原始字节数 `original_bytes`。不同轮次可能复用调用 ID，请组合运行号、轮次和调用 ID 关联事件。工具失败后模型可能成功调整方案，最终结论以结果状态为准。
- 文件明细包括 `path`、`kind`（created 或 modified）、`operations`、`added`、`deleted`、`conflict`。结构化模式会启用内置 write 和 edit 的快照记录，沿用常规 UTF-8 文件及单文件大小检查。Bash、MCP、IDE、外部代理和 `--output` 自己写出的结果文件不在统计中。外部冲突会单独标记。日志达到容量上限时不可把剩余记录当成完整清单。

### 验证报告

`--verify` 沿用已有审批、命令超时和修复预算。每份报告包含尝试序号、项目、检查状态、是否使用自定义规则、通过项、计划项、文件数、增删行、失败分类及各检查的序号、状态和耗时。自定义命令的 `command` 为 null，可用序号和本地计划对照。失败诊断正文不会进入结构化报告。

自动修复后重新检查，会同时保留前一次失败和后一次结果。修复预算耗尽或检查被拒绝时，不会额外发起未获授权的模型请求。

## 4. 流式事件

每行均含 `type`、`schema_version`、`task_id`、`session_id`、`seq`、`duration_ms`。进入运行后附加运行号，进入模型轮次后附加轮次号。不同事件按实际执行情况出现。

| 事件 | 脚本处理建议 |
|---|---|
| `task_started` | 读取实际厂商、模型和计划模式。启动前失败可能直接得到唯一的 `result` |
| `run_started` | 开始一个运行。阶段为 `prompt`、`continue` 或 `repair` |
| `turn_started`、`turn_finished` | 更新轮次进度 |
| `text_delta` | 追加到可撤销的临时显示区域 |
| `text_reset` | 丢弃当前临时回答，已确认的续写前缀会由后续增量重放 |
| `retry` | 读取当前请求的重试序号、错误分类和等待毫秒数。收到该事件时重试尚未必发出 |
| `usage` | 当前完成请求的供应商上报值。最终累计用量以 `result.usage` 为准 |
| `tool_started`、`tool_finished` | 关联工具名称、调用 ID、状态和耗时 |
| `run_finished` | 当前运行结束，随后仍可能接力或验证 |
| `check_started`、`verification_finished` | 更新检查序号、尝试次数和报告 |
| `result` | 终结记录，只有一条。以 `answer` 覆盖所有临时显示内容 |

## 5. 状态、错误和输出文件

| 退出码 | 状态 | 常见情形 |
|---|---|---|
| 0 | `completed` | 请求成功，已要求的验证通过 |
| 1 | `failed` | 参数、配置、会话、模型、运行限制、检查失败或结果写入失败 |
| 2 | `blocked` | 有工具被拒绝、文件修改尚未修正或验证受阻 |
| 3 | `unverified` | 要求验证但没有适用检查 |
| 130 | `cancelled` | 收到第一次 Ctrl+C 后完成取消与收尾 |

`error` 包含 `code`、`stage`、`message`、`http_status` 和 `retryable`。程序应根据稳定的 `code` 分支，不要解析错误文本。启动类包括 `invalid_arguments`、`output`、`references`、`config`、`session`、`prepare`、`resume`。运行类包括 `session_busy`、`session_changed`、`storage`、`turn_limit`、`token_limit`、`repeated_tools`、`no_progress`、`empty_response`、`hook`。供应商类包括 `authentication`、`permission`、`rate_limit`、`timeout`、`transport`、`server`、`request`、`protocol`、`provider`。权限和验证类包括 `denied`、`unresolved_edits`、`verification_failed`、`verification_blocked`、`unverified` 和 `cancelled`。

结果 `answer` 可以包含模型生成的完成说明。自动化应先检查 `exit_code`，再检查 `task.quality`。仅当全部待办完成且本次有至少一项检查、全部通过时，任务才可能显示 `verified`。`unresolved_edits` 对应的恢复步骤见[工程任务手册](engineering-execution.md)。

`retryable` 只描述供应商错误的重试属性。脚本重新运行整项任务前，应先检查是否已经产生文件写入或其他副作用。自动接力在仍有未完成事项时耗尽轮数，返回 `turn_limit` 和退出码 1。

- `--output` 要求已有可写父目录与全新文件名。不会覆盖已有文件、目录或符号链接。启动前检查路径，完成后在同目录写临时文件并以不覆盖方式发布。结果文件使用临时文件的私有权限。
- 运行中若目标被其他写入者创建，保留对方文件。结构化 stdout 会报告 `output` 错误并返回 1，可能同时保留已经得到的回答。此时不要假定任务没有执行。
- 文本文件只写最终回答，不包含工具进度或失败尝试的片段。可产生回答的拒绝和验证失败场景也可能写入文本，因此仍要检查退出码。结构化文件保存终结对象，包括完成输出路径检查后发生的失败和取消。
- 结构化结果不转发独立推理块、工具原始参数、工具输出正文、附件原文、供应商错误体或自定义验证诊断。会遮盖匹配当前 API 密钥的文本，包括跨增量片段的匹配。模型仍可能在回答中复述其他敏感内容，文件名和模型名也可能含业务信息。请按实际数据敏感程度管理日志和产物。
- 第二次 Ctrl+C 强退、机器断电、强制结束进程或 stdout 管道断开时，不保证能写出终结记录。普通文本流只追加输出，无法撤回已显示的重试片段。

## 6. 验收入口

[命令行解析](../src/cli.rs) · [结果与事件](../src/headless/output.rs) · [错误分类](../src/headless/output/failure.rs) · [文件发布](../src/headless/output/destination.rs) · [离线启动测试](../tests/preflight.rs) · [自动化集成脚本](../scripts/verify_automation.py) · [智谱实测](../tests/live_glm.rs)

```bash
cargo build --offline --locked --release -p baiji
python3 -B -u scripts/verify_automation.py
```

脚本使用临时用户目录、工作区与回环模型服务，不读取真实模型凭证。在已有 Python jsonschema 包的环境中，设置 `BAIJI_VALIDATE_SCHEMA=1` 可逐条校验事件格式。真实模型测试另见[集成验收说明](live-integration.md)。
