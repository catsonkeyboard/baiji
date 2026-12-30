# 真实工程任务评测与自主编码

[产品路线](product-roadmap.md) · [质量评测](coding-quality.md) · [长任务控制](task-lifecycle.md) · [验证与修复](changes-and-verification.md)

## 1. 把一个过大的步骤拆开

假设已有待办 #9“升级计价接口并同步结算调用方”，#13 是独立的整体验收。发现还需先处理接口兼容性时，在 TUI 中执行下面的命令。

```text
/todo split 9 保持旧接口兼容 | 修改结算调用方
/progress
/continue
```

手动拆分会保存并暂停。若原最大编号是 13，新增 #14 和 #15 插在 #9 前，保留原任务编号、内容、备注及 #13。`/progress` 显示当前子项和父任务。明确继续时先执行未完成的子项。子项完成后还要核对父项的整体结果，最后执行原验收项。

普通执行期间，模型可以使用相同的 `todo` 工具完成拆解。工具调用参数如下。

```json
{
  "action": "split",
  "id": 9,
  "steps": ["保持旧接口兼容", "修改结算调用方"]
}
```

- 只拆分尚未完成的顶层任务，支持 2～8 个不同的单行步骤，每步 1～240 个字符。禁止嵌套拆分和重复已有任务名称。相同请求重放会返回已有清单，避免在恢复时多建一组。
- 子项全部完成之前，不能把父项设为进行中、已完成或下一优先项。`replan` 必须把所有未完成子项排在对应父项前。模型不能直接清空尚未收尾的拆分任务。
- 用户明确执行 `/todo remove` 删除父项时，保留原子项并解除关联。手动修改清单会使先前的验证结果失效。
- 只读规划、规格流程和已终止任务限制拆分。模型不能在历史任务暂停时擅自拆分。用户可在普通任务暂停时手动调整，再明确继续。拆分本身不重置接力预算。
- 关系随 `Todo` 记录写入同一个会话。旧记录未包含 `parent_id` 时按顶层任务读取。CLI 的 `task.next_id`、`task.next_parent_id` 和桌面协议 2 的 `nextId`、`nextParentId` 可展示下一项及其所属父任务。

## 2. 在跨包重构前查看受影响的检查

```bash
baiji --verify-plan --changed crates/baiji-context/src/budget.rs
baiji --verify-plan --changed crates/baiji-context/tests/example.rs --json
baiji --verify-plan --changed crates/baiji-context/src/lib.rs --changed crates/baiji-app/src/run.rs
```

`--changed` 必须配合 `--verify-plan`，可以重复传入最多 128 个工作区相对路径。此命令不执行 Cargo、项目脚本或模型请求，也不会改变下一次真实执行的检查范围。省略路径会得到完整计划。JSON 提供项目类型、是否为自定义计划和检查清单，自定义命令文本为 `null`。

Rust 工作区中，修改共享实现会沿本地路径依赖关系查找直接和间接使用方。对选中的包按格式、编译、Clippy、测试的顺序执行四组 Cargo 命令。只修改成员包 `tests/`、`examples/`、`benches/` 中的内容时，默认只选相应成员包。修改清单、影响整个工作区或无法安全确定范围时保留完整检查。

- 解析工作区清单，不调用 `cargo metadata`。支持显式成员路径和最后一级 `crates/*` 形式的目录匹配，考虑本地依赖别名、工作区继承、构建依赖、开发依赖和目标平台依赖。
- 目录通配最多检查 1,024 个条目，最多 256 个成员，成员清单合计最多 4 MiB，增量计划最多选择 32 个包。复杂通配、排除配置、依赖替换或超过限制时回退完整工作区验证。
- 运行时采用当前任务的变更记录。已有 `.baiji/verify.json` 优先，仍可显式配置 `depends_on` 和行为断言。非 Cargo 的跨语言依赖、运行时加载和生成代码仍需靠项目测试或完整验证覆盖。
- 自动修复扩大检查范围时可保留原有包并追加消费者。不能通过移除原有包、替换 JSON 断言或减少检查次数来获得通过结果。

## 3. 让自动修复先核对失败位置

失败时，CLI 和 TUI 会尝试显示一个工作区源码位置，例如 `crates/baiji-context/src/budget.rs:43:24`。结构化结果中查看 `verification.checks[].location`。该字段包含 `path`、`line`、`column`，无法定位时为 `null`。可在 `verification_history` 中追溯修复前的失败。

识别 Rust 编译器箭头、panic、Python traceback、TypeScript、Java/Maven 和常见 Node.js 调用栈。Python 优先选择最内层的有效工作区栈帧。运行时异常可以归为 `runtime`，与编译失败、测试失败、业务断言、环境及权限错误分开处理。

位置来自工具输出。解析时限制候选数量，并核对工作区边界、文件类型、链接和敏感路径。不会仅凭日志附加文件内容或自动执行日志中的命令。启用自动修复后，候选位置进入当次修复提示，供模型回查代码。位置可能指向断言或调用方，不能直接据此认定故障根因。未命中、输出截断、路径含空格或非标准格式时，仍需查看原始检查结果。

## 4. 保存评测快照，检查后续变化

```bash
baiji eval capacity=before.json --json > baseline.json
baiji eval capacity=after.json --baseline baseline.json --fail-on-regression
baiji eval capacity=after.json --baseline older.json --baseline baseline.json \
  --max-token-growth 15 --max-time-growth 25 --fail-on-regression --require-behavior --json
```

`before.json` 和 `after.json` 是独立执行保留的 CLI 结果。`--baseline` 接受过去用 `baiji eval --json` 导出的评测报告，按从早到晚的顺序传入，最多 12 份。不会隐式读取个人会话或在项目中创建历史数据库。每份基线上限 4 MiB，累计上限 64 MiB。

`history.cases` 按供应商、最终主模型和用例名分组。`points` 的最后一项是本次结果，之前各项依次对应输入的历史报告。早期缺失的数据点为 `null`。每个点记录运行数、验证通过数、首次通过数、行为通过数、待复核数、Token 总量、耗时中位数和计划标识。统计来自样本明细。

严格检查使用**最近一份基线与本次结果**，更早的点用于查看趋势。比较前先检查用例是否齐全、重复次数和验证计划是否相同。旧报告没有样本级 `plan_id` 时可以查看数值，但当前对照组无法通过可比性检查。请在升级后先导出一次新基线。

| 检查 | 判定 |
|---|---|
| 功能退化 | 同一组的验证通过数、首次通过数或行为通过数下降，或待复核数上升 |
| `--max-token-growth 15` | Token 总量增长超过 15% 时标记。估算次数或仅主模型口径的次数改变时标记不可比 |
| `--max-time-growth 25` | 耗时中位数增长超过 25% 时标记，恰好达到阈值仍通过 |
| `history.comparable` | 最近两组没有缺项、次数或计划不一致等问题 |
| `history.regressed` | 任一组出现功能退化或超出已启用的资源阈值 |
| `--fail-on-regression` | 缺少可比证据或出现退化时返回退出码 4。未附此选项时仅报告差异 |

资源阈值使用非负整数百分比，默认不设置。没有基线时不能指定退化检查。参数错误或无效输入返回 1，原有 `--require-behavior` 验收不通过返回 3。两个门槛同时不满足时先返回 4。仅检查退化并不要求所有任务通过，建议在 CI 中同时启用行为验收。

为保证结果可解释，应固定源码起点、任务描述、测试、模型、路由、审批和预算。检查计划标识不包含测试文件正文。运行时间还受硬件、缓存和并行负载影响，建议在同一环境重复测量。

## 5. 复跑工程任务集

```bash
cargo build --release --offline --locked -p baiji
python3 -B scripts/verify_field.py --results "${TMPDIR:-.}/baiji-field-run"
```

[专项脚本](../scripts/verify_field.py)需要 Unix、Python 3、Rust 工具链、rustfmt、Clippy 和本地 Cargo 缓存。指定的结果目录必须是新目录，存放 10 份独立 CLI 结果和 `report.json`。省略 `--results` 时使用临时目录。也可通过 `scripts/acceptance.py --field` 加入综合验收。

**真实源码副本**使用单独的 HOME、构建目录、工作区和本地回环模型。脚本先在两个真实 crate 的源码中按预设步骤引入故障，再通过 Baiji 的修复循环操作文件。每项恢复后核对源文件与原始版本一致，并执行独立的 Rust 测试和 JSON 行为检查。

| 用例 | 关注点 |
|---|---|
| `turn-boundary` | 保留轮次为零时仍保留最后一轮 |
| `token-rounding` | 混合 ASCII 和中文时的 Token 估算 |
| `context-floor` | 小窗口的最小上下文预算 |
| `reserve` | 运行中上下文比例与输出预留 |
| `stale-anchor` | 上报用量的锚点恰好落在消息末尾 |
| `thinking` | 高思考等级对应的预算 |
| `tool-status` | 超时和一般失败的状态区分 |
| `compiler` | 找不到类型时定位编译器诊断 |
| `move-api` | 暂停后继续、父子任务顺序、跨文件 API 改名和兼容导出，使用[调用方基线](coding-core.md)检查旧调用是否迁移 |
| `stream-estimate` | 分页定位、校验版本、跨三个文件新增分块估算接口，编译并检查跨片段舍入。详见[效率评测](coding-efficiency.md) |

**独立四包工程**在基础包引入边界错误，仅在间接消费者的测试中暴露。另一个无关包包含故意设置的编译错误，用于检查增量计划是否准确排除它。这项测试单独验收，不混入要求 JSON 行为断言的 10 个样本。

**证据范围**　回环模型的故障注入和修复动作是固定的。该任务集检验调度、文件操作、诊断、恢复与回归检查是否可靠。真实模型自主拆解、调序和编码由隔离的[智谱接口测试](live-integration.md)另行验证。两组数据不能合并为真实模型在任意工程上的自主修复成功率。

## 6. 本阶段验收记录

2026-12-30，macOS 本机。以下结果按执行方式区分。

| 范围 | 实测结果 |
|---|---|
| 真实源码副本和可控模型 | 在 301 个 Rust 文件的隔离副本上完成 9 个任务。8 个预设故障各修复一次，跨文件改名首次正式验证通过。9 项的独立行为断言全部通过 |
| 历史退化 | 同一任务集生成三轮报告，对比最近两轮未发现功能退化。模拟少一项用例或降低验证通过次数时，严格检查均返回 4 |
| 真实 Cargo 依赖验证 | 四包项目的最后一项测试在间接调用方失败。保留调用方测试，修正共享实现后 4/4 通过。无关包包含编译失败标记，确认未加入本次计划 |
| 诊断定位 | 缺失类型定位到 `crates/baiji-context/src/budget.rs` 第 43 行。测试失败指向隔离测试断言。Python 异常返回最内层工程栈帧，附加静态样例覆盖 Java、TypeScript 和 Node.js |
| 真实智谱接口 | 另行选跑 6 项通过。覆盖恢复后自主拆分、重新排序、目标恢复、间接测试定位、连续工单与合成的双文件编码。没有向真实模型发送工程源码副本 |
| 工程回归 | 工作区 28 组、1,364 项通过，0 项失败，另有 29 项真实接口测试默认忽略。Release CLI 42 项通过。连续 61 轮产生 18 次摘要，稳定性测试完成 240 次运行 |
| 平台检查 | 格式、Clippy、Rustdoc、构建、Linux x86-64 musl 静态检查及隔离 Pet Host 通过。未运行 Linux 实例或完整 Pet.app 窗口 |

上述历史对比使用同一工作区下的多轮执行来验证统计逻辑，未比较多个正式发行版。未设置资源退化阈值时，耗时与 Token 变化仅供观察。
