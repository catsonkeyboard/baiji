# 阶段 26 · 多项目管理

[开发路线](product-roadmap.md) · [会话管理](product-foundations.md#04-会话管理) · [配置管理](settings-center.md) · [项目记忆](project-memory.md) · [命令导航](commands-and-btw.md)

## 从最近项目开始

在 Baiji 终端中按 **F8**，或输入 `/projects`。列表显示当前主目录、本次额外授权目录、最近项目和全局配置的访问目录。同名项目通过完整路径区分。选中项目后按 Enter，核对目标路径和权限变化，按 `y` 确认。

首次进入某个目录时可按 `o` 输入路径，也可以直接指定目录。

```text
/projects open ../backend
/projects open "/Users/me/Team Apps/frontend"
/projects new ../backend
/projects pin ../backend
/projects unpin ../backend
/projects forget ../backend
```

- `open` 恢复目标项目最近一个符合条件的会话。沿用 `--continue` 的选择规则，忽略已归档、无项目归属及没有有效任务或对话的空会话。没有候选时新建。需要指定其他会话时，可在切换后按 Ctrl+O 选择。
- `new` 在目标项目新建一个会话。不填路径时使用当前主目录。
- `pin` 固定项目，`unpin` 取消固定。`forget` 只移除列表记录，项目文件、会话、记忆和 MCP 信任均保留。未来再次打开该项目时仍会自动记录。
- 相对目录从当前主目录解析。路径含空格时可用双引号包住整段路径。输入绝对路径或相对路径即可，目录输入框不执行 Shell 命令。

| 按键 | 操作 |
|---|---|
| F8、Esc、`q` | 打开或关闭面板，Esc 也可返回上一级 |
| ↑↓、Home、End、PgUp、PgDn | 选择、定位和翻页 |
| `/` | 按完整路径筛选，Enter 保留筛选，Esc 清除 |
| Enter、`n` | 打开选中项目、在选中目录新建会话 |
| `o` | 输入项目路径 |
| `p`、`f` | 固定或取消固定、移除最近记录 |
| `a`、`d` | 添加额外工具目录、撤销所选临时目录授权 |
| F5 | 重新读取列表与目录状态 |
| `y`、`n` 或 Esc | 确认变更、返回面板。粘贴的 `y` 不触发确认 |

切换前请先处理草稿和附件，等待任务、验证与审批结束。后台命令仍运行时请先查看 `/tasks`。面板不会替你停止后台命令。目标路径不可用、配置错误或装配失败时保留原工作区。处于计划模式时，切换后继续使用计划模式。

## 选择命令行工作目录

`-C` 和 `--cwd` 等价，适用于 TUI、一次性任务和项目相关的离线命令。使用子命令时把目录选项放在子命令前。

```bash
baiji -C ../backend
baiji --cwd ../backend --continue
baiji -C ../backend --sessions --json
baiji -C ../backend --doctor --json
baiji -C ../backend index status --json
baiji -C ../backend skills list --json
baiji -C ../backend --preview-refs -e "检查 @README.md"
baiji -C ../backend --plan -e "梳理配置入口" --json --output report.json
```

相对文件引用、图片、验证计划、会话导出和 `--output` 都使用选中的主目录。最后一个示例把结果写到 `../backend/report.json`。已有目标仍受原有防覆盖检查保护。`init` 管理全局配置，`serve` 沿用每次请求的工作目录，两者不接受 `-C`。

## 同时访问多个目录

主目录决定项目身份。并行维护多个仓库时，可在一次启动中给文件工具再授权最多 8 个现有目录。额外目录按主目录解析，不能重复指定同一个规范路径。

```bash
baiji -C ../backend --add-dir ../frontend --add-dir ../shared
baiji -C ../backend --add-dir ../shared --plan -e "对照相邻仓库中的接口定义"
```

交互运行中可按 F8 再按 `a`，或使用以下命令。撤销时按 `d` 或指定同一个目录。

```text
/projects add-dir ../shared
/projects remove-dir ../shared
```

- 额外目录会加入内置文件工具的路径白名单。可使用其绝对路径或从主目录出发的相对路径。路径会出现在给模型的工作目录说明中。写入仍需遵守当前项目的工具审批策略。
- 添加或撤销目录会保留当前对话并重新装配运行环境。切换到不同主项目时不继承额外目录，再次启动 Baiji 也不会自动恢复这些授权。全局 `policy.allowed_paths` 独立生效，通过 `/settings` 管理。
- 额外目录不提供项目配置、会话、记忆、角色、技能、MCP 信任或语言服务器。`@` 引用、代码索引、Git 操作、LSP 和自动验证仍以主目录为范围。需要在另一个仓库独立执行这些操作时，请切换主目录。
- 撤销目录会限制后续工具访问。已经作为工具结果写入当前对话的内容不会被回收。若目录仍在主目录或其他授权路径之下，撤销一条记录不会移除其余路径赋予的访问权。
- 文件工具白名单不构成操作系统级沙箱。Shell、外部代理、已信任 MCP 和语言服务器具有其各自的权限，仍应检查项目及实际命令。

## 切换时会发生什么

| 范围 | 处理方式 |
|---|---|
| 配置与模型 | 重新读取全局配置及目标 `.baiji/config.json`，沿用项目白名单和环境覆盖。项目语言、主题、模型、路由和验证策略重新生效 |
| 会话与记忆 | 依规范工作目录匹配项目。跨项目会话在用户选择器里仍可只读查看。应用装配的 `recall` 工具仅允许当前项目和当前会话，不能用外部会话号或 `scope: all` 读取其他项目正文 |
| 工具与授权 | 重新构建工具、审批通道、临时权限、子代理、命令钩子、角色和技能。项目切换和临时目录重装都会清空运行中的临时状态。旧的变更撤销记录不会跟随会话恢复 |
| 服务 | 关闭原工作区的 LSP 和 MCP 客户端。目标项目按已有信任策略装配，已信任且配置未变化的 MCP 服务可能启动。最近项目列表不授予信任 |
| 主目录 | 文件工具、Shell、命令钩子、Git、模板和验证均绑定选中的主目录。切换不修改整个进程的当前目录 |
| 输入与缓存 | 每个项目单独加载输入历史以及工具输出缓存。旧项目的 Git 刷新、审批请求、引用选择和未完成的界面状态不会进入新工作区 |

在设置中对全局供应商、凭证或全局访问路径做出的修改仍会影响其他项目。主目录切换只在当前终端生效，其他终端和桌面端会话保持各自状态。

## 最近列表与本地数据

```bash
baiji projects list --json
baiji projects add ../backend
baiji projects pin ../frontend
baiji projects unpin ../frontend
baiji projects forget ../backend
```

`baiji projects` 默认列出最近项目。查询无需模型凭证，不创建配置、不启动项目服务。`add` 只登记路径，不打开项目。JSON 列表包含 `path`、`pinned`、`last_opened_ms`、`available` 和 `current`。时间使用 Unix 毫秒。不可用记录仍可按保存的绝对路径移除。

- **最近项目**　`~/.baiji/projects.json` 保存规范绝对路径、固定标记和时间。最多 50 个项目，其中最多固定 10 个。固定项目优先，同组按访问顺序排列。写入使用独立文件锁与原子替换，格式异常时保留原文件。路径是明文，可能包含组织或项目名称。
- **自动记录**　TUI 和一次性任务装配成功时更新最近列表。`BAIJI_PROJECTS=off` 可关闭本进程的自动登记，仍可使用显式管理命令。预览、诊断、普通列表查询以及桌面端 `serve` 不自动登记。
- **输入历史**　`~/.baiji/prompt-history/<路径摘要>.jsonl` 保存该项目的输入历史。旧的全局 `prompt-history.jsonl` 保留原样，因没有可靠归属，不自动合并。
- **截断输出**　新内容写入 `~/.baiji/ctx-store/<路径摘要>/`，同一项目的 `expand`、工具截断及上下文压缩共用原有句柄格式。旧版未区分项目的缓存文件保留在原处，不再自动读入。旧会话里无法展开的缓存内容需重新读取来源。
- **兼容性**　会话 JSONL、项目记忆、索引和项目授权记录沿用现有格式。旧版无项目标记的会话仍需手动选择，不参与跨项目自动恢复。

## 验收与实现

[工作区验收脚本](../scripts/verify_workspaces.py) 使用两个同名临时目录、独立 HOME、回环模型和中英文终端。覆盖目录切换、失败回退、额外授权及撤销、会话恢复、命令钩子、审批、记忆与输入历史隔离。另用相同 MCP 配置检查两项目独立的信任状态。真实模型用例和运行条件见[集成验收](live-integration.md)。

[项目清单与目标校验](../crates/baiji-app/src/projects.rs) · [终端切换](../crates/baiji-tui/src/app/projects.rs) · [CLI 管理](../src/projects.rs) · [会话范围校验](../crates/baiji-harness/src/recall.rs)
