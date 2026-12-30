# 从需求到可验收的跨模块修改

[开发路线](product-roadmap.md) · [任务控制](task-lifecycle.md) · [验证与修复](changes-and-verification.md) · [质量评测](coding-quality.md)

## 1. 使用流程

需要按依赖关系逐阶段实施时，可以使用 `/spec stages` 或 `--design --stages`。文件范围、阶段接力和交付门槛见[跨模块分阶段交付](staged-delivery.md)。

结构化设计适合需要先确定业务边界、再修改多个文件的任务。假设计价或容量判断由核心模块实现，调用方负责传入参数，项目已经有独立的用例运行程序。

```text
/spec design 修正容量判断。申请后恰好满额应通过，超过上限应拒绝。检查 core.py 和 api.py，补充回归测试。验收输入为 [已用量, 上限, 本次申请量]，输出为布尔值。
/spec show
/spec check
/spec approve
/progress
/verify last
```

完整写入后，运行时会检查当前草稿。看到 `[Design ready]` 或 `[Clarification]` 时使用 `/spec check` 查看下一步。`repair_draft` 表示需要明确继续修订。详见[草稿恢复](model-reliability.md)。

逐步操作。等待草稿写入后，先审阅内容，再检查需求对应的任务和用例。确认方案与期望值后才使用 `/spec approve`。任务暂停时用 `/progress` 核对当前状态，明确继续使用 `/continue`。手动执行完整验证可用 `/verify`。实施完成后用 `/spec done` 结束规格模式，文件保留。

- **起草**。模型可使用本地读取、搜索和依赖查询工具，通过 `write` 或 `edit` 修改本次草稿。Shell、外部分派、修改其他项目文件等工具调用会被拦截。原有文件审批仍生效。重复起草同名设计时使用带序号的新文件。
- **审阅**。`/spec show` 最多展示前 60 行，长文档请打开 `.baiji/specs/<规格名>.md` 阅读全文。`/spec check` 显示每条需求对应的任务数、用例数及文件摘要。会话内审阅过的文件发生变化时，需重新审阅当前内容。
- **实施**。批准后按原顺序建立本规格的独立待办，历史会话里同名的已完成任务不替代本次工作。模型按需求检查实现、调用方和回归测试，并在待办中记录依据。自动接力继续遵循现有配置、预算和取消规则。
- **验收**。项目配置的测试命令先运行，再执行已批准的用例。失败时沿用已有修复次数和轮次限制。改动规格或验证配置不会绕过既有的校验与审批。
- **兼容**。`/spec <描述>` 仍可起草普通 Markdown 规格，旧规格不要求结构化用例。普通清单解析跳过代码围栏中的示例。`/plan` 只读规划不能批准或起草结构化设计。

## 2. 结构化设计示例

下面的文件可放在 `.baiji/specs/capacity.md`。标题关键字、需求编号和围栏名用固定格式，说明文字可以使用中文。

````markdown
# 容量判断

## Requirements
- [R1] 当前已用量加本次申请量小于或等于上限时允许申请。
- [R2] 申请后超过上限时拒绝，调用方必须传递真实申请量。

## Design
core.py 的 fits 负责判断，api.py 的 allow 原样传递三个参数。
保留函数签名，输入限定为非负整数。补充恰好满额、零申请、超额测试。

## Tasks
- [ ] [R1] 修改 core.py 的判断条件，增加等于上限和零申请测试
- [ ] [R2] 修正 api.py 的参数传递，增加跨模块超额测试

## Acceptance
```baiji-cases
[
  {"requirement":"R1","name":"below","input":[1,4,2],"expected":true},
  {"requirement":"R1","name":"exact","input":[2,4,2],"expected":true},
  {"requirement":"R1","name":"zero","input":[4,4,0],"expected":true},
  {"requirement":"R2","name":"over","input":[2,4,3],"expected":false}
]
```
````

| 部分 | 校验内容 |
|---|---|
| `Requirements` | 1～32 条，使用 `- [R1]` 格式。编号以 R 开头，跟随无前导零的正整数，不得重复 |
| `Design` | 有非空的设计说明。建议写明受影响的文件、数据流、兼容策略、异常与测试范围 |
| `Tasks` | 1～64 个 `- [ ] [R1]` 任务，每项含编号的正文最多 240 个字符。每项只标一个已有编号 |
| `Acceptance` | 一个 `baiji-cases` 代码块，内容为 1～64 个用例的 JSON 数组，整个代码块不超过 64 KiB |
| `Questions` | 可选。每行一个问题，最多 8 个。`/spec check` 查看，`/spec answer <回答>` 补充需求，解决后移除整个章节 |

每个用例必须含 `requirement`、`name`、`input`、`expected` 四个字段。名称单行且唯一，最多 96 个字符。拒绝未知字段、重复 JSON 键、同一需求的重复输入以及同一输入的矛盾期望。每条需求至少需要一项实施任务和一个验收用例。

结构检查能找出缺项、歧义和格式错误。设计是否符合用户真实意图、是否漏掉边界条件，仍需审阅。请保留项目原有测试和独立设计的验收数据。

## 3. 接入项目用例运行程序

事先在 `.baiji/verify.json` 中配置固定命令。下面假设项目使用 Python 自带的 unittest。

```json
{
  "commands": ["python3 -B -m unittest discover -s tests"],
  "spec_runner": "python3 -B runner.py"
}
```

`spec_runner` 和其他验证命令共用最多 12 条的总量限制。它只消费已批准的结构化规格。技术栈不限，接口约定如下。

1. Baiji 复核规格摘要和项目验证配置。用例先后顺序与文件一致。
2. 在项目工作目录执行经过审批的固定命令。标准输入只包含由各项 `input` 组成的 JSON 数组和换行。上面的示例会传入 `[[1,4,2],[2,4,2],[4,4,0],[2,4,3]]`。
3. 程序退出码必须为 0，标准输出应是单个完整的 JSON 数组，例如 `[true,true,true,false]`。调试信息可输出到标准错误。
4. Baiji 对比每一项的实际结果和期望值。数组长度相等时，首个错误会标明序号与需求编号，供模型核对实现。用例按批次判定，全部通过才计入通过个数。

项目根目录中的 `runner.py` 可以采用以下形式。

```python
import json
import sys
from api import allow

inputs = json.load(sys.stdin)
print(json.dumps([allow(*args) for args in inputs]))
```

用例数据不拼进命令参数，期望值也不通过标准输入传递。运行程序本身可以读取项目文件，仍需审查代码及其权限。用例输入、期望和规格文件不应包含凭证。即使常规测试成功，缺少 `spec_runner` 时，已批准的用例仍标记为未验证，CLI 请求验证时退出码为 3。

## 4. CLI 起草、审阅与批准

```bash
baiji -e "Capacity checks in core.py and api.py. Allow exact capacity and reject overbooking. Use [used,limit,requested] as the case input and a boolean output." --design --json
baiji spec check capacity-checks-in --json
```

上面第一条演示起草命令。实际文件名取自返回的 `task.spec_slug`，会话编号取自 `session_id`。文件写入仍受权限控制，无人值守模式默认拒绝需要确认的工具。需要逐项审批时请用 TUI。只在已审查、隔离的工作区使用 `--yes`，它会按原有规则自动批准允许的操作。

离线命令 `baiji spec check <规格名> --json` 不创建会话，不请求模型或运行项目命令。输出 `digest`、`coverage`、`tasks`、`cases` 和 `runner_configured`，不包含输入、期望值、运行命令或实现正文。检查结果有效后，审阅对应文件和运行程序，使用同一个会话与核对过的摘要执行。

```bash
baiji --session "$id" --approve-spec "$digest" \
  -e "按规格完成跨模块修改，补充回归测试，记录各项实施依据" \
  --continue-until-done --verify --json
```

- `--design` 仅用于新会话，不与只读模式、验证、接力和批准同时使用。只返回“已完成”而没有合法草稿时会报告 `design` 错误。
- 有待确认问题时 `--design` 和 `spec check` 返回 2。使用 `baiji --session <id> --clarify -e "回答"` 继续起草。具体流程见[澄清与纠错](adaptive-execution.md)。
- `--approve-spec` 要求显式指定 `--session` 和完整的 64 位十六进制摘要。文件发生变化、缺少有效草稿或重复批准时会报告 `spec_approval`。审批规格只确定实施范围，文件写入和验证仍使用原权限策略。
- CLI 结果含 `task.spec_phase` 和 `task.spec_slug`。`verification.cases_planned`、`cases_passed` 按用例计数，`checks[].spec_runner` 标记批量验证命令。`behavior_planned` 按带 JSON 断言的命令计数。历史评测同时核对用例证据和验证计划。桌面协议 2 的验证摘要使用 `casesPlanned`、`casesPassed`。
- 接力、重试、分支恢复和费用统计遵循原有规则。恢复已暂停的旧会话时，普通新问题不会自动携带之前规格的验收输入。

## 5. 复测与证据边界

```bash
cargo build --release --offline --locked -p baiji
python3 -B scripts/verify_delivery.py
```

[本地端到端脚本](../scripts/verify_delivery.py)使用临时 HOME、回环模型和真实 Python 验证程序。覆盖越界操作拒绝、空草稿、需求缺项、摘要失效、测试输入隔离、错误定位、自动修复、重新验证、缺失运行程序和终端交互。

另有单独启用的[真实模型用例](../tests/live_chatgpt.rs)，需要已登录 ChatGPT 的 Codex CLI 并消耗订阅额度。

```bash
BAIJI_LIVE_CHATGPT=1 cargo test --release --locked --offline -p baiji \
  --test live_chatgpt -- --ignored --nocapture --test-threads=1 design_and_deliver_a_feature
```

这个测试仅允许修改临时设计、两个 Python 模块和一个测试文件。测试程序在检查规格后代为批准该合成任务，只有预先固定的检查器可以运行。[独立检查器](../tests/live_quality/delivery.py)按受限语法解析模型生成的函数和测试断言，另外核对六组独立输入。它不会导入或直接执行模型生成的程序。

## 6. 本阶段验收记录

2026-12-30，macOS 本机。

| 范围 | 观察到的结果 |
|---|---|
| 真实智谱端到端 | 容量判断任务用 5 轮起草、3 轮实施。模型登记 2 项任务，生成 6 个规格用例并修改 2 个模块，另写 1 个测试文件。生成用例和 6 组独立输入均通过 |
| 异常与复测 | 首次端到端调用存在未完成操作。修正临时工作区路径别名校验后复跑，观察到模型一次写入失败，随后自行重试成功 |
| 其他真实接口 | 初始规划、恢复后拆分、依赖调序、显式继续目标 4 项通过。真实接口仅使用合成数据，不发送当前工程副本 |
| 本地集成 | 越界修改和 Shell 调用被拒绝。过期摘要和缺项在实施前被拒绝。受控错误触发自动修复，复查通过。缺少运行程序时返回未验证 |
| 工程副本 | 302 个 Rust 文件的隔离副本上，9 个工程任务均通过。四包项目的间接调用方检测到错误，修正后 4 项检查通过。故障和修复步骤由回环模型控制 |
| 工程与平台 | 工作区 28 组共 1,369 项通过，0 失败。默认忽略 30 项真实接口测试，其中本轮选跑 5 项。Release CLI 43 项通过。格式、Clippy、Rustdoc、构建、Linux musl 静态检查通过 |
| 长程与客户端 | 61 轮连续运行、18 次摘要、240 次稳定性请求，以及 TUI 和隔离 Pet Host 回归通过。未进行 Linux 运行时或完整 Pet.app 窗口验收 |

本次真实端到端用例覆盖了一个明确的双模块需求，验证了这条流程能够完成。它不足以推断其他语言、大型真实项目或模糊需求的自主交付成功率。
