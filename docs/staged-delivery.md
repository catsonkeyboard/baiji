# 跨模块分阶段交付

[开发路线](product-roadmap.md) · [结构化设计](autonomous-delivery.md) · [任务恢复](task-lifecycle.md) · [变更管理](changes-and-verification.md) · [历史评测](field-evaluation.md)

## 1. 什么时候用

当一项需求会修改公共接口、多个使用方和回归测试，且可以事先确定必须修改哪些文件时，使用分阶段规格。若实现范围仍在探索、多个阶段需要反复修改同一文件，建议先用普通 `/spec design` 细化方案。

下面以容量判断为例。核心模块计算边界，调用方传递申请量，报表模块展示状态，最后用跨模块测试验证一致性。

```text
/spec stages 修正容量边界。先改 core.py，再分别修改 api.py、report.py，最后在 check.py 覆盖两个调用方。验收输入是 [已用量, 上限, 申请量]，返回是否允许。
/spec show
/spec check
/spec approve
/progress
/continue
/verify last
```

逐条操作，先查看完整草稿，再决定是否批准。`/spec check` 显示按依赖排序的阶段、前置阶段和文件清单。`/progress` 显示当前阶段、已满足前置条件的阶段、待办编号及已审查文件数。自动接力关闭时，用 `/continue` 推进下一个阶段。原有暂停、终止、轮次预算、费用限制和文件审批仍生效。

## 2. 规格格式

在结构化规格中加入 `## Stages` 和一个 `baiji-stages` 代码块。以下是完整示例，可以保存为 `.baiji/specs/capacity.md` 并使用 `baiji spec check capacity --json` 离线检查。

````markdown
# Capacity

## Requirements
- [R1] 使用量加申请量小于或等于上限时允许申请。
- [R2] 接口原样传递申请量，超限时返回 false。
- [R3] 报表与核心计算共用同一判断规则。
- [R4] 回归测试覆盖接口和报表的一致性。

## Design
core.py 提供 fits。api.py 的 allow 和 report.py 的 label 调用 fits。
保持三个位置参数不变。check.py 用独立断言覆盖边界情况。

## Tasks
- [ ] [R1] 修改核心容量公式
- [ ] [R2] 更新接口调用
- [ ] [R3] 接入报表状态
- [ ] [R4] 添加跨模块回归断言

## Stages
```baiji-stages
[
  {"id":"core","requirements":["R1"],"files":["core.py"]},
  {"id":"api","depends_on":["core"],"requirements":["R2"],"files":["api.py"]},
  {"id":"report","depends_on":["core"],"requirements":["R3"],"files":["report.py"]},
  {"id":"tests","depends_on":["api","report"],"requirements":["R4"],"files":["check.py"]}
]
```

## Acceptance
```baiji-cases
[
  {"requirement":"R1","name":"exact","input":[2,4,2],"expected":true},
  {"requirement":"R2","name":"over","input":[2,4,3],"expected":false},
  {"requirement":"R3","name":"zero","input":[4,4,0],"expected":true},
  {"requirement":"R4","name":"below","input":[0,5,3],"expected":true}
]
```
````

| 字段 | 规则 |
|---|---|
| `id` | 1～48 个 ASCII 字母、数字、短横线或下划线，阶段间唯一 |
| `depends_on` | 已知阶段的 ID 数组。允许前向引用，省略时无依赖。禁止重复、自引用和循环 |
| `requirements` | 每阶段至少一个已定义需求，每条需求只分配给一个阶段。其实施任务和验收用例继续使用相同的需求 ID |
| `files` | 每阶段 1～16 个必须产生净修改的文件，整个设计不超过 64 个。相对路径最长 512 字节，禁止绝对路径、隐藏路径、父级跳转和通配符，不能跨阶段重复声明同一路径 |

支持 2～12 个阶段。解析器先按依赖排序，多个阶段同时就绪时按声明顺序选择一个。示例中的 api 和 report 都依赖 core，tests 同时等待两个使用方。每次只向一个阶段写入文件。只读子代理调查仍受角色、并发和预算限制。若使用分阶段起草模式，缺少阶段清单的草稿不能直接批准。

## 3. 推进与恢复

每次运行固定一个阶段。模型只能变更该阶段列出的文件，可以读取项目中的相关代码。实际允许的范围还受原有工作区策略约束。实施期间没有通用 Shell、外部写入工具或递归分派权限。验证命令走独立的审批流程。

模型请求中的 `edit` 和 `write` 只列出当前阶段文件。`todo` 只列出尚未完成的本阶段 ID，允许查看或更新。阶段关闭后只保留查看，收尾请求不再提供写入工具。后续的验证修复有单独的授权范围。若提前结束阶段，错误信息会列出缺少净修改的文件。

进入下一阶段时，系统在重新核对批准文档和已审查文件指纹后，给出最多 8 个直接依赖输出的相对路径和所属阶段。它们是只读线索。需要检查上游接口契约时可以按路径读取。写入范围与下游实际行为验证仍受原有约束。

1. 模型依据任务编号工作，写入前核对工具钩子处理后的路径、实际解析出的文件目标和预览内容。
2. 每项完成时，用 `todo update` 提交简短的单行依据。缺少依据、尝试修改下游任务或提前完成最后一项会得到反馈。完成说明由模型提供，需要结合真实检查结果判断。
3. 当阶段内每个文件都有通过审查的净修改，且对应任务全部完成，才激活下一阶段。重复写入原内容或恢复到最初内容都不构成净修改。
4. 当中间阶段的最后一批工具成功、待办均带依据完成且文件审查记录齐全时，运行时返回 `[Stage handoff]` 和阶段进度。没有自动接力时等待手动继续。最后一个阶段仍由模型作答。详见[交接行为](coding-efficiency.md)。
5. 已经通过审查的文件保存内容指纹，会话重启后根据已批准的规格重新解析文件，逐一核对。恢复时重新判断权限。已完成阶段不会因为重新打开会话而自动重放。
6. 全部阶段完成后，验证覆盖全部声明文件，包括先前进程修改过的文件。若配置了自动修复且检查失败，修复可以处理已批准的各阶段文件，仍不能越出文件清单。

处于已批准的分阶段规格时，不能直接用待办编辑或更换目标绕开阶段约束。需要改变范围时先核对工作区与现有成果，结束当前规格，再准备新的设计。未完成任务不会因退出规格而自动删除。

### 文件发生变化时

当已审查的文件被外部改动、删除或替换为链接，Baiji 在继续调用模型及验收前会重新核对。`/progress` 或 `baiji session summary "$id" --json` 可以看到受阻状态。`output_changed` 表示已经记录的交付证据与当前文件或规格不再一致。

先查看 `/changes` 或 Git 差异，保留用户与其他工具的改动。需要接受新内容时重新审阅并调整设计。不要为恢复进度直接覆盖外部修改。以前导出的报告是当时的记录，离线 `eval` 不会访问工作区重新验证历史文件。

## 4. 写入前自动审查

本地审查使用已经准备好的修改快照，不额外请求模型，也不会自动把差异发给其他供应商。

- **写入范围**。校验原始工作区边界、当前阶段允许的相对路径和实际目标。拒绝未列入计划、通过链接改写目标、空白输出和超过 1 MiB 的文件。
- **常见问题**。对比修改前后的行，识别新增的冲突标记、常见未实现占位、调试断点和部分禁用测试的标记。已有相同行不重复计为新增问题。
- **语法检查**。Rust、Python、JavaScript、TypeScript、TSX、Java 和 Go 使用项目已有的 Tree-sitter 解析器。新增的语法错误数量超过原文件时，返回位置供模型修正。其他文件继续应用范围和文本检查。
- **批量修改**。同一批次的关联编辑先逐个准备和检查。预检失败时不会写入该组的第一个文件。正式写入仍可能受文件系统错误影响，应复查实际结果。

这类检查有明确边界。文本规则可能误判，原有语法错误被另一处错误替换时，错误总数可能不变。运行时行为、跨文件类型兼容、权限和业务约束需要相应测试。需要额外语义审查时，可另行使用已有的代码审查和独立复核流程。

## 5. 交付前验证

在项目开始前审阅 `.baiji/verify.json`。下例中的 `check.py` 覆盖两个消费者，`runner.py` 按[规格用例协议](autonomous-delivery.md)从标准输入读取用例，向标准输出返回结果数组。

```json
{
  "commands": ["python3 -B check.py"],
  "spec_runner": "python3 -B runner.py"
}
```

建议把至少一组关键断言维护在独立的已审查测试中。严格评测可以检查普通命令和用例运行程序是否都成功，但无法自动证明前者的测试质量或作者独立性。

### CLI 和持续集成

```bash
baiji -e "Capacity delivery across core, API and reporting" --design --stages --json
baiji spec check "$slug" --json
baiji --session "$id" --approve-spec "$digest" -e "按批准的阶段实施并记录每项依据" \
  --continue-until-done --verify --json --output delivery.json
baiji eval capacity=delivery.json --require-delivery --json
```

`slug` 和 `id` 分别取起草结果的 `task.spec_slug` 与 `session_id`。审批前打开文件审阅全部内容，`digest` 使用离线检查返回的摘要。示例省略了自动批准开关，需要逐项确认时使用 TUI。无人值守默认拒绝需要确认的工具，只有在已审查并隔离的环境中才考虑 `--yes`。

`task.delivery` 提供 `current`、`ready`、`completed`、`total`、`reviewed_files` 和 `planned_files`。桌面协议 2 的嵌套字段使用 `reviewedFiles` 和 `plannedFiles`。这些数量描述实际文件和阶段的进度，不表示测试已经通过。

`--require-delivery` 同时要求原行为验收通过、全部阶段完成、全部计划文件有审查记录、规格用例通过，并有至少一项成功的非 `spec_runner` 检查。结果见 `meets_delivery_gate` 和 `models[].delivery_verified`。缺少证据或存在待复核项时退出码为 3。可叠加 `--baseline` 和 `--fail-on-regression`，退化或不可比时优先返回 4。变更已批准的规格内容会改变计划标识，应重新核对历史可比性。

## 6. 复测

```bash
cargo build --offline --locked --release -p baiji
python3 -B scripts/verify_stages.py
```

[隔离回归](../scripts/verify_stages.py)创建四模块项目，以受控模型注入失败，实际执行 Python 检查、跨进程恢复、终端操作和离线交付判定。以下[ChatGPT 实测](../tests/live_chatgpt.rs)使用单独的合成任务，需要已登录 ChatGPT 的 Codex CLI 并消耗配额。

```bash
BAIJI_LIVE_CHATGPT=1 cargo test --offline --locked --release -p baiji \
  --test live_chatgpt -- --ignored --nocapture --test-threads=1 staged_delivery_respects
```

真实模型负责起草、修改两个模块并生成测试文件。测试程序在限定文件范围内核对规格并批准，通过现有自动接力策略驱动三个阶段。固定检查器仅解析受限表达式和断言，不导入或直接执行模型生成的代码。

## 7. 本阶段验收记录

2026-12-30，macOS 本机。真实智谱 Coding 接口对同一合成需求执行了两次，第二次使用包含语法检查和恢复复核的最终版本。

| 实测 | 起草轮数 | 实施轮数 | 阶段完成 | 已审查文件 | 规格用例 | 独立输入 |
|---|---:|---:|---:|---:|---:|---:|
| 首次 | 3 | 12 | 3/3 | 3 | 3/3 | 6/6 |
| 最终复测 | 4 | 20 | 3/3 | 3 | 3/3 | 6/6 |

两次均由模型生成规格、修改核心模块和接口并补充测试。第二次记录到 3 次编辑失败，随后发生回读和成功修改，最终通过。日志只记录操作种类和状态，不能由此确定每次编辑失败的具体原因。两次运行仅验证这一项任务的执行能力，无法据此推断其他项目上的成功率。

| 范围 | 验收结果 |
|---|---|
| 四阶段项目 | 正确排序乱序依赖。跨阶段批量写入、跳过前置工作、空完成说明、冲突标记和错误语法均被拦截。检查文件有外部变化时，在下一次模型请求前停止 |
| 跨进程接力 | 核对并恢复预期内容后，接续剩余三个阶段。两个消费者、常规命令和四个规格用例通过。再次改变已验证的文件后，会话摘要显示受阻 |
| 交付验收 | 正常结果通过。审查记录不全、仅运行规格用例而缺少额外项目检查时，严格模式返回 3 |
| 语法与终端 | Rust、Python、TypeScript、JavaScript、Java、Go 的正确与错误代码均有测试。真实伪终端核对阶段清单和文件范围 |
| 工程回归 | 303 个 Rust 文件的隔离副本上完成 9 个工程任务，其中 8 个包含预设故障和修复。另有四包依赖回归、61 轮连续使用及 240 次稳定性运行 |
| 构建与平台 | 工作区 28 组、1,373 项通过、0 项失败。31 项真实接口测试默认忽略，本次选跑其中 1 项两次。Release CLI 43 项通过。格式、Clippy、Rustdoc、工作区构建和 Linux musl 静态检查通过 |

首次增加语法错误注入时，测试脚本连续生成四次失败，触发运行时的无进展保护。脚本改为先回读真实文件再提出修正，未提高运行时阈值。回环模型承担故障注入和固定回归动作。桌面端覆盖隔离 Pet Host 与协议，未验收完整 Pet.app 窗口或 Linux 运行时。
