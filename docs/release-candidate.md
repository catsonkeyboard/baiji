# Baiji 0.3.0-rc.1 本地验收记录

这里保留第一次隔离构建的记录。后续干净提交的 macOS 与 Linux 构建流程、分发检查和已知限制见[最终验收记录](final-acceptance.md)。同名包请核对对应目录的外部校验文件，以及包内的 `build.json`。

2026-12-14。面向 Apple Silicon 的本地候选包已通过下列测试。未创建 Git 标签、上传产物或改动已安装的用户程序。正式发布仍需确认版本和目标分发平台。

## 版本与变更说明

架构改造前的 `e23a48c` 和当前工作区都声明 `0.2.0`，本机仓库未发现历史版本标签。本次以该提交作为兼容性基线。考虑到运行时和 TUI 接口调整，建议下一正式版本使用 `0.3.0`。本次只在隔离副本中将 11 个工作区包同步设为 `0.3.0-rc.1`，使用[预发布版本标识](https://semver.org/)。脚本逐项核对依赖解析，拒绝候选版本号以外的锁文件变动。

- CLI、TUI 与桌面端共享运行和会话管理。新增只读 `--doctor` 与 JSON 诊断，`--sessions` 不再为查看空列表创建用户目录。
- 会话增加项目归属校验和写锁。中断后按 ID 恢复可确认的工具结果，保留原始 JSONL。重试已中断的写操作前应核对实际执行结果。
- 项目 MCP 配置必须经用户核对并显式信任。配置更改后需要重新确认。回退到旧版时，应先复核项目配置，旧版可能直接启动项目定义的 MCP 进程。
- 更新依赖并将时钟、会话和记忆时间处理切换至现有的 `time` 库。保持会话 ID 结构、UTC 偏移、原时间戳精度和记忆到期边界。

## 首次构建与核验

本次基于 `8faeb4f` 及未提交改动，使用 macOS 27.2.1、Rust/Cargo 1.98.1。包内 `build.json` 记录源文件快照摘要和工作区状态。正式发布需从确认过的干净提交重新构建，签名后重新计算摘要。

| 核对项 | 本次结果 |
| --- | --- |
| 文件 | `baiji-0.3.0-rc.1-aarch64-apple-darwin.tar.gz`，8,017,313 字节 |
| 归档 SHA-256 | `e79e1c0eb972a2941adaf44a7dc27229e3908b88120efb3bac92bb11666fad2f` |
| 可执行文件 SHA-256 | `b7e8054f2c0f6a80261131add370f0a6c18c2e9d9e6bc0d5a6a7a546234c7722` |
| 输入快照 SHA-256 | `a290246b3cbd17221472c50023b97fb551145a62dcc5b81bedaf8c555664f67f` |
| 文件清单 | 399 个归档成员，含内部校验清单。解压后 398 个被列文件的摘要全部匹配，唯一可执行文件是 `bin/baiji` |
| 本机验签 | `codesign --verify --strict` 通过。仅有 ad hoc 签名，未完成 Developer ID 签名与公证 |

## 依赖与许可

使用 `cargo-audit 0.23.0` 对照 [RustSec 公告库快照](https://github.com/RustSec/advisory-db/tree/2aa72f01d9f4cb3f1a61fc63604a78a6c08caee1)检查整个锁文件，没有忽略公告或按平台过滤。初检为 27 条漏洞记录、6 项健全性警告和 2 项停止维护警告。该统计是锁文件匹配数，部分依赖没有进入本机编译。

更新 TLS、HTTP、JSON、Markdown 与终端界面等依赖后，移除了通过 Hyper 引入的 `pin-utils`，并替换直接依赖的 [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)。工作区和候选包各有 383 个锁定包，其中 372 个来自注册表。复核结果为 0 条漏洞记录、0 项警告。扫描只覆盖该快照中的已知公告，详情见包内 `audit.json`。

根据 Cargo 编译产物整理了 219 个外部包版本，含构建工具和过程宏。逐个比对注册表源码包和锁文件摘要，记录许可证表达式、来源及声明文件。6 个缺少顶层 MIT 许可文件的 Tree-sitter 包按各自发布时的源码提交[补入许可声明](../licenses/tree-sitter.txt)。包内还包含 Rust 标准库版权材料，以及 [MPL-2.0](https://www.mozilla.org/en-US/MPL/2.0/FAQ/) 组件 `option-ext` 的未修改源码归档。此清单用于分发复核，未对每个嵌入式第三方组件做独立法律审查。

## 验收结果

- 工作区完整测试通过 1,025 项，失败 0 项，另 2 项智谱测试单独执行并通过。基础脚本通过的 1,000 项已包含在完整测试中。格式、严格 Clippy、文档构建和候选包的 11 项 Release 启动与诊断测试通过。
- 在 UTC 与 Asia/Shanghai 两个时区验证时钟工具。时间兼容测试覆盖零、三、六、九位小数，以及带时区记忆在到期瞬间失效。
- 从解压后的程序调用智谱 Coding 接口，读取临时文件，改写文件后跨进程继续原会话，无需重新读取即可复述原编号。
- 解压后的程序通过本地断流、限流、异常退出、大输出分页及 160 次并发请求复测。升级演练由基线程序生成会话，候选版续写，再切回基线继续同一会话，最后用升级前快照的独立副本恢复。逐步核对实际模型请求中的历史、有效记忆、会话前缀和配置字节。旧版读取时会清理已过期的记忆，候选版只读时不改写记忆文件。

## 复测步骤

在仓库根目录执行。准备 Python 3.11+、Rust 工具链和锁定的 macOS 构建依赖。首次准备审计工具与公告库需要网络，后续构建和审计使用本机缓存。

```bash
cargo fetch --locked --target aarch64-apple-darwin
cargo install cargo-audit --locked --version 0.23.0 --root "$PWD/target/release-tools"
git clone --depth=1 https://github.com/RustSec/advisory-db.git target/release-tools/advisory-db
```

已准备好公告库时，用 `git -C target/release-tools/advisory-db pull --ff-only` 刷新。记录当次快照提交。运行[基础检查](release-preflight.md)和[候选包脚本](../scripts/package_rc.py)。

```bash
bash scripts/preflight.sh
python3 -B scripts/package_rc.py 0.3.0-rc.1
```

脚本在 `target/dist/<摘要前16位>/` 输出压缩包和同名 `.sha256` 文件。参照包内[安装说明](rc-install.md)核验。保留待切换的两个可执行文件，进入原项目目录后使用绝对路径分别检查版本和会话。下列演练要求允许临时回环 HTTP 和 `baiji serve`，`RC_BIN` 指向已验证的解压文件，`OLD_BIN` 指向可信基线。

```bash
python3 -B scripts/stability.py --binary "${RC_BIN:?}" --previous "${OLD_BIN:?}" --rounds 40 --period 0.1
```

## 正式分发前

保留旧二进制与私有数据快照，停止仍在写入的客户端后再切换。回退优先切换二进制，若需恢复数据，先在独立目录验证并核对升级后的新增记录。真实用户目录没有参与本次演练。

第一次隔离构建只准备了 macOS Apple Silicon 的 CLI 包，未执行 crates.io 发布。后续测试进度见[稳定性记录](stability.md)和[最终验收记录](final-acceptance.md)。
