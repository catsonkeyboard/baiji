# 智能编码与跨模块实战

[开发路线](product-roadmap.md) · [项目索引](code-index.md) · [模型等待与预算](model-reliability.md) · [工程任务集](field-evaluation.md) · [质量评测](coding-quality.md)

## 1. 从业务问题定位实现

假设运费预览和异步提交给出不同结果。已知两个入口分别叫 `preview` 和 `submit`，还不确定该改哪里。先查看结构信息，再决定哪些源码需要附给模型。

```bash
baiji index task "修复运费预览 preview 和异步提交 submit 的差异" --json
baiji -e "修复运费预览 preview 和异步提交 submit 的差异" --auto-refs --preview-refs
```

终端也可以在输入任务后按 F6，或者使用 `/index task <需求>`。查看预选文件和行范围，移除无关项，确认后再发送。普通消息仍然不自动附加源码。命令行只有显式选择 `--auto-refs` 才会附加候选代码，单独运行 `index task` 不请求模型。

### 多个入口如何分配上下文

1. 明确指定的 `路径#符号` 或 `路径#L行号` 优先。支持同一查询给出多项，例如 `baiji index task 'domain/tariff.py#shipment_cost channels/worker.py#submit'`。限定在 `in:目录` 内检索时，未命中的明确位置不会回退到其他目录的同名符号。
2. 若没有明确位置，先查找项目 `.baiji/flows.json` 声明的业务入口。其余查询沿用符号和路径检索，对完整标识符、模块路径中的独立关键词加权。同分的同名符号会标为 `candidate`，不从任意一个位置推断唯一调用链。
3. 通常最多从三个不同文件的高相关位置展开。优先选择每个入口关联的一个测试和邻近的实现或调用者，再补充调用链上的其他节点。`links` 中的方向从调用方指向被调用方，可据此检查选码依据。相关性分数用于本次排序，不代表概率。
4. 原有文件数、行范围及正文预算不变。建议最多 8 个文件，每处最多 80 行。多个命中落在同一文件时只预选一处。调用路径特别长时仍应使用 `index impact` 或 `imports` 补查。显式附件、排除目录、忽略规则和权限限制继续生效。

索引只保存结构。静态关系可能漏掉动态调用、复杂别名或重导出。模型仍需核对真实调用约定。业务描述完全没有可检索的符号、路径或已登记入口时，先补充业务映射或使用搜索工具。

## 2. 自适应推理强度

如需启用，请把以下字段合并到全局 `~/.baiji/config.json`，保留已有供应商、凭证和权限设置。也可在终端设置中心编辑，重启后生效。

```json
{
  "thinking": "high",
  "policy": {
    "adaptive_thinking": true,
    "draft_thinking": "low"
  }
}
```

`policy.adaptive_thinking` 默认关闭，仅全局可设置。关闭时继续使用固定档位。开启后，普通请求以当前 `thinking` 为上限，`/thinking off` 或未设置时不会自动增加推理字段。结构化起草若单独设置了 `draft_thinking`，则该档位优先，沿用原有的草稿覆盖规则。

| 运行中的信号 | 目标档位 | 记录的依据 |
|---|---|---|
| 一般调查、无其他信号的起草 | `low` | `inspection`、`draft` |
| 任务包含实现或修改意图、已有成功的文件修改，或至少涉及三个不同的读取路径 | `medium` | `implementation` |
| 跨模块、迁移、重构、验证修复，或调用过影响分析和迁移检查 | `high` | `cross_module` |
| 涉及多个路径并已进入修改过程 | `high` | `multiple_files` |
| 分阶段实施、文件修改失败 | `high` | `stage`、`edit_failure` |
| 用户指定固定档位、单独覆盖起草档位 | 按用户设置 | `fixed`、`draft_override` |

请求会在发送前应用上限。例如当前档位为 `medium` 时，跨模块任务也只请求 `medium`。选择依据来自原始用户输入的有限前缀、当前阶段和工具操作状态，附件、搜索结果和错误正文不会决定档位。单次运行内沿用已收集的证据，新的运行或中途用户指令重新判断。没有为了分类而额外调用模型，不增加原有轮数、费用或任务 Token 上限。

`/progress` 显示按档位统计的轮数。CLI 使用 `usage.effort`，其中 `minimal`、`low`、`medium`、`high` 为请求过相应档位的逻辑轮次数，`last_reason` 是最近一次的选择依据。未指定档位的轮次不计入，传输重试不会重复计数。桌面进度事件使用 `effort.lastReason`。这些数据描述客户端请求，不能证明供应商实际执行的推理预算或计费。

## 3. 跨模块接口迁移

以生产域的 `accepts` 改名为 `within_slot` 为例。先保存原调用方，再修改代码，最后用相同目标复核。

```bash
baiji index migration 'domain/window.py#accepts' within_slot --json > before.json
baiji index migration 'domain/window.py#accepts' within_slot --baseline before.json --json
```

若需求要求保留旧入口，在两次查询都加 `keep`。

```bash
baiji index migration 'domain/window.py#accepts' within_slot keep --json > keep-before.json
baiji index migration 'domain/window.py#accepts' within_slot keep --baseline keep-before.json
```

请选择新的输出文件，在实际改名前保存。报告包含相对路径、声明和引用位置，分享前应检查。终端 `/index migration domain/window.py#accepts within_slot keep` 展示当前状态。模型可以调用只读工具进行同样的检查。

```json
{"direction":"migration","target":"domain/window.py#accepts within_slot keep"}
```

### 怎样理解迁移结果

| 字段或状态 | 含义 |
|---|---|
| `old_users`、`new_users` | 静态图中引用对应声明的使用方数量。同一调用方多次使用同一目标合计一次 |
| `old_declared`、`new_declared` | 指定文件中是否找到对应声明。多个同名声明会标记为 `ambiguous` |
| `stale_candidate` | 旧声明已消失，临时补回旧名称后仍解析到该位置的使用方。报告给出实际调用行 |
| `replacement_missing`、`compatibility_missing` | 缺少新入口，或要求兼容时缺少旧入口 |
| `review_compatibility` | 两个入口同时存在，需要用实际参数和边界输入检查兼容性 |
| `tests`、`tests_limited` | 沿相关符号反向可达的候选测试，以及这部分遍历是否达到上限 |
| `limited` | 路径限定、文件跳过、索引或直接使用方截断等因素导致证据不完整 |
| `comparison.missing` | 基线中原有的使用方，当前未能证明其已经调用新接口 |

旧声明消失后，查询只在这一份内存图中按新声明的类型临时加入旧名称。它不改源码，不向持久化索引增加虚构声明。模块导入、限定名和同名歧义继续按原有解析规则处理。测试遍历有自己的上限，直接使用方核对不会因为另一个无关导出拥有大量测试而失效。

### 命令行验收条件

- 普通查询只做分析，退出码 0 表示查询完成。需要严格核对时使用 `--baseline`。
- 基线文件必须是最多 1 MiB 的普通文件，不接受软链接、重复 JSON 键、目标不同或兼容要求不同的记录。必须在旧声明唯一、新声明尚未出现、至少有一个旧使用方且范围完整时生成。
- 以使用方相对路径、声明种类及符号名配对，允许行号变化。原调用方删除、改名或移到其他文件会要求人工复查。即使保留兼容入口，也要求已识别的原使用方迁往新入口。
- 通过时 `comparison.passed=true`，返回 0。无法覆盖旧使用方、仍有旧引用、当前声明状态不符或范围不完整时返回 3。无效参数、无效或不适用的基线返回 1。
- 基线只比较静态结构。调用次数、参数是否正确、兼容入口是否真的保持旧行为以及动态调用能否运行，仍需编译、测试及行为断言。当前只检查同一文件内的符号改名，路径和名称用空白分隔。迁移跨文件或存在复杂重载时应单独核对。

## 4. 复跑与验收

### 离线和回环测试

```bash
cargo build --offline --locked --release -p baiji
cargo test --offline --locked -p baiji-tools --lib knowledge::
cargo test --offline --locked -p baiji --test live_chatgpt oracle_rejects
python3 -B scripts/verify_coding_core.py
python3 -B scripts/verify_field.py
```

[核心能力脚本](../scripts/verify_coding_core.py)使用临时 HOME、隔离工程、伪终端和回环 HTTP。它在实际模型请求格式中检查档位变化，验证上限、关闭和固定模式。模型工具与 CLI 使用同一迁移分析逻辑。测试覆盖遗留引用、删除原调用方、保留旧入口、缺少兼容入口、范围不完整、无效目标和软链接基线。

[Rust 工程脚本](../scripts/verify_field.py)用当前源码的隔离副本执行预先设计的修改。改名前保存 `estimate_text_tokens` 的调用方，改名后验证 `count_text_tokens` 接手原调用位置，并实际编译和核对上层兼容导出。此次基线只识别出 1 个直接使用方，已核对通过。该数字不等于全工作区所有动态或重导出的使用方数量。

### 真实模型任务

[多模块任务](../tests/live_quality/engineering.rs)使用与 `--auto-refs` 相同的选码入口。任务描述提供业务现象和可见接口名，不提供文件清单、行号或补丁。模型可查询结构、阅读源码和编辑已存在的文件。测试环境没有 Shell、外部代理或联网检索工具。每轮使用全新的合成项目，包含 3 个待修改文件、同名历史实现、归档调用方、12 个干扰文件和 1 个测试文件，共 18 个文件。

| 用例 | 要求 | 独立检查 |
|---|---|---|
| `freight` | 运费首件计基础价，续件按数量计费，预览和异步提交原样转发参数 | 两个入口和共享公式，8 组输入覆盖单件、续件、零金额及较大件数 |
| `slot` | 预约窗口改名，开始时刻包含、结束时刻排除，保留归档旧接口 | 旧生产定义移除，两个调用方使用新定义并按顺序传参，8 组输入覆盖起止、区间外和空区间 |

[检查器](../tests/live_quality/engineering.py)只检查受限 Python 语法树。它验证声明、导入、参数、调用结构和表达式结果。不会导入、编译成可执行程序或运行提交的候选代码。验证要求函数体仅有一条返回语句，支持受限的整数运算、比较、布尔与、条件表达式以及两参数的 `min`、`max`。超出语法范围会被判为未通过，不能由此断言程序在真实解释器中的算术必然有误。已用局部修复、错误公式、不允许的调用和未执行分支中的危险写法进行反例检查。

实现最多 12 轮，单轮输出上限 2,048 Token。若第一次检查失败且受保护文件完好，测试最多再通过现有修复请求机制发起一次 5 轮以内的修复，提供错误类别和诊断位置，不提供隐藏预期值。`first_pass` 表示模型本次执行后第一次独立检查的结果，与 `baiji eval --require-first-pass` 对工具错误和净变更的更严格要求分别统计。最终核对三个文件确实发生过修改，并逐一检查受保护文件的原始内容和变更记录。

```bash
python3 -B scripts/repeat_coding.py --list
BAIJI_LIVE_CHATGPT=1 python3 -B scripts/repeat_coding.py \
  --case freight --case slot --runs 2 --output engineering.json
python3 -B scripts/repeat_coding.py --failed-from engineering.json --list
```

真实运行需要符合[ChatGPT 联调条件](live-integration.md)，会消耗接口配额。输出文件必须是新文件。脚本记录选码数量、索引工具调用次数、模型轮数、用量、编辑失败、变更文件数量、受保护范围核对和独立检查结果。只读选择 `--list` 不调用模型。报告没有源码、凭证或完整错误正文。

### 本阶段实测记录

2026-12-30，macOS 本机。真实接口使用配置的智谱 `glm-5.3-flash`。新实战用例将推理上限固定为 `low`，动态升档与上限控制另用回环接口验收。下表为明确检查器支持的语法、接入失败位置并收紧弱相关选码之后的最后两轮。耗时包含测试进程开销。

| 任务 | 轮次 | 引用片段 | 模型轮数 | 实际修改文件 | 总 Token | 耗时 | 首次检查 |
|---|---:|---:|---:|---:|---:|---:|---|
| 运费 | 1 | 4 | 3 | 3 | 9,386 | 5.02 秒 | 通过 |
| 预约 | 1 | 2 | 4 | 3 | 13,151 | 6.47 秒 | 通过 |
| 运费 | 2 | 4 | 2 | 3 | 6,408 | 5.20 秒 | 通过 |
| 预约 | 2 | 2 | 4 | 3 | 13,051 | 6.49 秒 | 通过 |

四次检查均首次通过，编辑失败计数均为零，所有受保护文件保持原状。第二次运费任务使用自动选出的代码片段直接修改，没有额外调用 `read`。每次都在独立项目中进行。

**早期失败记录**　初次尝试中，两个预约迁移通过，两次运费修改未通过。一次定向重跑定位到表达式检查。增加分类、扩展安全语法子集和限制修复次数后，运费任务仍出现函数体结构及参数转发失败。第一组自动选码测试有三次首次通过，一次运费修复后通过。随后加强变更文件核对并再次采样，两次预约通过，运费仍出现语句、表达式或调用方导入问题。最终明确语法约束并提供失败文件及行号，保留了原有的隐藏输入和预期结果。各组测试设置有变化，不合并计算整体成功率，也不能把改善归因于单一改动。

| 本地项目检查 | 结果 |
|---|---|
| 选码回归 | 两条业务路径、20 个名字相似的干扰文件。用业务名称、符号和明确位置三种查询核对两个实现、两个调用方及两个测试，未选择干扰文件 |
| 真实 Rust 工程副本 | 313 个 Rust 文件，10 项任务行为检查通过，包含 8 项可控故障和 2 项改造。另有四包间接消费者检查通过 |
| 交互与恢复 | 连续对话 61 轮、18 次摘要。常驻端共 240 次运行，峰值并发 4。终端、CLI JSON Schema、路由、子代理、设置和隔离 Pet Host 回归通过 |
| 工程质量 | 28 组工作区测试，1,392 项通过，0 项失败。另有 37 项真实接口用例默认忽略，本轮单独运行其中 2 项。Release CLI 43 项通过。格式、Clippy、Rustdoc、构建和 Linux musl 静态检查通过 |

尚未在生产仓库上调用真实模型。未执行模型生成的 Python 程序、启动 Docker 或真实语言服务器，也未验证 Linux 运行时和完整 Pet.app 图形界面。
