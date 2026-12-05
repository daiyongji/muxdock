# MuxDock

[English](README.md) | 简体中文

面向 AI Agent 的终端，支持 Windows 和 macOS。

MuxDock 让 Claude Code、Codex、OpenCode 等编程 Agent 和普通 shell 并排运行。
它知道哪个 Agent 正在工作、属于哪个项目、还剩多少上下文，以及远端会话是否健康。

![MuxDock 同时运行两个 Claude Code 会话和一次测试：Agent Dock 显示哪个会话还在运行，点击卡片即可打开对应会话](.github/demo.gif)

## 为什么做 MuxDock

同时开三四个编程 Agent，在普通终端里只能挨个切标签页：哪个已经跑完了？哪个在等你确认？
哪个上下文快用完了？远端主机上那个还活着吗？MuxDock 直接读取每个 Agent 自己的会话状态，
把答案放在一张卡片上。本地会话和 SSH 会话都一样，不用切标签页就能看清所有工作的进展。

## 功能

- **Agent Dock**：每个会话一张卡片。运行、等待、错误、上下文、模型、Git 变更和配额都在卡片上实时更新。
- **SSH**：复用你的 OpenSSH 配置和系统凭据。项目、Agent、Git、用量和实时状态通过 SSH 回到同一个 Dock。
- **Live Share**：端到端加密地共享正在运行的本地或 SSH 终端。协作者可以输入、发送附件、
  打开你允许的文件，但拿不到主机凭据。
- **布局**：分屏、拖放、多窗口，重新打开 MuxDock 时工作区自动恢复。
- **原生渲染**：基于 iced 和 wgpu 的 GPU 终端，不是 Electron 外壳。

![MuxDock 运行在 Windows 上：左侧是 Agent Dock，分屏中是 Claude Code、Codex 和一次测试运行](.github/screenshot.png)

## 平台

| 平台 | 支持级别 |
|---|---|
| Windows 11 及以上、macOS 14 及以上 | Tier 1 |
| Windows 10 21H2 及以上 | Tier 2 |
| Linux | 可以构建和运行，仅用于开发；不提供安装包 |

## 状态

MuxDock 处于预览阶段（0.1.x）。在 <https://www.muxdock.com/zh/download> 下载 Windows
`.msi` 或便携版 `.zip`，或 macOS `.dmg`（Apple 芯片或 Intel）。更新说明见
<https://www.muxdock.com/zh/changelog>。Windows 版本暂未做代码签名，Windows 11 的
智能应用控制（Smart App Control）可能拦截首次启动，下载页有处理办法。安装包如何构建和签名，见
[代码签名政策](https://www.muxdock.com/zh/code-signing/)。

## 构建

用 [rustup](https://rustup.rs) 安装 Rust stable（edition 2024，MSRV 1.100），然后：

```sh
cargo build --workspace
cargo run -p muxdock
```

- **Windows** 需要 MSVC 工具链（Visual Studio Build Tools，含 Windows SDK）。构建使用自带的
  `rust-lld` 链接，并静态链接 CRT（`.cargo/config.toml`）。
- **macOS** 需要 Xcode Command Line Tools。

SSH 功能要在远端主机上运行一个小 helper。普通的 `cargo build` 不会生成它，所以构建时会打印警告；
在打包 helper 之前，SSH 卡片会缺少大部分统计信息。见
[`CONTRIBUTING.md`](CONTRIBUTING.md#remote-helper)。

## 测试

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

改动合并前这三项都必须通过。CI 在 Windows 和 macOS 上运行它们（`.github/workflows/ci.yml`）。

## 参与贡献

欢迎提交 Bug 报告和设计反馈，见 [`CONTRIBUTING.md`](CONTRIBUTING.md)（英文）。
安全问题请按 [`SECURITY.md`](SECURITY.md) 的说明私下报告。

## 许可证

MuxDock 以 [MIT 许可证](LICENSE) 发布。所含 Rust crate 的许可声明见
[`packaging/licenses/ThirdPartyNotices.txt`](packaging/licenses/ThirdPartyNotices.txt)。
MuxDock 的名称和图标受 [`TRADEMARKS.md`](TRADEMARKS.md) 约束。
