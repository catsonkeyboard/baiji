# 阶段 23 · 语言服务器集成

[开发路线](product-roadmap.md) · [项目知识库与代码索引](code-index.md) · [命令导航](commands-and-btw.md) · [集成验收](live-integration.md)

## 从一次查询开始

`/index` 适合按业务名、文件和符号找到候选位置。确定文件和行列后，可以让当前项目的语言服务器解析符号绑定、类型和引用。两个功能独立可用，LSP 查询无需先建库。

先在项目根目录执行 `baiji lsp status`。此命令只检查全局配置和可执行文件，不启动服务器、不创建配置、不需要 API 密钥。显示可用表示找到了可执行文件，握手、运行时和项目依赖仍可能影响启动。

下面用一个 Python 文件说明行列定位。假设 `demo.py` 的内容如下。

```python
def twice(value: int) -> int:
    """Return the input multiplied by two."""
    return value * 2

answer = twice(7)
```

在可信项目中运行下列命令。每条查询都明确请求启动本地服务器，查询结束后退出本次进程。不会创建聊天会话或请求模型。

```bash
baiji lsp status --json
baiji lsp definition demo.py:5:10
baiji lsp references demo.py:1:5 --json
baiji lsp hover demo.py:5:10
baiji lsp signature demo.py:5:16
baiji lsp diagnostics demo.py --json
```

| 操作 | 查询目标 | 结果 |
|---|---|---|
| `definition`、`def` | 使用处 | 定义文件、行列和范围 |
| `references`、`refs` | 声明或使用处 | 引用列表，请求包含声明，按文件和范围去重 |
| `type` | 变量或表达式 | 类型定义位置，依赖服务器能力。想看推导出的类型文本可用 `hover` |
| `hover`、`doc` | 符号 | 类型说明、签名或文档文本 |
| `signature` | 实参位置 | 当前重载签名、参数序号及可用文档 |
| `diagnostics`、`check` | 文件路径 | 当前文档的诊断，包含严重级别、位置、说明以及可选来源和编号 |

- 行和列都从 1 开始，列按 Unicode 字符计数，制表符算一个字符。Baiji 会按协商结果转换到服务器使用的 UTF-8、UTF-16 或 UTF-32 位置。参阅 [LSP 3.17 规范](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/)。
- CLI 中含空格的查询目标用引号整体包裹，如 `baiji lsp hover "my folder/demo.py:5:10"`。在 TUI 中可输入 `/lsp hover @"my folder/demo.py":5:10`。
- JSON 导航结果见 `locations`，范围末端不包含在内。超出项目、不可读、格式异常或超限的结果计入 `omitted`。最多保留 256 个候选位置，最多额外读取 32 个目标文件。没有可见结果时，可用 `/index search`、`grep` 或 `read` 继续定位。
- 退出码 0 表示请求完成。诊断发现错误、结果为空或 `pending` 为真时也可能返回 0。自动化需检查 `pending`、`omitted` 和 `diagnostics[].severity`。服务器缺失、拒绝、超时等查询失败返回非零，`--json` 查询提供 `error` 字段。

## 在终端会话中使用

`/lsp` 和 `/lsp status` 打开状态面板。↑↓ 选择语言，Enter 启动，`r` 重启，`s` 停止。下列命令也可直接输入。

```text
/lsp start rust
/lsp definition src/main.rs:12:8
/lsp references src/main.rs:12:8
/lsp type src/main.rs:12:8
/lsp diagnostics src/main.rs
/lsp restart rust
/lsp stop rust
/lsp stop all
```

首次启动未授权语言时，核对服务器名称和当前项目后按 `y`。按 `n` 或 Esc 取消。授权仅在当前 Baiji 工作区进程中生效，不改写全局配置。停止后若想重新启用，需要本地再次确认。已授权的服务器按语言复用，退出 TUI 时关闭。

查询结果中用 ↑↓ 选择位置，Enter 查看附近源码，Esc 返回列表。PgUp 和 PgDn 滚动详细内容，F5 刷新，Esc 关闭面板或取消等待。取消正在进行的通信可能终止对应进程，下次查询重新连接。等待当前任务或自动验证结束后再使用面板。手动查询、预览和确认均不写入聊天记录或提示历史。

## 服务器与信任

| 语言 | 文件 | 自动发现顺序 |
|---|---|---|
| Rust | `.rs` | `rust-analyzer` |
| Java | `.java` | `jdtls`，每个实例使用临时 `-data` 目录 |
| TypeScript | `.ts`、`.tsx`、`.mts`、`.cts` | `tsgo --lsp --stdio`、识别为原生工具链的 `tsc --lsp --stdio`、`typescript-language-server --stdio` |
| Python | `.py`、`.pyi` | `pyright-langserver --stdio`、`basedpyright-langserver --stdio`、`pylsp` |

只使用已安装的工具，不主动安装依赖。默认从项目外的绝对 PATH 目录查找，不经 shell 拼接命令。Baiji 对子进程使用环境变量白名单，保留 HOME、PATH、语言工具链和临时目录等，过滤供应商密钥。服务器拥有本地用户权限，可能读取项目和用户配置、联网、调用构建工具或执行项目代码。Baiji 请求关闭 Rust 构建脚本与过程宏以及 Java Maven、Gradle 自动导入，实际行为取决于服务器。这些限制可能影响复杂项目的符号解析。只在信任的工作区启动。

`lsp` 只从 `~/.baiji/config.json` 读取。项目级同名配置会被忽略。默认设置如下。

```json
{
  "lsp": {
    "enabled": true,
    "auto_diagnostics": true,
    "trusted_projects": [],
    "timeout_secs": 45,
    "diagnostics_wait_ms": 3000,
    "servers": {}
  }
}
```

- `enabled` 控制总开关。可用 `BAIJI_LSP=off` 临时禁用。`auto_diagnostics` 只控制写盘后的复查。
- `trusted_projects` 接受项目根绝对路径。按规范化路径精确匹配，父目录授权不会自动包含子项目。加入后允许模型在该项目自动启动支持的语言服务器并接收工具结果。默认列表为空，`--yes` 不授予 LSP 信任。
- `timeout_secs` 分别限制初始化和单次查询，范围 1～120 秒。`diagnostics_wait_ms` 限制进度等待或推送收集，范围 100～30000 毫秒。大型项目首次索引可能更久，适合在 TUI 中保留实例后按 F5。
- `servers` 按语言覆盖预设，`command` 必须为项目外可执行文件的绝对路径，`args` 是参数数组，按原文传递。不要放入密钥。自定义 Java 命令需自行提供合适的实例数据目录。以下示例只覆盖 Python，使用时把路径替换为本机路径。

```json
{
  "lsp": {
    "servers": {
      "python": {
        "command": "/opt/tools/bin/pyright-langserver",
        "args": ["--stdio"]
      }
    }
  }
}
```

Baiji 只打开当前工作区内支持的常规 UTF-8 源码文件，每个文件最多 1 MiB。拒绝父目录跳转、符号链接、隐藏路径和常见构建目录。导航结果使用相同检查，额外授权目录不会扩大 LSP 范围。这些检查约束 Baiji 直接读取的文件，外部语言服务器仍可能自行索引依赖。不要依赖忽略文件规则保护敏感源码。

## 编辑后的复查与修复

1. 在普通任务中，模型可对已授权语言使用 `lsp` 查询工具。工具不提供启动命令、重启、停止或应用工作区编辑的接口。计划模式和子代理不开放此工具。
2. `write` 或 `edit` 成功后，运行时重新读取文件。首次打开同步全文，后续更新按服务器能力发送全文或范围替换，必要时通知保存。审批拒绝或写入失败时跳过复查。外部编辑器、Shell 修改及手动撤销可用 `/lsp diagnostics 文件` 重新检查。
3. 支持主动拉取及服务器推送诊断。`version` 是客户端文档版本，`pulled` 表示主动拉取，`versioned` 表示推送包含匹配的版本。丢弃错误版本和其他文件的推送。无版本推送的时序无法严格保证。未收到有效报告时显示等待状态，查询期间文件内容改变会提示重试。
4. 保留最多 100 条诊断，编辑结果附带最多 8 条摘要。模型可根据错误在任务范围内继续修复，后续写入沿用现有审批和轮次预算。取消复查、超时或服务器退出不会撤销已经成功的写入。模型使用的工具结果和编辑摘要会进入当前会话并发给模型。
5. 部分 Python 服务器缺少检查插件。若服务器返回空报告，Baiji 额外使用 tree-sitter 检测首个语法错误，结果标注 `source: "tree-sitter"`。语法检查不覆盖 Python 类型问题。空报告也不能证明整个项目编译、测试通过，请继续使用 [任务验证](product-foundations.md#07-任务完成验证)。

## 验收与代码入口

- [语言服务器管理](../crates/baiji-tools/src/lsp/mod.rs) · [文档同步](../crates/baiji-tools/src/lsp/client.rs) · [双向通信](../crates/baiji-tools/src/lsp/wire.rs) · [面板](../crates/baiji-tui/src/app/lsp.rs)
- `cargo test --offline --locked --workspace lsp` 执行无需语言服务器的测试。
- 构建 Release 后，[协议与终端验收](../scripts/verify_lsp.py) 使用临时 stdio 服务器和回环模型接口。[真实服务器验收](../scripts/verify_lsp_servers.py) 在独立目录运行已安装的工具。两者都需要允许启动对应测试进程。具体命令见[集成验收](live-integration.md)。
