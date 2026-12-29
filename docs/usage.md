# 阶段 27 · 使用量与成本统计

[开发路线](product-roadmap.md) · [配置中心](settings-center.md) · [命令导航](commands-and-btw.md) · [自动化输出](cli-automation.md) · [模型路由](model-routing.md) · [验收](live-integration.md)

## 从用量面板开始

按 **F9** 或输入 `/usage`。默认显示当前项目在本月的统计，以及当前终端的上下文、工具调用、自动接力和消息数量快照。查询在本机进行，不请求模型，不写入提示历史。

| 快捷键 | 命令 | 查看内容 |
|---|---|---|
| 1 | `/usage summary` | 当前筛选范围的总量、费用、缓存和压缩节省量 |
| 2 | `/usage session` | 按会话编号分组，恢复同一会话后继续累计 |
| 3 | `/usage project` | 显式查看全部项目，按项目标识分组 |
| 4 | `/usage model` | 按供应商和模型组合分组，避免同名模型混算 |
| 5 | `/usage vendor` | 按实际供应商分组 |
| 6 | `/usage date` | 按 UTC 日期倒序展示 |
| 7 | `/usage source` | 区分主任务、子代理、摘要等调用来源 |
| 8 | `/usage budget` | 查看当前日、月预算，阈值和预警状态 |

Tab 或 ←→ 切换视图。↑↓ 选择分组，Home 和 End 定位首尾，PgUp 和 PgDn 滚动详情。按 F5 重新读取账本，Esc 关闭。任务执行中可以查看已完成的记录。

- 按 `t` 查看今天，`w` 查看含今天在内的近 7 天，`m` 查看本月，`a` 查看全部日期。也可直接输入 `/usage model week`、`/usage date all`。
- 按 `c` 在当前会话和当前项目之间切换。按 `p` 切换当前项目与全部项目，退出会话筛选。切到项目分组会展开全部项目。面板标题始终显示当前范围。
- 选择历史日期时，预算区仍显示当前 UTC 日、月的消耗。日期、模型、供应商和会话筛选只影响报表，不改变预算的计算范围。

## 配置价格与预算

在 `/settings usage` 中修改，或在 `~/.baiji/config.json` 中加入 `usage`。只有全局配置生效。保存后在新启动的 Baiji 中生效。项目配置无法覆盖记录开关、价格、币种和预算。

下面的数字是**演示值**，请按实际合同或账单填入对应的模型 ID 和单价。默认没有预设价格。对于订阅制套餐，若没有合适的按量折算规则，可以只设置 Token 预算。

```json
{
  "usage": {
    "enabled": true,
    "currency": "CNY",
    "prices": [
      {
        "vendor": "glm",
        "model": "example-model",
        "input": 2,
        "output": 4,
        "cache_read": 0.5,
        "cache_write": 3
      }
    ],
    "budget_scope": "project",
    "warn_percent": 80,
    "daily_tokens": 100000,
    "monthly_tokens": 2000000,
    "daily_cost": 5,
    "monthly_cost": 80
  }
}
```

| 字段 | 默认值 | 规则 |
|---|---|---|
| `enabled` | `true` | 记录新的本地用量。`BAIJI_USAGE=off` 可临时停止记录 |
| `currency` | `CNY` | 三位大写货币代码。同一套价格使用同一币种，不自动换汇 |
| `prices` | `[]` | 按供应商和模型 ID 精确匹配。供应商别名归一化，重复条目会被拒绝 |
| `input`、`output` | 必填 | 每百万普通输入、输出 Token 的价格 |
| `cache_read`、`cache_write` | 省略 | 每百万缓存读取、写入 Token 的价格。省略时按普通输入价格估算 |
| `budget_scope` | `project` | `project` 对各项目分别计算，`all` 合并本机全部项目 |
| `warn_percent` | `80` | 1～100 的整数，到达阈值时预警 |
| `daily_tokens`、`monthly_tokens` | `0` | 当天、当月累计输入与输出 Token 的预算，0 关闭对应预算 |
| `daily_cost`、`monthly_cost` | `0` | 按所选币种累计估算费用，0 关闭对应预算 |

单价和费用预算支持 0～1,000,000，最多六位小数。价格表最多 1,024 项。价格可以显式设置为 0。未填写的模型会计入 Token 和未计价请求数量。系统按请求完成时的价格保存估算金额，调整价格不会回算历史。切换币种后，历史其他币种的请求会计入未计价数量。

### 如何核对费用

供应商适配器已把缓存命中和写入统一计入总输入。先从总输入减去缓存读取与写入，得到普通输入。分别按四种价格计算后相加，再除以一百万。

例如一次请求的总输入为 1,000，其中缓存读取 600、缓存写入 150，输出 250。使用上面的演示单价，费用为 `(250 × 2 + 600 × 0.5 + 150 × 3 + 250 × 4) / 1000000 = 0.00225 CNY`。

只要存在未计价请求，面板就会提示统计不完整。`≥` 表示仅含可计价部分。完全没有可计价请求时，费用显示为 `—`，JSON 中 `estimated_cost` 为 `null`。不会用零费用代替未知价格。费用不覆盖套餐、阶梯定价、折扣、税费或其他外部服务费用。

## 预算提示

预算监控是提醒机制。达到预算后，当前任务仍会继续。需要硬限制时可在全局配置中另设 `policy.max_task_tokens` 和 `routing.max_requests_per_task`。前者限制单次主任务的 Token，后者限制共享路由的实际请求次数。`policy.max_subagent_tokens` 另设[子代理共享额度](large-project-collaboration.md)，默认关闭。详见[模型路由](model-routing.md)。

| 级别 | 含义 |
|---|---|
| `normal` | 已知消耗低于预警阈值 |
| `warning` | 达到预警阈值，尚未达到预算 |
| `exceeded` | 已知消耗达到或超过预算 |
| `incomplete` | 记录不完整，或费用预算包含未计价请求，无法确认实际剩余额度 |

当已知消耗已触发预警，同时存在缺失数据时，仍显示相应预警级别，并通过 `incomplete: true` 标明缺口。TUI 对同一预算周期、指标和级别只提示一次。普通一次性命令将预警写入 stderr。JSON 模式在终结对象的 `accounting.budgets` 中给出状态。

## 离线 CLI

```bash
baiji usage
baiji usage budget --json
baiji usage model --period week
baiji usage date --from 2026-12-01 --to 2026-12-15 --json
baiji usage session --session SESSION_ID --period all
baiji usage project --period month
baiji usage source --vendor glm --model example-model --all-projects
baiji -C ../backend usage vendor --json
```

查询无需凭证，不创建配置、会话或账本。`--period` 支持 `today`、`week`、`month` 和 `all`。`--from` 和 `--to` 都包含指定当天，不与 `--period` 混用。只填起始日时截止到今天，只填结束日时从最早记录开始。日期使用 UTC。

默认只查询当前项目。`project` 分组或 `--all-projects` 显式查看所有项目。`--session`、`--vendor` 和 `--model` 可以组合使用。日期分组按时间倒序，其他分组按 Token 从高到低排列。明细最多显示 500 组，`omitted` 表示省略的组数，总计仍覆盖全部匹配记录。

## 如何理解统计结果

- **请求与 Token**　每次完成的模型响应计一次，包含工具循环中的每轮响应。按供应商上报的累计值结算，同一条流里重复的用量块不会重复累计。缺少上报时按消息、工具调用和回答等内容估算，`estimated_requests` 标记估算次数。没有完成响应的重试、取消、断流和超时可能产生未在本地计入的费用。
- **来源**　`main` 包含主任务、续跑和修复，`subagent` 为独立子代理，`summary` 为模型生成的上下文摘要，`side` 为临时问答，`review` 为代码审查和提交建议。`verification` 与 `external` 记录对应工具行为。配置向导与供应商管理中的模型探测不纳入会话用量。外部代理自身产生的供应商费用不可见。
- **工具**　`tool_calls` 是工具调用次数，`failed_tools` 包含失败、拒绝或取消的调用。父代理分派的 `task` 和子代理自己的工具分别计入相应来源。工具次数不等于模型请求次数。
- **节省量**　`bytes_saved` 和 `tool_tokens_saved` 描述工具压缩、截断前后的差值。`context_tokens_saved` 是旧工具结果替换、摘要及运行中精简减少的上下文估算量。两类指标帮助判断压缩效果，不从实际用量中再次扣除，也不折算为实际退款。
- **结构化输出**　`baiji -e ... --json` 和 `--stream-json` 保留原有主任务 `usage` 与独立 `subagents`。启用本地记录时，终结对象还提供 `accounting.totals`，它汇总该次进程调用内已观测到的各来源。不要把三者相加。详见 [CLI 输出约定](cli-automation.md) 和 [JSON Schema](cli-output.schema.json)。

## 数据与隐私

每天的记录保存在 `~/.baiji/usage/YYYY-MM-DD.jsonl`。包含项目标识、会话 ID、供应商、模型、来源、计数与计价结果。项目标识含目录名及路径摘要，模型名和项目名仍可能敏感。记录不保存提示词、文件正文、模型回答、思考文本、工具参数、凭证或网关地址。Unix 新建账本文件权限为 `0600`。

关闭记录会停止新增数据，既有记录仍可查询。旧会话没有逐次计价和实际路由信息，系统不会根据旧对话猜测或补记。已生成的文件不会自动清理。查询跳过无法解析的记录并通过 `skipped` 提示。保存失败时任务仍可完成，`dropped_records` 表示本次运行未保存的记录数。预算无法读取时 `budget_unavailable` 为真。

[用量统计实现](../crates/baiji-app/src/usage/mod.rs) · [价格与预算配置](../crates/baiji-app/src/usage/settings.rs) · [隔离验收](../scripts/verify_usage.py) · [集成测试说明](live-integration.md)
