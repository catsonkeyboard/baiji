# Baiji 0.3.0 发布前验收

2026-12-14。计划正式版本为 `0.3.0`，本轮构建 `0.3.0-rc.1` 供本地测试。[发布说明](../CHANGELOG.md)列出升级注意事项。仓库的工作区版本仍为 `0.2.0`，候选版本在打包副本中设置。未创建标签、上传软件或改动已安装的程序。

## 验收范围

| 项目 | 结果 |
| --- | --- |
| 工作区 | 1,025 项通过、0 项失败，其中 25 项使用临时 HTTP 或 MCP。另 2 项真实智谱测试以 Release 模式单独通过。基础脚本的 1,000 项和 11 项 Release 复测有重叠，不累加。 |
| macOS arm64 | 在 Apple Silicon 上运行启动、诊断、会话和回退测试。候选程序的 ad hoc 签名通过本机严格验证。 |
| Linux x86-64 musl | 交叉编译 Release CLI 和工作区测试目标，使用 `--no-run`。静态检查为 x86-64 ELF64，没有解释器或动态库依赖，GNU 栈不可执行。未启动 Docker，未在 Linux 上运行。 |
| 交互式终端 | 在隔离的 TTY 中运行候选程序，`/status` 能读取测试配置，问答和历史落盘正常。执行 `/quit` 后返回 0，恢复终端属性，退出括号粘贴模式和备用屏幕。Ghostty 图形窗口下的正常退出未单独证实。 |
| Pet 图形界面 | 使用隔离目录、实际 Pet.app、配套 agent-host 与候选程序。模型由本机回环接口模拟。气泡首问、续聊、拒绝写入、展开历史、新建会话和切回原会话均通过。两条会话的正文和上下文独立，拒绝状态已落盘，目标文件未创建。 |

Pet 面板在没有活动任务时，顶部摘要显示全局最近任务。切换会话后摘要可能与正文不同，复测确认发送请求使用了所选会话的上下文。此次未修改 Pet 工程。桌面测试使用合成输入，智谱测试通过独立的 CLI 用例执行。

## 内存与空闲恢复

[稳定性脚本](../scripts/stability.py)每秒发起一组 4 个并发请求，交替使用 8 个临时会话。各会话在首轮之后保持一轮历史，排除历史不断追加所带来的增长。采样对象为单个 `baiji serve` 进程。

```bash
python3 -B scripts/stability.py --binary "${RC_BIN:?}" \
  --rounds 900 --period 1 --fixed-history --idle-seconds 60
```

15 分钟负载期内完成 900 组、共 3,600 次回环请求。各会话在下一次请求前恢复到首轮快照，逐次核对回答和日志，不依赖最终文件中保留所有回复。31 次负载采样的数字文件描述符均为 11。

| 采样点 | 常驻内存（KiB） |
| --- | ---: |
| 第一组完成 | 25,456 |
| 第 1 分钟 | 26,656 |
| 第 5 分钟 | 27,216 |
| 第 10 分钟 | 27,760 |
| 第 15 分钟 | 28,064 |
| 再空闲 60 秒 | 27,984 |

三个 5 分钟窗口分别增加 1,760、544 和 304 KiB。空闲后减少 80 KiB，文件描述符仍为 11，`status` 返回就绪。关闭标准输入后进程正常退出。固定历史后 RSS 增速放缓，仅凭这次采样无法区分分配器保留的内存和持续泄漏。

## 从干净提交复建

使用 Apple Silicon 构建机和 Python 3.11 或更高版本。按[候选包准备步骤](release-candidate.md)准备 RustSec 公告库及审计工具。Linux 交叉编译需要 `x86_64-unknown-linux-musl` Rust 目标，以及 `x86_64-linux-musl-` 前缀的 GCC、G++、ar 和 readelf。可用 `llvm-readelf` 代替交叉工具链中的 readelf。

```bash
cargo fetch --locked --target aarch64-apple-darwin
cargo fetch --locked --target x86_64-unknown-linux-musl
bash scripts/preflight.sh
python3 -B scripts/package_rc.py 0.3.0-rc.1 --require-clean
python3 -B scripts/package_rc.py 0.3.0-rc.1 --require-clean --target x86_64-unknown-linux-musl
```

每次构建将压缩包和同名 `.sha256` 放在 `target/dist/<摘要前16位>/`。核验外层摘要后按[包内说明](rc-install.md)验证 `SHA256SUMS`。同名候选包以 `build.json` 中的 `base_commit`、`dirty=false`、`target` 和摘要区分。归档中保留本次输入、锁文件、可执行文件和公告库快照的信息。Linux 只执行静态检查，不能用 macOS 上的测试结果替代运行验收。

## 许可与分发检查

- 根据编译记录核对外部包及各自的注册表源码摘要。macOS 219 个，Linux 215 个，包含构建依赖和过程宏。Rust 标准库版权信息单独提供。检查了 AWS-LC、encoding_rs、unicode-ident 等组合许可声明与嵌套声明文件。详见包内 `dependencies.json`、`licenses/` 和 `rust/`。
- 两个目标的 `option-ext` 源码归档都包含在 `sources/` 下，可对照[Mozilla 分发说明](https://www.mozilla.org/en-US/MPL/2.0/FAQ/)和[Apache 2.0 许可条款](https://www.apache.org/licenses/LICENSE-2.0)复核。Linux 额外附带 [musl 1.2.5 版权文件](../licenses/musl-1.2.5-COPYRIGHT)，源码包与声明文件均按 [Buildroot 的哈希记录](https://lists.buildroot.org/pipermail/buildroot/2024-March/372259.html)核验。以上为工程核对，未作独立法律审查。
- Linux 初次打包时检测到 Tree-sitter 原生代码嵌入了本机构建目录。打包脚本已为 C 和 C++ 编译补充路径映射，放入归档前检查每个成员是否包含构建者主目录。

## macOS 签名和公证

下面的[本机检查](../scripts/check_macos_signing.sh)只核对已有签名、工具和签名身份数量，不会签名或上传。默认检查应用程序签名身份，若选择安装包分发再加 `--pkg`。

```bash
bash scripts/check_macos_signing.sh "${RC_BIN:?}"
bash scripts/check_macos_signing.sh "${RC_BIN:?}" --pkg
```

本机能够定位 codesign、notarytool、stapler 和 pkgbuild。两次检查均因缺少有效分发身份返回 1。直接分发命令行程序使用 Developer ID Application，选择签名安装包时还需要 Developer ID Installer。参见 [Apple 证书类型](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/)及[公证流程](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution/)。

正式分发前在确认过的构建上完成签名与时间戳验证，再生成包含新二进制摘要的清单和分发容器。获得上传授权后提交公证，核对结果，在支持的容器上装订并验证票据，最后重新计算包摘要并在独立系统上复测。当前候选包不具备正式分发签名或公证票据。
