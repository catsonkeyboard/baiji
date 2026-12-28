# 阶段 19 · 图片与多模态输入

[开发路线](product-roadmap.md) · [配置管理](settings-center.md) · [多模型管理](model-profiles.md) · [文本与目录引用](context-management.md) · [集成验收](live-integration.md)

## 1. 对照两张截图

先把两张图片放在当前项目的 `screens` 目录。在空闲的 Baiji 终端输入下面的普通消息。

```text
对比 @screens/before.png 和 @"screens/after update.png"，指出布局变化。
```

1. Enter 打开预览。检查目标供应商、模型、文件名、像素尺寸、数量、大小和缩略图。
2. 用 ← → 浏览，按 `d` 移除选中图片，`x` 清空全部。Esc 返回草稿，已选图片仍保留，按 F4 可以再次查看。
3. 如果没有配置视觉模型，按 `m`，输入当前供应商支持图片的模型 ID，按 Enter 应用。对已配置的模型可先用 Ctrl+U 清空输入。
4. 仅在“发送前预览”中按下小写 `y` 才发送全部剩余图片。粘贴的 `y`、Ctrl+Y 或直接按 Enter 都不会确认发送。
5. 后续纯文本追问恢复使用原对话模型。模型能读到之前的文字和文件名占位符。如果需要再次查看原图，请重新附加。

图片与文本引用可以同时使用，例如 `根据 @ui/login.png 对照 @src/login.rs#L10-90 排查问题`。先审阅文本引用，再确认图片。图片按读取时的快照发送，预览后修改源文件不会改变已选图片。先移除再重新添加可以刷新快照。

## 2. 从剪贴板、选区或文件添加

| 入口 | 操作 |
|---|---|
| `Ctrl+V` 或 `/image paste` | 读取系统剪贴板图片。终端拦截 Ctrl+V 时使用命令。普通文本粘贴仍按原有输入处理 |
| `Ctrl+G` 或 `/image capture` | 启动系统选区截图。选择区域完成后只加入草稿，不直接发送 |
| `/image add screens/a b.png` | 单独添加一张工作区图片。路径可以有空格，也可以使用双引号 |
| `@screens/a.png`、`@"screens/a b.png"` | 普通消息内附加，支持原有路径补全。代码示例、邮箱和 `@@` 转义不会作为图片读取 |
| F4 或 `/image` | 查看当前图片。仅管理附件时用 Enter 或 Esc 回到输入框。输入普通问题后再按 Enter 进入发送确认 |
| `/image remove 2`、`/image clear` | 按从 1 开始的序号移除，或清空所有图片及本次模型选择 |
| `/image model <id>` | 已附加图片时指定本次模型。用 `default` 恢复配置值，或在预览中按 `m` 编辑 |

聊天输入框里有待发图片时，Esc 优先清空图片，保留文字。建议在输入问题前使用斜杠命令添加图片。已有文字草稿可直接按快捷键。只输入图片路径会打开管理预览，需要补充普通消息才能发送。

图片不加入运行中的引导消息、临时问答、计划批准、任务恢复、斜杠命令参数或固定引用。请先发送或移除草稿图片，再切换会话或供应商。需要只读分析时，可以先执行 `/plan on`。

### 平台要求

- macOS 使用系统的 `osascript` 和 AppKit 读取 PNG，必要时将剪贴板 TIFF 转为 PNG。选区截图使用 `screencapture`，受系统录屏权限和终端环境限制。
- Linux 的 Wayland 剪贴板使用 `/usr/bin/wl-paste`，X11 使用 `/usr/bin/xclip`。选区截图使用 `/usr/bin/gnome-screenshot` 或 `/usr/bin/maim`。命令缺失或显示服务不可用时可直接添加工作区文件。
- 其他平台仍可使用文件输入。Baiji 不会自动安装程序、申请提升权限，或在选区截图不可用时改为静默截取全屏。

## 3. CLI 用法

```bash
# 离线检查附件顺序、类型、尺寸和大小，不加载模型或创建会话
baiji -e "比较这两张图" --image screens/before.png --image "screens/after update.png" --preview-refs

# 每个 --image 对应一张图片，按参数顺序发送
baiji -e "比较这两张图" --image screens/before.png --image "screens/after update.png" --plan

# 同时提供文本引用和图片，获取 JSON 结果
baiji -e "对照 @src/login.rs 解释界面" --refs --image screens/login.png --json

# 仅本次使用指定的同厂商视觉模型
baiji -e "提取图中的表头" --image screens/table.png --model glm-4.6v --stream-json
```

CLI 只通过显式 `--image` 加入图片。文本路径需要 `--refs`。离线 `--preview-refs` 的数组先列文本条目，再列图片元数据，图片条目包含 `kind`、`name`、`mime_type`、`bytes`、`width`、`height`，没有图片内容。预览命令和发送命令各自读取文件。

`--image` 需要 `-e`，不与 `-e /continue` 合用。图片请求可搭配 `--plan`、`--json`、`--stream-json`、`--output` 和已有会话。图片无效时机读错误码为 `images`，缺少视觉模型时为 `vision_model`，退出码为 1。结构化结果的 `model` 反映本次使用的模型。

## 4. 模型选择和持久化边界

全局 [vision 路由](model-routing.md) 可以为带图任务指定主模型和备用模型。预览手动选择或 CLI `--model` 优先于自动路由。未指定专用主模型时，全局配置和项目配置均可指定 `vision_model`，项目值优先。通过 [`/models`](model-profiles.md) 可以为不同供应商分别保存视觉模型。当前模型列表中的“图片输入”表示供应商明确声明了支持，未声明的模型会标为未知。

- TUI 优先使用预览里明确选择的模型，其次使用当前运行配置的 `vision_model`。通过 `/settings` 更改启动配置的视觉模型后需要重启。每次带图运行的工具循环共用视觉模型。成功、失败、取消或丢弃运行时都会恢复之前的对话模型和预算。
- CLI 优先使用本次 `--model`，其次使用 `vision_model`。当前一次性命令的接力和修复仍使用本次模型，图片只附加到初始运行。另起命令恢复会话时会重新解析配置。
- 未指定视觉模型时，Baiji 不会自行尝试其他厂商。桌面协议保留已有 `run/start.images` 合约和 `-32000` 错误。桌面 `status` 仍只读取全局配置。

| 检查 | 终端与 CLI 行为 |
|---|---|
| 文件范围 | 工作区内常规文件。相对路径或位于工作区内的绝对路径均可。拒绝越界、符号链接、受保护文件和已排除的路径 |
| 格式 | PNG、JPEG、GIF、WebP。校验扩展名、实际格式与解码结果 |
| 容量 | 每次最多 8 张，单张最多 20 MiB，合计最多 40 MiB。读取时再次限制实际字节数 |
| 解码 | 单边最多 16,384 像素，像素总数最多 2,400 万，解码器另有内存上限。缩略图按首帧绘制 |
| 失败处理 | 同批有一张不合格就不添加这批图片，已有草稿图片不变。检查期间按 Esc 取消等待 |
| 持久化 | 用户消息保留问题和每张图片的文件名占位行，如 `[图片：login.png]`。不将图片字段、原图 Base64、缩略图写入会话。截图使用私有临时目录，读取后释放 |

**发送前注意隐私。** 文件输入会发送原始字节，可能包含 EXIF、地理位置、隐藏帧等缩略图未显示的信息。请先自行处理敏感内容。供应商和网关会收到图片，普通模型回答及其复述的内容仍会进入会话。取消无法撤回已经发出的网络请求。图片大小也不直接等于供应商的 Token 或费用估算。

## 5. 验收

[应用层测试](../crates/baiji-app/src/vision/tests.rs)覆盖格式、限制、路径和模型恢复。[终端测试](../crates/baiji-tui/src/app/command_tests.rs)覆盖按键、快照和审批。[CLI 预检](../tests/preflight.rs)验证无配置离线预览和提前失败。[隔离脚本](../scripts/verify_images.py)使用合成图片、临时 HOME、伪终端和回环供应商验证多图顺序、工具循环、错误回显、取消及会话恢复。真实供应商入口见[集成说明](live-integration.md)。

```bash
cargo test --offline --locked -p baiji-app --lib vision::
cargo test --offline --locked -p baiji-tui --lib command_tests::image_
cargo build --offline --locked --release -p baiji
python3 -B scripts/verify_images.py
```
