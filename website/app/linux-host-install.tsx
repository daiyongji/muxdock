"use client";

import { useState } from "react";
import type { Locale } from "./landing-page";

const command = "curl -fsSL https://www.muxdock.com/install-host.sh | bash";
const initialize = `mkdir -p "$HOME/projects"
~/.local/bin/muxdock-hostctl --init \\
  --broker "wss://share.muxdock.com/projects/v1/ws" \\
  --root "$HOME/projects"`;
const start = `sudo loginctl enable-linger "$(id -un)"
~/.local/bin/muxdock-hostctl --check
~/.local/bin/muxdock-hostctl --enable --start`;

export function LinuxHostInstall({ locale }: { locale: Locale }) {
  const zh = locale === "zh";
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  async function copy() {
    try {
      await navigator.clipboard.writeText(command);
      setCopied(true);
      setCopyFailed(false);
    } catch {
      setCopyFailed(true);
    }
  }
  return (
    <section className="linux-host-install" id="linux-host" aria-labelledby="linux-host-title">
      <div className="linux-host-heading">
        <div>
          <span className="linux-host-preview">Preview</span>
          <h2 id="linux-host-title">Linux Server Host</h2>
          <p>{zh ? "让共享工程与 Agent 会话持续运行在你的服务器上。" : "Keep shared projects and Agent sessions running on your server."}</p>
        </div>
        <span className="linux-host-platforms">x86_64 · ARM64</span>
      </div>
      <p className="linux-host-requires">{zh ? "需要 Bash、curl、Python 3.11+ 和 systemd。使用普通账号安装，无需 Rust。" : "Requires Bash, curl, Python 3.11+ and systemd. Install as a regular user; Rust is not required."}</p>
      <div className="linux-host-command">
        <pre><code>{command}</code></pre>
        <button type="button" onClick={copy} aria-label={zh ? "复制 Linux Host 安装命令" : "Copy Linux Host install command"}>
          {copied ? (zh ? "已复制" : "Copied") : (zh ? "复制" : "Copy")}
        </button>
      </div>
      <p aria-live="polite" className="linux-host-hint">{copyFailed
        ? (zh ? "请选中上方命令手动复制。" : "Select the command above to copy it manually.")
        : (zh ? "自动选择架构并校验下载包，安装到 ~/.local/bin；初始化和启动由你明确执行。" : "Selects your architecture, verifies the download and installs to ~/.local/bin. Initialize and start when you are ready.")}</p>
      <div className="linux-host-links">
        <a href="/install-host.sh">{zh ? "查看安装脚本" : "Inspect install script"} ↗</a>
        <a href="/host/channels/preview/latest.json">{zh ? "版本与校验信息" : "Version and checksums"} ↗</a>
      </div>
      <details className="linux-host-setup">
        <summary>{zh ? "安装后：配置并启动 Host" : "After installation: configure and start the Host"}</summary>
        <p>{zh ? "先在同一服务账号下安装并登录需要的 Claude Code、Codex 或 OpenCode。下方命令使用官方中继；自建中继时，把 --broker 换成你的中继地址（需支持 /projects/v1/ws）。" : "Install and authenticate your chosen Claude Code, Codex or OpenCode tools under the same service account. The command below uses the official relay; to use your own, point --broker at a relay that supports /projects/v1/ws."}</p>
        <pre><code>{initialize}</code></pre>
        <p>{zh ? "保存初始化输出的管理员邀请链接。在 ~/.local/share/muxdock-host/config.toml 中只保留已安装工具的配置；使用 nvm 时，在 ~/.config/muxdock-host/environment 的 PATH 中加入 Node 所在目录。" : "Save the administrator invitation printed by initialization. Keep only installed tools in ~/.local/share/muxdock-host/config.toml. For nvm, add the Node directory to PATH in ~/.config/muxdock-host/environment."}</p>
        <p>{zh ? "由有权限的管理员开启 linger 后，检查并启用后台服务：" : "Have an authorized administrator enable linger, then check and enable the background service:"}</p>
        <pre><code>{start}</code></pre>
        <p>{zh ? "打开管理员邀请即可添加工程、邀请协作者。终端交互使用支持共享工程的 MuxDock 桌面客户端；网页提供运行管理。" : "Open the administrator invitation to add projects and invite collaborators. Terminal interaction requires a MuxDock desktop build with shared-project support; the browser provides management."}</p>
      </details>
    </section>
  );
}
