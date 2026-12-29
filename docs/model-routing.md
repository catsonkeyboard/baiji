# 阶段 20 · 模型路由与故障切换

[开发路线](product-roadmap.md) · [供应商配置](model-profiles.md) · [配置中心](settings-center.md) · [图片输入](image-input.md) · [CLI 自动化](cli-automation.md) · [集成验收](live-integration.md)

## 1. 先选任务类型

在 TUI 输入 `/route` 查看当前会话的任务类型、各条路线、输出上限、冷却状态和最近请求统计。没有设置专用路由时，Baiji 沿用原来的模型与重试规则。仅打开面板或查看路由不会发起模型请求。

| 目的 | TUI | 一次性 CLI |
|---|---|---|
| 日常问答 | `/route chat` | `baiji -e "解释这段错误" --route chat` |
| 编码 | `/route coding` | `baiji -e "修复测试失败" --route coding` |
| 架构分析 | `/route architecture` | `baiji -e "分析模块边界" --route architecture --plan` |
| 恢复默认选择 | `/route auto` | 省略 `--route` |
| 识别图片 | 普通消息内引用 `@screen.png` | `baiji -e "解释界面" --image screen.png` |

TUI 选择只在当前终端中有效，后续对话沿用，直到调整或恢复自动选择。它不会改全局文件。自动选择依据请求入口和计划模式，不分析问题文本。只读权限由 `/plan` 或 `--plan` 控制，选择架构模型本身不限制工具。

## 2. 配置主模型和备用模型

路由从全局 `~/.baiji/config.json` 的 `routing` 字段读取。也可使用 `/settings routing` 逐项编辑，按 `y` 确认后重启终端。项目 `./.baiji/config.json` 无法设置路由或开放跨供应商权限。现有配置不需要迁移。

下面是同一厂商内的示例。先在 `/models` 核对实际模型 ID 和授权范围，再替换示例名称。将 `routing` 合并到已有全局文件，保留原有厂商和凭证。使用 `/settings routing.routes` 时只输入下方 `routes` 对应的对象。

```json
{
  "routing": {
    "default_task": "coding",
    "allow_cross_provider": false,
    "max_requests_per_task": 12,
    "max_output_tokens": 4096,
    "first_response_timeout_secs": 30,
    "cooldown_secs": 60,
    "routes": {
      "chat": {
        "primary": {"model": "quick-chat"},
        "max_output_tokens": 1024
      },
      "coding": {
        "primary": {"model": "code-main"},
        "fallbacks": [{"model": "code-backup"}]
      },
      "architecture": {"primary": {"model": "analysis"}},
      "vision": {"primary": {"model": "image-reader"}},
      "summary": {"primary": {"model": "quick-chat"}},
      "subagent": {"primary": {"model": "code-worker"}},
      "review": {"primary": {"model": "code-reviewer"}}
    }
  }
}
```

| 任务 | 触发方式 | 未指定专用主模型时 |
|---|---|---|
| `chat` | 显式选择、临时问答 `/btw` | 当前模型 |
| `coding` | 默认普通对话、显式选择 | 当前模型 |
| `architecture` | 自动选择下的计划模式、显式选择 | 当前模型 |
| `vision` | 带图请求 | 当前配置的 `vision_model`。缺失时须指定模型 |
| `summary` | 开启 `llm_compaction` 后的历史摘要 | 当前配置的模型。摘要请求失败时仍可使用本地确定性摘要 |
| `subagent` | `task` 工具 | 未设置此规则时依次使用[会话角色模型](subagents.md)、角色文件模型或继承模型。设置全局子代理规则后由该规则统一选择 |
| `review` | `/review`、`/commit` 和提交拆分分析 | 当前模型。沿用原来的补丁预览和确认流程 |

每条规则都可以省略 `primary`，只指定 `fallbacks` 或 `max_output_tokens`。备用目标按书写顺序尝试，最多三个。目标包含 `model`、`profile` 或两者。只给 `model` 时沿用当前厂商、端点和凭证。只给 `profile` 时使用该配置的对话模型或端点默认模型。为视觉任务选用其他配置时，建议同时明确填写支持图片的 `model`。

## 3. 跨供应商授权

**默认关闭。** 自动访问另一套命名配置，即便它使用相同厂商，也需要在全局主动开启 `routing.allow_cross_provider`。未授权、配置不存在或凭证不可用时会拒绝加载相应规则。使用当前配置时，由模型名自动产生的来源变化也要通过授权检查。不同目标各自解析协议、网关和凭证，绝不把当前配置的密钥当作备用网关的默认密钥。

如需将已保存的 `lab` 作为最后一项备用目标，先用 `/models show lab` 核对目的地和凭证，明确允许传输后再将全局开关设为 `true`。对应的 `coding` 规则可写成下面这样。

```json
{
  "primary": {"model": "code-main"},
  "fallbacks": [
    {"model": "code-backup"},
    {"profile": "lab", "model": "lab-code"}
  ]
}
```

启用后，符合规则的请求可能把当前任务的消息、历史、工作区引用、工具结果、图片或所选补丁发送到备用供应商。切换时剔除原目标专用的推理块、签名和密文。若要撤销，先移除指向其他配置的规则，再关闭开关并重启。避免在未确认数据处理范围的供应商间切换。更换或移除被规则引用的配置前请先更新规则。

### 临时覆盖

- CLI `--model` 固定本次主任务模型，跳过主任务的自动切换。它不能与 `--route` 同用。`--image` 自动选择视觉路线，也不能与 `--route` 同用。
- TUI 图片预览中按 `m`，可在当前活动配置内固定本次视觉模型。清空后恢复默认选择。
- 显式模型选择仍受请求和输出预算约束。摘要、子代理及审查拥有各自的规则。已有 `/model`、`/models` 改变活动配置，明确写在全局任务规则里的模型仍然优先。
- 一次任务中的后续工具轮次、自动接力和修复共享任务选择与请求额度。新任务重新计算。故障切换不会把备用模型写入全局配置。

## 4. 什么情况下切换

| 情况 | 处理 |
|---|---|
| 首个有效输出之前的 HTTP 429、408、409、425、服务端 5xx、连接异常、超时 | 在有备用目标时标记当前目标冷却，顺序尝试下一目标 |
| 认证失败、权限拒绝、普通参数错误 | 直接报告失败，不将请求转发到备用目标 |
| 已接收正文、推理片段或工具调用后断流 | 配置了备用目标的请求终止本次响应，不在其他模型上重放或拼接内容 |
| 用户取消 | 取消本地等待，不启动下一目标。已经发出的请求仍可能在服务端执行 |
| 全部目标都在冷却 | 本次快速失败，不额外发出探测请求。冷却结束后由后续正常请求重新尝试主模型 |
| 无备用目标 | 保留运行时原来的 `retry` 退避与重试流程 |

有多目标的路线每次请求最多尝试各目标一次，避免与普通重试相乘。等价目标去重。冷却只存于当前进程，按实际厂商、地址、协议、模型和凭证区分。不同 CLI 进程没有共享冷却记录。服务端 `Retry-After` 可以延长冷却，最长一小时。

## 5. 控制调用成本

| 字段 | 默认值 | 作用 |
|---|---:|---|
| `routing.max_requests_per_task` | 0 | 单任务物理模型请求上限。失败尝试、重试、备用请求、任务内摘要和并发子代理都计数。0 不限制 |
| `routing.max_output_tokens` | null | 对所有路由请求限制单次输出 Token |
| `routing.routes.<task>.max_output_tokens` | 未设置 | 限定某类任务，与全局上限和模型限制取较小值 |
| `routing.first_response_timeout_secs` | 0 | 单个目标等待首个有效输出的时间。非流式摘要等待完整响应。可设 1～600 秒，0 沿用供应商客户端超时 |
| `routing.cooldown_secs` | 60 | 冷却秒数，范围 0～3600。0 关闭冷却 |
| `policy.max_task_tokens` | 0 | 既有任务 Token 预算，与请求次数限制配合使用 |

主任务和子代理在发出请求之前原子扣减额度。耗尽时不会再启动下一目标，主请求错误码为 `request_budget`。独立的临时问答和补丁分析各自使用新的请求额度。模型列表、连接测试和其他显式管理操作不计入任务额度。为兼容较小的备用模型，会话按候选窗口和输出限制的较小值准备上下文。如果 Anthropic 的扩展思考预算会抬高输出上限，该请求关闭扩展思考。

这些限制控制请求次数及输出量。供应商实际费用仍可能包含图片、缓存、失败尝试或中断前的计算，Baiji 不按货币金额结算。

## 6. 核对实际执行

```bash
baiji -e "分析服务边界" --route architecture --plan --stream-json
```

启用路由后，`task_started` 的厂商和模型表示计划首选目标。最终 `result` 的 `vendor` 和 `model` 表示主任务最后实际尝试的目标。可选的 `routing` 对象还包含任务类型、物理请求数、额度、备用调用次数、最近错误类型、分任务请求数和目标。备用调用计数与原有 `retries` 分开。没有路由配置时保留原输出结构。详细约束见 [JSON Schema](cli-output.schema.json)。

[路由单测](../crates/baiji-app/src/routing/tests.rs)覆盖早期断流、部分输出、取消、摘要切换、并发额度、非法设置和项目隔离。[终端与 CLI 验收](../scripts/verify_routing.py)使用临时 HOME 和两个回环网关，检查凭证、真实请求内容、限流、冷却恢复、工具循环、摘要、问答和审查。真实智谱用例只使用当前已配置的 Coding 端点，详见[集成测试说明](live-integration.md)。

```bash
cargo test --offline --locked -p baiji-app --lib routing::
cargo test --offline --locked -p baiji-tui --lib command_tests::routing_
cargo build --offline --locked --release -p baiji
python3 -B scripts/verify_routing.py
```
