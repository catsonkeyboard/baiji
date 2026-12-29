# 阶段 24 · Skills 与扩展管理

[开发路线](product-roadmap.md) · [配置管理](settings-center.md) · [命令导航](commands-and-btw.md) · [集成验收](live-integration.md)

## 快速上手

在项目根目录运行 `baiji skills list`，查看当前目录能用的技能。遇到技能缺失、同名覆盖或 MCP 未加载时，运行 `baiji skills doctor`。这两个命令无需模型凭证，不创建配置和会话，也不启动 MCP 服务。

在终端对话空闲时输入 `/skills`。面板顶部显示当前可用数量、已发现的技能总数和本会话保留的调用条数。按 Tab 或数字切换视图。所有管理命令在本地执行，不写入提示历史，也不会提交给模型。

| 按键 | 视图 | 可以核对的内容 |
|---|---|---|
| 1 | 技能 | 名称、来源目录、说明、启用状态，空格临时启停 |
| 2 | 调用记录 | 时间、来源、正文或附件、成功或失败原因 |
| 3 | 插件 | 实际完成注册的插件、工具名、钩子数量，另列命令钩子总数 |
| 4 | MCP | 当前配置的信任状态、服务状态、已注册工具名、描述及参数，`*` 标注必填 |
| 5 | 诊断 | 无效技能、同名覆盖、启动或握手失败、信任过期、计划模式限制、工具名冲突 |

↑↓ 选择，Home 和 End 定位首尾，PgUp 和 PgDn 翻页。按 `/` 输入筛选词，Enter 应用筛选。普通列表按 Enter 展开所选详情。Esc 依次退出详情或筛选、关闭面板。按 `r` 或 F5 重载技能并刷新扩展状态。重载不会执行技能、重启插件或启动新的 MCP 服务。

## 技能目录和优先级

用户技能放在 `~/.baiji/skills/<目录>/SKILL.md`。项目技能放在 `<项目根>/.baiji/skills/<目录>/SKILL.md`。例如要在当前项目添加审查清单，可以准备以下两个文件。

```text
.baiji/skills/review/SKILL.md
.baiji/skills/review/checklist.md
```

`SKILL.md` 示例

```markdown
---
name: review-checklist
description: 在审查变更时检查兼容性和测试覆盖
---
用 skill 工具读取本目录下的 checklist.md。
逐项检查，给出文件位置和验证证据。
```

`checklist.md` 示例

```markdown
- 检查现有调用方是否仍兼容。
- 找到同时覆盖成功和失败路径的测试。
- 列出尚未验证的场景。
```

保存后输入 `/skills reload`，再用 `/skills show review-checklist` 检查生效的来源。输入普通任务时，系统提示只列出启用技能的名称和说明。模型可以调用 `skill` 获取正文，再通过 `file` 参数读取附件。

- 元数据支持 `---` 之间的单行 `name:` 和 `description:` 字段。省略名称时使用目录名。名称按大小写精确匹配。
- 项目技能覆盖同名用户技能。同一根目录内发生重名时按现有规则保留目录名字典序最小的一项，其余列入诊断。停用生效项会停用该名称，不会自动切换到被覆盖的版本。
- 每个根目录最多检查 2,048 个直接条目，单个 `SKILL.md` 最多 1 MiB，每个根目录成功读取的技能文件合计最多 16 MiB。名称最多 128 个字符，说明最多 2,048 个字符。
- 使用 UTF-8 常规文件。空正文、无效编码、未闭合的元数据、重定向的技能目录或链接形式的 `SKILL.md` 会出现在诊断视图。单个无效条目不会阻止其他有效条目加载。
- 附件按技能目录内的相对路径读取，每个最多 256 KiB。拒绝绝对路径、`..` 和越界链接。正文结果最多列出 128 个可见的同级常规附件。附带文件按调用时的磁盘内容读取。

## 临时启停和长期配置

| 命令 | 行为 |
|---|---|
| `/skills`、`/skills list` | 查看当前工作区已加载的清单 |
| `/skills show review-checklist` | 查看该名称的来源、状态和说明 |
| `/skills disable review-checklist` | 在当前会话停用，立即撤下后续系统提示中的清单项 |
| `/skills enable review-checklist` | 撤销当前会话的临时停用 |
| `/skills reload` | 重读用户及项目技能目录和技能配置，保留本会话的临时停用和调用记录 |
| `/skills history` | 最近调用在前，可附加名称等筛选词 |
| `/skills plugins`、`/skills mcp`、`/skills doctor` | 直接进入对应视图，可附加筛选词 |

最后一个可用技能被停用后，下一次模型请求不再包含 `skill` 工具定义。已有调用也会重新核对启用状态。新建、切换、分叉和回退到新分支时，清空临时选择和面板调用记录。需要跨会话保留的设置请使用 `/settings skills`。保存后执行 `/skills reload` 或重新启动 Baiji。

```json
{
  "skills": {
    "enabled": true,
    "disabled": ["review-checklist"]
  }
}
```

全局文件为 `~/.baiji/config.json`，项目文件为 `.baiji/config.json`。项目可覆盖技能设置，`disabled` 数组整体替换。`BAIJI_SKILLS=off` 临时关闭技能，环境覆盖优先。配置总开关关闭或被列入生效禁用名单的技能，不能通过面板的启用操作绕过。`/status` 和 `/settings` 的当前运行值包含临时停用。

重载使用新清单整体替换旧清单。配置无法解析时保留现有状态，修复配置后再重载。目录或文件本身的异常会形成诊断，重载只发布本次扫描得到的有效条目。正在执行任务或验证时需等待结束。

## 调用记录与隐私

面板仅保留本会话最近 100 次进入 `skill` 工具的调用。记录时间、已识别的技能名、来源、正文或附件及结果。未知名称、附件路径、调用参数和文件正文不会另存到这份记录。工具执行前即被权限或钩子阻止的请求由相应审批与权限记录负责。

技能说明会进入系统提示，实际调用的正文和附件会作为工具结果交给模型，并可能保存在正常会话记录中。停用技能不会清除历史消息。请在使用其他人提供的项目技能前检查内容，避免在技能和附件中存放凭证。

## 插件与 MCP 排查

- `clock` 注册 `now` 工具，`safety` 注册命令风险检查钩子。插件视图读取实际注册信息，命令钩子只显示数量。此面板不提供关闭安全插件或执行钩子的操作。
- MCP 视图显示注册时取得的工具清单和当前服务状态，参数只展示名称及必填标记。不会输出服务启动命令、环境、完整输入结构或参数默认值。服务器提供的名称与说明仍需当作外部数据看待。
- 若项目的 `mcporter.json` 未授权或内容变动，先在 `/permissions mcp` 核对目录和配置。授权和服务启停继续通过权限管理完成。切换到新配置、首次注册或启动握手失败时，处理配置与依赖后重新启动 Baiji。
- 计划模式启动时跳过 MCP 注册。运行中暂时关闭的服务可在权限面板重新启用，实际调用时按需连接。刷新技能清单不会调用 `tools/list`。
- 不同工具名经过字符规范化或长度截断后可能相同。按服务名字典序、服务返回顺序保留首先注册的工具。空白名称和后续冲突项会跳过，诊断中显示跳过数量。

## 离线 CLI 与验收

```bash
baiji skills
baiji skills list --json
baiji skills show review-checklist --json
baiji skills doctor --json
```

CLI 使用磁盘配置和本进程环境，不读取另一个终端的临时选择。列表 JSON 包含 `enabled`、`items`、`issues` 和空的 `calls`。`show` 返回单项元数据。`doctor` 另附 `mcp.state` 和配置中的服务名称，不能据此判断服务已运行。可用状态为 `active`、`config_off` 和 `all_off`，`session_off` 只在运行中的会话出现。

诊断发现问题仍可正常返回报告。配置无法解析、目标名称不存在或参数不合法时返回非零退出码。验收步骤见[集成验收](live-integration.md)。实现入口包括[技能发现](../crates/baiji-harness/src/skills/catalog.rs)、[运行时状态](../crates/baiji-harness/src/skills/registry.rs)、[应用服务](../crates/baiji-app/src/skills.rs)和[终端面板](../crates/baiji-tui/src/app/skills.rs)。
