# 阶段 22 · 项目知识库与代码索引

[开发路线](product-roadmap.md) · [上下文管理](context-management.md) · [项目记忆](project-memory.md) · [语言服务器](lsp.md) · [命令导航](commands-and-btw.md) · [集成验收](live-integration.md)

## 1. 从架构概览定位代码

在项目根目录运行以下命令。它们可以在没有模型凭证的情况下执行，不加载供应商、不启动 MCP、不创建对话。示例使用 Baiji 仓库中的名称。

```bash
baiji index status --json
baiji index build
baiji index overview
baiji index search SessionManager
baiji index related prepare_cancellable
baiji index flow prepare_cancellable
baiji index impact 'crates/baiji-harness/src/todo.rs#TodoStore'
baiji index impact --json
baiji index task "检查 memory_book 的跨会话读取" --json
```

首次使用 `build` 建立持久化索引。修改代码后再次使用 `build` 或 `refresh`，只重新解析新增或内容发生变化的文件。普通查询会自动检查当前文件。如果从未建立索引，查询只生成内存快照。

| CLI 子命令 | TUI 命令 | 用途 |
|---|---|---|
| `baiji index status` | `/index status` | 查看上一次落盘时的统计，不扫描、不写入。裸 `baiji index` 同此操作 |
| `baiji index build` | `/index build` | 首次建库或增量刷新。也接受 `refresh` |
| `baiji index rebuild` | `/index rebuild` | 跳过旧缓存，从源文件重新构建 |
| `baiji index overview` | `/index`、`/index overview` | 查看语言、模块规模、依赖关系、业务入口和静态调用流程 |
| `baiji index search <关键词>` | `/index search <关键词>` | 按符号或相对路径定位文件和行范围 |
| `baiji index related <目标>` | `/index related <目标>` | 检查导入方、被依赖模块、类型引用、调用者与被调用者 |
| `baiji index flow <入口>` | `/index flow <入口>` | 从函数、文件或业务入口沿调用边向下追踪 |
| `baiji index impact [目标]` | `/index impact [目标]` | 按文件或精确声明反查多层调用方和测试。省略目标时读取当前 Git 变更 |
| `baiji index migration 文件#旧名 新名 [keep]` | `/index migration 文件#旧名 新名 [keep]` | 核对新旧声明、残留使用方和候选测试，命令行可用 `--baseline` 复查原调用方 |
| `baiji index task <描述>` | `/index task <描述>` | 搜索和推荐本次任务可能需要的代码，最多 8 个文件 |

所有 `baiji index` 命令都可在末尾添加 `--json`。输出含 `action`、`stats`、`hits`、`links`、`flows` 和 `more`。概览还提供 `overview`，包括各语言文件数、声明类型计数、模块、命名入口和调用路径。普通查询只返回位置和结构信息。要查看实际代码内容，请使用引用预览。

在结果上按 **i** 可查看影响路径。`impact.affected[].via` 按使用方到被改动目标的方向排列。同名声明需要用 `相对路径#符号名` 或 `相对路径#L起始行` 指定。限制、未命中与测试推荐规则见[变更影响与任务执行](engineering-execution.md)。

### 选择大型仓库中的目录

用 `baiji index build in:crates/baiji-agent in:crates/baiji-app` 创建组合快照。随后运行 `baiji index impact in:crates/baiji-agent in:crates/baiji-app crates/baiji-agent/src/subagent.rs --json`。`scopes` 标明分析边界，`impact.review_groups` 按模块和距离列出建议调查文件。限定范围外的调用方不会显示，详见[大型项目协作手册](large-project-collaboration.md)。

### 如何阅读结果

- `anchor` 包含工作区相对路径、符号名、类型和首尾行号，行号从 1 开始。可以使用 `路径#L起始行` 精确定位已索引的声明，例如 `baiji index related 'src/example.rs#L42'`。
- `links` 的 `from` 指向引用方，`to` 指向目标。`call` 表示调用，`type` 表示类型引用，`import` 表示模块依赖。调用和类型引用会附上所在行，文件级导入边的 `line` 为 0。
- 检索按标识符分词，结合 BM25、精确命中和路径匹配排序。遇到同名符号时优先匹配当前文件、导入模块及可辨认的接收对象。无法可靠区分的关联会略过。
- 调用流程以有向调用关系为依据，遇到环或上限会停止。单条最多 7 个位置，每次最多列出 12 条候选流程。路径表示可能的调用顺序。动态派发、反射、宏展开、复杂别名和运行时条件仍需核对源码。这里不提供运行时追踪或语言服务器级的精确引用解析。

## 2. 对业务流程命名

如果项目把“订单结算”称为 `submitOrder`，可以在可选的 `./.baiji/flows.json` 中记录名称与入口的对应关系。

```json
{
  "订单结算": "app/checkout.ts#submitOrder",
  "生成发票": "billing/Invoice.java#issueInvoice"
}
```

使用 `baiji index flow 订单结算` 检查调用路径，或用 `/index task 修复订单结算异常` 为任务选择入口和下游实现。名称使用字母、数字、空格、下划线或短横线，最多 80 个字符。配置文件不超过 16 KiB，最多 32 项。

入口必须是当前可见文件里唯一匹配的函数或方法。Baiji 只在已扫描的声明表中查找，不打开映射中指定的其他文件，也不执行其中的内容。无效、越界、重载歧义和被忽略的入口不参与匹配，`stats.flow_warnings` 会提示未能解析的配置。单独修改流程配置会更新映射，不要求重新解析未修改的源码。

## 3. 让任务使用相关代码

任务选码最多展开三个入口，为每条路径上的实现、调用方和测试预留位置。多入口、同名符号与迁移前后对比见[跨模块实战](coding-core.md)。组合显式引用、固定项和自动建议时，建议只补充尚未完整覆盖的行，避免前几个长符号耗尽全部正文预算。手选内容仍优先。详见[上下文选择](intelligent-coding.md#上下文如何取舍)。

### 交互终端

1. 在输入框写好普通文字任务，按 **F6**。也可直接提交 `/index task <任务描述>`。空草稿按 F6 打开架构概览。
2. 检查候选路径和行号。任务模式预选推荐项。用 ↑↓ 移动、空格切换单项、`a` 取消全部或选择前 8 项。
3. 按 Enter 打开原有的引用预览。检查实际代码、截断信息和 Token 估算，按 `d` 移除或按 `x` 排除路径。此时仍未调用模型。
4. 按小写 `y` 发送预览快照。按 Esc 返回草稿。预览后磁盘内容改变不会改变这一份快照。

面板中可用 `/` 搜索、`r` 查看关联、`f` 追踪调用流程、`t` 填写任务、`o` 回到概览、`b` 建库或更新、`R` 强制重建、F5 刷新、PageUp 和 PageDown 滚动。搜索、关联和调用流程模式下按 Enter 只把选中位置插入输入框，便于进一步编辑。Esc 关闭查询或取消等待。

### 命令行

```bash
# 离线查看候选代码的实际内容
baiji -e "分析 prepare_cancellable 的调用路径" --auto-refs --preview-refs

# 授权为这次请求选择并附加代码
baiji -e "分析 prepare_cancellable 的调用路径" --auto-refs --plan --json

# 手动指定的附件优先，再补充自动候选
baiji -e "检查 @src/main.rs#L1-30 与 prepare_cancellable" --refs --auto-refs --preview-refs
```

`--auto-refs` 仅配合 `-e` 使用，不与 `-e /continue` 合用。单独使用它不会把问题中的 `@路径` 当作显式附件，需同时指定 `--refs`。没有候选或无法安全读取时，命令会在模型请求前退出。机读错误类别为 `references`。CLI 预览和执行是两次独立读取，需要严格确认同一份字节时请使用 TUI。

自动候选每处最多取 80 行。显式引用、会话固定项及自动候选共用最多 8 项、单项 16 KiB、合计 32 KiB 的附件预算。普通消息不会自动附加索引内容。自动生成的引用只在本次运行中使用，原始用户消息不附加代码正文。模型回复或工具输出仍可能复述代码。

## 4. 持久化、安全与限制

- **存储位置** 为 `~/.baiji/index/<工作区规范路径的 SHA-256>.json`。同名项目目录按完整路径隔离。使用独立文件锁、同目录临时文件和原子替换，Unix 快照权限为 `0600`。索引是本地明文，路径、符号名、调用关系和业务名称也可能属于敏感信息。
- **内容** 包括版本、相对路径、指纹、行号、声明、导入、调用和类型引用、模块摘要及流程候选。不持久化函数体、声明原文、任务查询或文件绝对路径。每次查询重新核对文件可见性和内容摘要，复用未修改文件的解析结果，并按当前可见文件重新关联。索引没有后台常驻进程。
- **统计** 中 `parsed`、`reused`、`added`、`changed`、`removed`、`skipped` 分别表示实际解析、复用、新增、内容改变、移出和跳过的文件数。改名按旧路径移出和新路径加入处理。若没有结构变更则不重写快照，`status` 保留最后一次写入的统计。
- **恢复** 时不接受版本不符或损坏的记录。普通查询可以重建已有快照，`recovered` 表示本次发生恢复。写锁忙时查询可复用上次完整快照，通过文件内容校验后在内存中计算，显式更新会提示失败。可以使用 `rebuild` 主动重建。
- **范围** 支持 Rust、Java、Python、JavaScript、TypeScript（含 TSX）和 Go。遵守 `.gitignore`、`.ignore`、隐藏目录及常见构建目录过滤，不跟随符号链接。忽略非 UTF-8、二进制和超限文件。当前会话的 `/context exclude` 规则额外过滤终端候选，不会修改项目共用的索引配置。
- **容量** 默认深度 10、单文件 1 MiB、最多 2,000 个源文件、累计读取源码预算 128 MiB。单文件最多 500 个符号、100 个导入、4,096 个引用位置。结构条目总数达到 240,000 后停止加入新文件。快照最大 48 MiB。出现 `truncated` 时不能据此断定其他位置没有引用。
- **模型工具** 沿用 `search` 和 `imports`。`imports` 的 `direction=impact` 接受明确的项目文件或声明作为 `target`。已有快照时，工作区根目录的查询会自动更新索引。`search` 默认继续按关键字检索声明，可另外指定 `mode` 为 `related`、`flow`、`task` 或 `overview`。局部目录查询继续使用原有搜索。模型不能通过这两个工具选择持久化目录或强制重建。

## 5. 复现验收

[索引测试](../crates/baiji-tools/src/knowledge/tests.rs)覆盖文件变动、缓存损坏、写锁、忽略规则、语言声明、重名歧义、循环调用与业务映射。[终端交互测试](../crates/baiji-tui/src/app/command_tests.rs)验证任务选择和取消。[CLI 预检](../tests/preflight.rs)验证离线操作和非法参数。[隔离验收脚本](../scripts/verify_index.py)使用临时 HOME、合成源码、回环供应商和伪终端，检查实际发送内容与会话记录。真实智谱调用见[联调说明](live-integration.md)。

```bash
cargo test --offline --locked -p baiji-tools --lib knowledge::
cargo test --offline --locked -p baiji-tui --lib command_tests::index_
cargo build --offline --locked --release -p baiji
python3 -B scripts/verify_index.py
```
