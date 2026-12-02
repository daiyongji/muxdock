import Link from "next/link";
import type { Locale } from "./landing-page";

/* eslint-disable @next/next/no-img-element */

const copy = {
  en: {
    title: "Release notes",
    description: "What’s new in MuxDock.",
    summary: "Smoother terminal updates, familiar text editing, and more reliable remote sessions.",
    download: "Download MuxDock",
    home: "MuxDock home",
    language: "Language",
    sections: [
      ["Terminal rendering", [
        "Reduced unnecessary redraws when Claude Code updates its screen, and fixed expired redraw requests that could keep the interface repainting.",
        "Closing terminal search returns keyboard focus to the terminal so you can continue typing immediately.",
      ]],
      ["Editing and session navigation", [
        "Windows text fields now support familiar selection, mouse editing, context menus, and undo/redo behavior.",
        "The command palette searches saved session history within the selected project, making earlier conversations easier to reopen.",
        "Codex’s Agent Dock context meter now honors the configured context-window size.",
      ]],
      ["Live Share and browser access", [
        "Resuming a shared session can reclaim a stale host connection instead of failing while the old connection remains half open.",
        "Live Remote in the browser now displays terminal cell colors and text attributes, with a more compact layout that gives the terminal more room on small screens.",
        "The browser shows Agent Dock activity and usage information, preserves incoming frame order, and sends Escape using the host terminal’s input mode.",
      ]],
      ["Install this release", [
        "Windows: x64 MSI installer or Portable ZIP. macOS: separate DMGs for Apple silicon and Intel.",
        "Requires Windows 10 21H2+ or macOS 12+. Download the package for your computer to install this version; these packages use manual updates.",
      ]],
    ],
  },
  zh: {
    title: "更新说明",
    description: "了解 MuxDock 的最新改进。",
    summary: "减少终端多余重绘，完善文本编辑，让远程会话连接更可靠。",
    download: "下载 MuxDock",
    home: "MuxDock 首页",
    language: "语言",
    sections: [
      ["终端渲染", [
        "合并 Claude Code 屏幕变化触发的重复刷新，修复过期重绘请求导致界面持续刷新的问题，减少不必要的渲染工作。",
        "关闭终端搜索后，键盘焦点自动回到终端，可以直接继续输入。",
      ]],
      ["文本编辑与会话导航", [
        "Windows 输入框完善了文本选择、鼠标编辑、右键菜单及撤销／重做，操作更符合系统习惯。",
        "命令面板支持搜索当前所选项目的历史会话，方便重新打开之前的对话。",
        "Codex 的 Agent Dock 上下文用量现在会遵循配置的上下文窗口大小。",
      ]],
      ["Live Share 与浏览器访问", [
        "恢复共享会话时，可以接替残留的主机连接，修复旧连接处于半断开状态时无法恢复的问题。",
        "浏览器 Live Remote 支持终端单元格颜色与文字样式，并压缩外围界面，让小屏幕留出更多终端空间。",
        "浏览器端新增 Agent Dock 活动与用量信息，修复接收画面顺序问题，并根据主机输入模式发送 Escape。",
      ]],
      ["安装此版本", [
        "Windows 提供 x64 MSI 安装包和 Portable ZIP；macOS 分别提供 Apple 芯片和 Intel 的 DMG 安装包。",
        "系统要求为 Windows 10 21H2+ 或 macOS 12+。请下载适合自己电脑的安装包手动更新至此版本。",
      ]],
    ],
  },
} as const;

export function ReleaseNotesPage({ locale }: { locale: Locale }) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  const download = `${home}download/`;
  return (
    <main className="release-notes-page" lang={locale === "zh" ? "zh-CN" : "en"}>
      <header className="site-header">
        <div className="header-inner">
          <Link className="brand" href={home} aria-label={t.home}>
            <img src="/muxdock-icon.svg" alt="" />
            <span>MuxDock</span>
          </Link>
          <nav className="language-switch" aria-label={t.language}>
            <Link href="/changelog/" lang="en" aria-current={locale === "en" ? "page" : undefined}>EN</Link>
            <Link href="/zh/changelog/" lang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>中文</Link>
          </nav>
          <Link className="header-cta" href={download}>{t.download}</Link>
        </div>
      </header>
      <div className="release-notes-content section-shell">
        <h1>{t.title}</h1>
        <p className="release-notes-intro">{t.description}</p>
        <article id="v0.1.4">
          <div className="release-notes-meta">
            <h2>v0.1.4</h2>
            <time dateTime="2026-09-09">2026-09-09</time>
          </div>
          <p className="release-notes-summary">{t.summary}</p>
          {t.sections.map(([title, items]) => (
            <section key={title}>
              <h3>{title}</h3>
              <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul>
            </section>
          ))}
          <Link className="download-back-link" href={download}>{t.download} →</Link>
        </article>
      </div>
    </main>
  );
}