import type { Metadata } from "next";
import Link from "next/link";
import type { DownloadRelease } from "./download-release";
import { JsonLd } from "./json-ld";
import { latestRelease, pageMetadata, repositoryUrl, screenshotPath, siteUrl, type Locale } from "./site";

/* Decorative product mockups use the repository's small SVG assets directly. */
/* eslint-disable @next/next/no-img-element */

export type { Locale };

const copy = {
  en: {
    meta: {
      title: "MuxDock — Native terminal for Claude Code, Codex & OpenCode",
      description:
        "Free, open-source terminal for Windows and macOS that shows what every Claude Code, Codex and OpenCode session is doing: status, context, Git and usage limits, locally or over SSH.",
      keywords: [
        "MuxDock",
        "Claude Code terminal",
        "Codex CLI",
        "OpenCode",
        "AI coding agents",
        "multiple Claude Code sessions",
        "agent terminal",
        "terminal for Windows",
        "terminal for macOS",
        "SSH terminal",
        "terminal sharing",
        "open source terminal",
      ],
    },
    labels: {
      home: "MuxDock home",
      mainNav: "Main navigation",
      openNav: "Open navigation",
      productPreview: "MuxDock product interface preview",
      launchPreview: "MuxDock session launch flow",
      supportedAgents: "Supported agents",
      language: "Language",
      footerNav: "Site links",
    },
    nav: {
      agents: "Agent Dock",
      share: "Live Share",
      features: "Features",
      faq: "FAQ",
      changelog: "Changelog",
      github: "GitHub",
      download: "Download",
    },
    hero: {
      eyebrow: "FREE & OPEN SOURCE · WINDOWS + MACOS",
      titleLead: "Your AI agents",
      titleRest: "deserve a real ",
      titleAccent: "workbench.",
      description:
        "MuxDock is a native terminal for running Claude Code, Codex and OpenCode side by side. Every session gets a live card—running, waiting or done, context left, model, Git changes and usage limits—on your machine or over SSH.",
      primary: "Download free",
      secondary: "View on GitHub",
      latest: "Latest",
    },
    providers: "One workbench for the tools you already use",
    intro: {
      kicker: "BUILT AROUND THE WORK",
      title: "A terminal should know more than which process is open.",
      body: "MuxDock reads each agent's own session data—Claude Code transcripts, Codex rollouts, OpenCode's database—so it knows which agent is working, which project it belongs to, how much context is left, and whether remote sessions are healthy.",
      detail: "What you get is not more tabs. It is a live map of the work.",
      screenshotAlt:
        "MuxDock on Windows: the Agent Dock lists a Claude Code session with its model, Git changes, context and 5-hour and weekly limits, next to split panes running Claude Code, Codex and a test run.",
      screenshotCaption: "The real app on Windows: Claude Code, Codex and a test run in split panes, the Agent Dock on the left.",
    },
    agents: {
      title: ["Stop guessing", "who is still running."],
      body: "Running, waiting or failed, what the agent is doing right now, context, model, Git changes and your 5-hour and weekly limits—on one card that keeps itself up to date. Click it to jump into the session.",
      bullets: [
        "Claude Code / Codex / OpenCode",
        "The same card for local and SSH sessions",
        "Titles follow /rename and /resume",
      ],
    },
    share: {
      title: ["Share the work,", "not your credentials."],
      body: "Turn a running local or SSH terminal into an end-to-end encrypted link that opens in MuxDock or any browser, phones included. Viewers can type, send files and queue input; the key stays in the link, so the relay never sees your terminal.",
      capabilities: ["Browser + phone", "Attachments", "E2EE"],
      viewers: ["Viewer 01", "Phone"],
    },
    remote: {
      title: ["Remote, with the same", "context as local."],
      body: "Reuse your OpenSSH config and system credentials. One connection per host brings project, agent, Git, usage and live status back into the same Dock, and dropping a file into an SSH session uploads it to the host.",
      details: ["OpenSSH config", "Agent status", "Git + worktree", "Drag-and-drop upload"],
    },
    layout: {
      title: ["Splits, tabs, multiple windows.", "Your layout comes back with you."],
      body: "A GPU-rendered terminal with persistent workspaces, a command palette for commands and prompt history, and themes that keep every agent, shell and task where it belongs.",
    },
    highlights: {
      kicker: "MORE IN THE BOX",
      title: ["Built for agents that run for hours,", "not minutes."],
      body: "The parts that matter once your agents work through the night, on several machines, with other people watching.",
      items: [
        {
          icon: "/icons/host.svg",
          tag: "LINUX SERVER HOST",
          title: "Shared projects on your own server",
          body: "Install the Linux Server Host with one command and keep project sessions running on your server. Invite collaborators with a link; tabs reconnect by themselves after sleep or a network change.",
          link: "Install the Host",
        },
        {
          icon: "/icons/stopwatch.svg",
          tag: "SCHEDULED INPUT",
          title: "Send a prompt later, or on repeat",
          body: "Every 30 minutes, five times, or until 18:00. MuxDock sends only when the agent is ready, and Live Share tabs take scheduled input too.",
        },
        {
          icon: "/icons/subagent.svg",
          tag: "SESSION CONNECT",
          title: "Let your agents talk to each other",
          body: "Connect two running sessions in one dialog, even on different SSH hosts, and their agents can send each other messages through MuxDock.",
        },
        {
          icon: "/icons/activity.svg",
          tag: "CAPACITY RETRY",
          title: "Codex keeps going after a capacity error",
          body: "When a Codex turn ends on a model-capacity error, MuxDock types continue for you, once, and never into a turn Codex is still retrying.",
        },
        {
          icon: "/icons/live-share.svg",
          tag: "ENCRYPTION",
          title: "End-to-end encrypted, post-quantum ready",
          body: "Live Share and shared projects are end-to-end encrypted. Relay links prefer hybrid post-quantum TLS, and shared-project channels add ML-KEM-768 keys.",
        },
        {
          icon: "/icons/terminal.svg",
          tag: "PRIVATE + OPEN",
          title: "No account. No telemetry. MIT licensed.",
          body: "MuxDock is built in the open, relay included. It updates itself with signed packages, and you choose when to install them.",
        },
      ],
    },
    workflow: {
      kicker: "ZERO-FRICTION TO WORK",
      title: ["Less ceremony between project and agent.", "More progress."],
      body: "Choose a project, agent, and target. MuxDock restores the session, enters the directory, and brings the work state back with it.",
      points: [
        ["Projects are first-class", "Manage local, WSL, and SSH targets together"],
        ["Resume whenever you need", "Recent sessions bind to real agent history"],
        ["Status leaves the terminal", "The Dock reports changes as they happen"],
      ],
      chooseProject: "Choose project",
      chooseAgent: "Choose agent",
      chooseTarget: "Choose target",
      sessionReady: "Session ready",
    },
    native: {
      kicker: "NATIVE BY DESIGN",
      title: ["Not an Electron shell.", "A terminal rebuilt for agents."],
      specs: [
        ["Rust", "A stable, controllable core"],
        ["iced", "Native cross-platform UI"],
        ["wgpu", "GPU terminal rendering"],
        ["MIT", "Free and open source"],
      ],
    },
    faq: {
      kicker: "FAQ",
      title: "Questions, answered.",
      items: [
        {
          q: "What is MuxDock?",
          a: "MuxDock is a free, open-source terminal for Windows and macOS built for running AI coding agents. It runs Claude Code, Codex and OpenCode next to ordinary shells and gives every session a live card in the Agent Dock: whether it is running, waiting for you or finished, how much context is left, which model it uses, its Git changes and your plan's usage limits.",
        },
        {
          q: "Which agents and shells does it work with?",
          a: "Claude Code, OpenAI Codex and OpenCode get full status cards. Any other command-line program or shell, such as PowerShell, bash or zsh, runs in an ordinary terminal tab. MuxDock does not bundle the agents: install and sign in to them as usual.",
        },
        {
          q: "How does MuxDock know an agent's status, context and limits?",
          a: "It reads each agent's own session data (Claude Code's session files and transcripts, Codex rollout files and OpenCode's database) instead of guessing from the screen. The 5-hour and weekly limits come from the same usage endpoints the CLIs use, with the sign-in they already stored.",
        },
        {
          q: "Does it work with agents on remote servers over SSH?",
          a: "Yes. MuxDock uses your OpenSSH configuration and keys, keeps one connection per host, and runs a small helper on the host so remote cards show the same status, context, Git and usage as local ones. Dropping or pasting a file into an SSH session uploads it to the host.",
        },
        {
          q: "Is MuxDock free and open source?",
          a: "Yes. MuxDock is released under the MIT License, and its source code, including the Live Share relay, is on GitHub. There is no account and no paid tier.",
        },
        {
          q: "Does MuxDock collect telemetry?",
          a: "No. It collects no telemetry, analytics or crash reports. It contacts www.muxdock.com to check for updates (you can turn this off), Anthropic and OpenAI to show your usage limits, the relay only while you share, and the SSH hosts you configure.",
        },
        {
          q: "How does Live Share keep my terminal private?",
          a: "A Live Share link carries its key in the part of the URL that browsers never send to a server, so the relay only forwards encrypted frames it cannot read. Viewers can type and send files, but they never receive your SSH keys or other credentials.",
        },
        {
          q: "Does MuxDock run on Linux?",
          a: "MuxDock builds and runs on Linux for development, but there are no Linux desktop packages yet. The Linux Server Host, which keeps shared projects and agent sessions running on your server, installs with one command from the download page.",
        },
        {
          q: "Why does Windows warn me when I open the installer?",
          a: "The Windows packages are not code-signed yet, so SmartScreen may say “Windows protected your PC” (choose More info, then Run anyway), and Smart App Control on Windows 11 can block them. The download page lists each file's SHA-256 checksum and what to do. Updates installed from inside the app are always signed.",
        },
      ],
    },
    release: {
      badge: "FREE · OPEN SOURCE · MIT",
      title: ["Free and open source.", "Ready for Windows and macOS."],
      body: "Get the Windows MSI or portable ZIP, or the macOS DMG for Apple silicon or Intel. MuxDock checks for signed updates from inside the app. It is a 0.1.x preview built in the open: bug reports and ideas are welcome on GitHub.",
      downloads: "Download MuxDock",
      source: "Source on GitHub",
      notes: "Release notes",
      mark: "OPEN SOURCE",
    },
    footer: "Agent-native terminal for Windows and macOS.",
    codeSigning: "Code signing policy",
    applicationDescription:
      "Native terminal for Windows and macOS that runs Claude Code, Codex and OpenCode side by side and shows each session's status, context, model, Git changes and usage limits, locally or over SSH.",
    operatingSystem: "Windows 10 21H2 or later, macOS 12 or later",
  },
  zh: {
    meta: {
      title: "MuxDock — 为 Claude Code、Codex、OpenCode 打造的原生终端",
      description:
        "免费开源的 Windows 与 macOS 原生终端：同时运行多个 Claude Code、Codex 和 OpenCode 会话，每个会话的运行状态、上下文、Git 改动和用量额度一目了然，本地和 SSH 远端都支持。",
      keywords: [
        "MuxDock",
        "Claude Code 终端",
        "Codex",
        "OpenCode",
        "AI 编程 Agent",
        "多个 Claude Code 会话",
        "Agent 终端",
        "Windows 终端",
        "macOS 终端",
        "SSH 终端",
        "终端共享",
        "开源终端",
      ],
    },
    labels: {
      home: "MuxDock 首页",
      mainNav: "主导航",
      openNav: "打开导航",
      productPreview: "MuxDock 产品界面示意",
      launchPreview: "MuxDock 启动流程示意",
      supportedAgents: "支持的 Agent",
      language: "语言",
      footerNav: "站点链接",
    },
    nav: {
      agents: "Agent Dock",
      share: "Live Share",
      features: "功能",
      faq: "常见问题",
      changelog: "更新说明",
      github: "GitHub",
      download: "下载",
    },
    hero: {
      eyebrow: "免费开源 · WINDOWS + MACOS",
      titleLead: "你的 AI Agent，",
      titleRest: "值得一个真正的",
      titleAccent: "工作台。",
      description:
        "MuxDock 是一款原生终端，专为同时运行 Claude Code、Codex 和 OpenCode 而设计。每个会话一张实时卡片：在运行、在等你还是已完成，剩余上下文、模型、Git 改动和用量额度一目了然，本地和 SSH 远端都一样。",
      primary: "免费下载",
      secondary: "在 GitHub 查看",
      latest: "最新版",
    },
    providers: "一套工作台，连接你已经在用的工具",
    intro: {
      kicker: "BUILT AROUND THE WORK",
      title: "终端不该只知道你打开了一个进程。",
      body: "MuxDock 读取每个 Agent 自己的会话数据（Claude Code 的对话记录、Codex 的 rollout、OpenCode 的数据库），所以知道哪个 Agent 正在工作、它在哪个项目、还剩多少上下文，以及远端会话是否健康。",
      detail: "你看到的不是更多标签页，而是一张实时的工作地图。",
      screenshotAlt:
        "Windows 上的 MuxDock：左侧 Agent Dock 显示一个 Claude Code 会话的模型、Git 改动、上下文以及 5 小时和每周额度，右侧分屏运行 Claude Code、Codex 和一次测试。",
      screenshotCaption: "Windows 上的真实界面：Claude Code、Codex 和测试分屏运行，左侧是 Agent Dock。",
    },
    agents: {
      title: ["别再猜", "谁还在跑。"],
      body: "运行、等待还是出错，Agent 此刻在做什么，上下文、模型、Git 变更，以及 5 小时和每周额度，都在一张自动更新的卡片上。点一下卡片，直接进入那个会话。",
      bullets: [
        "Claude Code / Codex / OpenCode",
        "本地与 SSH 会话同一张卡片",
        "标题跟随 /rename 和 /resume",
      ],
    },
    share: {
      title: ["共享现场，", "不是共享凭据。"],
      body: "把正在运行的本地或 SSH 终端变成一个端到端加密的链接，用 MuxDock 或任意浏览器都能打开，手机也行。对方可以协作输入、发送文件、安排定时输入；密钥只在链接里，中继看不到你的终端内容。",
      capabilities: ["浏览器 + 手机", "附件", "端到端加密"],
      viewers: ["观看者 01", "手机"],
    },
    remote: {
      title: ["远端，也像本地一样", "有上下文。"],
      body: "复用 OpenSSH 配置与系统凭据。每台主机一条连接，把项目、Agent、Git、用量和实时状态带回同一个 Dock；把文件拖进 SSH 会话，就会上传到那台主机。",
      details: ["OpenSSH 配置", "Agent 状态", "Git + worktree", "拖放上传"],
    },
    layout: {
      title: ["分屏、标签页、多窗口。", "布局跟着你回来。"],
      body: "GPU 渲染的终端、可持久化的工作区、能搜命令和历史提示词的命令面板，以及多套主题，让 Agent、shell 和任务各就各位。",
    },
    highlights: {
      kicker: "MORE IN THE BOX",
      title: ["为一跑就是几个小时的 Agent，", "而不是几分钟。"],
      body: "当 Agent 通宵工作、分布在好几台机器上、还有别人在旁边看着时，真正用得上的那些功能。",
      items: [
        {
          icon: "/icons/host.svg",
          tag: "LINUX SERVER HOST",
          title: "共享工程，跑在你自己的服务器上",
          body: "一条命令安装 Linux Server Host，让工程会话持续运行在你的服务器上。用邀请链接拉协作者加入；电脑睡眠或换网络后，标签页会自己重连。",
          link: "安装 Host",
        },
        {
          icon: "/icons/stopwatch.svg",
          tag: "SCHEDULED INPUT",
          title: "定时发送，或按间隔重复发送",
          body: "每 30 分钟一次、共发 5 次，或到 18:00 为止。只在 Agent 空闲时发送，Live Share 标签页也能用。",
        },
        {
          icon: "/icons/subagent.svg",
          tag: "SESSION CONNECT",
          title: "让你的 Agent 互相对话",
          body: "在一个对话框里连接两个正在运行的会话，哪怕它们在不同的 SSH 主机上，两边的 Agent 就能通过 MuxDock 互发消息。",
        },
        {
          icon: "/icons/activity.svg",
          tag: "CAPACITY RETRY",
          title: "Codex 遇到容量不足也能接着跑",
          body: "Codex 因模型容量不足而结束一轮时，MuxDock 自动替你输入 continue：只重试一次，也绝不打断 Codex 自己还在进行的重试。",
        },
        {
          icon: "/icons/live-share.svg",
          tag: "ENCRYPTION",
          title: "端到端加密，支持后量子密钥",
          body: "Live Share 与共享工程都端到端加密。到中继的连接优先使用混合后量子 TLS，共享工程通道还会加入 ML-KEM-768 密钥。",
        },
        {
          icon: "/icons/terminal.svg",
          tag: "PRIVATE + OPEN",
          title: "无需账号，没有遥测，MIT 开源",
          body: "MuxDock 公开开发，中继代码也在仓库里。应用内更新都带签名，何时安装由你决定。",
        },
      ],
    },
    workflow: {
      kicker: "ZERO-FRICTION TO WORK",
      title: ["从项目到 Agent，", "少一点仪式，多一点进展。"],
      body: "选择项目、Agent 和运行位置。MuxDock 负责恢复会话、进入目录并把工作状态带回来。",
      points: [
        ["项目是一等公民", "本地、WSL 与 SSH 目标统一管理"],
        ["会话随时续上", "最近会话与真实 Agent 历史绑定"],
        ["状态不再藏在终端里", "任务一有变化，Dock 立即告诉你"],
      ],
      chooseProject: "选择项目",
      chooseAgent: "选择 Agent",
      chooseTarget: "选择位置",
      sessionReady: "会话就绪",
    },
    native: {
      kicker: "NATIVE BY DESIGN",
      title: ["不是 Electron 外壳。", "是一台为 Agent 重做的终端。"],
      specs: [
        ["Rust", "稳定、可控的核心"],
        ["iced", "原生跨平台界面"],
        ["wgpu", "GPU 终端渲染"],
        ["MIT", "免费、开源"],
      ],
    },
    faq: {
      kicker: "FAQ",
      title: "常见问题",
      items: [
        {
          q: "MuxDock 是什么？",
          a: "MuxDock 是一款免费开源的 Windows 与 macOS 原生终端，为运行 AI 编程 Agent 而设计。它让 Claude Code、Codex、OpenCode 和普通 shell 并排运行，并在 Agent Dock 里给每个会话一张实时卡片：在运行、在等你还是已完成，剩余多少上下文、用的哪个模型、Git 改动，以及你的套餐用量额度。",
        },
        {
          q: "支持哪些 Agent 和 shell？",
          a: "Claude Code、OpenAI Codex 和 OpenCode 有完整的状态卡片。其他命令行程序和 shell（PowerShell、bash、zsh 等）在普通终端标签页里运行。MuxDock 不内置这些 Agent，请照常安装并登录。",
        },
        {
          q: "MuxDock 怎么知道 Agent 的状态、上下文和额度？",
          a: "它读取每个 Agent 自己的会话数据（Claude Code 的会话文件和对话记录、Codex 的 rollout 文件、OpenCode 的数据库），而不是从屏幕上猜。5 小时和每周额度来自这些 CLI 本身使用的用量接口，用的是它们已经保存的登录凭据。",
        },
        {
          q: "能管理 SSH 远端服务器上的 Agent 吗？",
          a: "可以。MuxDock 使用你的 OpenSSH 配置和密钥，每台主机保持一条连接，并在主机上运行一个小的辅助程序，所以远端卡片和本地一样显示状态、上下文、Git 和用量。把文件拖放或粘贴到 SSH 会话里，就会上传到那台主机。",
        },
        {
          q: "MuxDock 免费吗？开源吗？",
          a: "免费，也开源。MuxDock 以 MIT 许可证发布，源代码（包括 Live Share 中继）都在 GitHub 上。没有账号系统，也没有付费版。",
        },
        {
          q: "MuxDock 会收集使用数据吗？",
          a: "不会。它不收集遥测、统计或崩溃报告。它只会连接 www.muxdock.com 检查更新（可以关闭）、连接 Anthropic 和 OpenAI 显示你的用量额度、在你共享时连接中继，以及连接你配置的 SSH 主机。",
        },
        {
          q: "Live Share 怎么保证终端内容不被看到？",
          a: "Live Share 链接把密钥放在网址中浏览器永远不会发给服务器的那一部分，所以中继只转发它读不懂的加密数据。观看者可以输入、发送文件，但拿不到你的 SSH 密钥或其他凭据。",
        },
        {
          q: "MuxDock 支持 Linux 吗？",
          a: "MuxDock 可以在 Linux 上编译运行，用于开发，但暂时没有 Linux 桌面安装包。用于让共享工程和 Agent 会话在服务器上持续运行的 Linux Server Host，可以在下载页用一条命令安装。",
        },
        {
          q: "为什么打开安装包时 Windows 会提示风险？",
          a: "Windows 安装包暂时没有代码签名，所以 SmartScreen 可能提示“Windows 已保护你的电脑”（点「更多信息」，再点「仍要运行」），Windows 11 的智能应用控制也可能拦截。下载页列出了每个文件的 SHA-256 校验值和处理步骤。从应用内安装的更新始终带签名。",
        },
      ],
    },
    release: {
      badge: "免费 · 开源 · MIT",
      title: ["免费，开源。", "Windows 与 macOS 现在就能用。"],
      body: "Windows 提供 MSI 安装包和 Portable ZIP，macOS 分别提供 Apple 芯片和 Intel 的 DMG。应用内会自动检查带签名的更新。MuxDock 目前是公开开发的 0.1.x 预览版，欢迎到 GitHub 提问题和建议。",
      downloads: "下载 MuxDock",
      source: "GitHub 源代码",
      notes: "更新说明",
      mark: "开源",
    },
    footer: "面向 Windows 与 macOS 的 Agent 原生终端。",
    codeSigning: "代码签名政策",
    applicationDescription:
      "Windows 与 macOS 原生终端：让 Claude Code、Codex 和 OpenCode 并排运行，实时显示每个会话的状态、上下文、模型、Git 改动和用量额度，本地和 SSH 远端都支持。",
    operatingSystem: "Windows 10 21H2 或更高版本，macOS 12 或更高版本",
  },
} as const;

type SiteCopy = (typeof copy)[Locale];

function routes(locale: Locale) {
  const home = locale === "zh" ? "/zh/" : "/";
  return {
    home,
    download: `${home}download/`,
    changelog: `${home}changelog/`,
    codeSigning: `${home}code-signing/`,
  };
}

export function landingMetadata(locale: Locale): Metadata {
  const { meta } = copy[locale];
  return pageMetadata({
    locale,
    paths: { en: "/", zh: "/zh/" },
    title: meta.title,
    description: meta.description,
    keywords: [...meta.keywords],
  });
}

function structuredData(locale: Locale, version: string | undefined) {
  const t = copy[locale];
  const r = routes(locale);
  const inLanguage = locale === "zh" ? "zh-CN" : "en";
  return {
    "@context": "https://schema.org",
    "@graph": [
      {
        "@type": "WebSite",
        "@id": `${siteUrl}/#website`,
        name: "MuxDock",
        url: `${siteUrl}/`,
        inLanguage: ["en", "zh-CN"],
      },
      {
        "@type": "SoftwareApplication",
        "@id": `${siteUrl}/#software`,
        name: "MuxDock",
        description: t.applicationDescription,
        url: `${siteUrl}${r.home}`,
        downloadUrl: `${siteUrl}${r.download}`,
        releaseNotes: `${siteUrl}${r.changelog}`,
        ...(version ? { softwareVersion: version } : {}),
        applicationCategory: "DeveloperApplication",
        applicationSubCategory: "Terminal emulator",
        operatingSystem: t.operatingSystem,
        isAccessibleForFree: true,
        license: "https://opensource.org/licenses/MIT",
        offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
        image: `${siteUrl}/og.png`,
        screenshot: `${siteUrl}${screenshotPath}`,
        featureList: t.highlights.items.map((item) => item.title),
        inLanguage,
        sameAs: [repositoryUrl],
      },
      {
        "@type": "FAQPage",
        "@id": `${siteUrl}${r.home}#faq`,
        inLanguage,
        mainEntity: t.faq.items.map((item) => ({
          "@type": "Question",
          name: item.q,
          acceptedAnswer: { "@type": "Answer", text: item.a },
        })),
      },
    ],
  };
}

const agents = [
  {
    name: "Claude Code",
    icon: "/icons/claude-code.svg",
    status: "Running",
    tone: "running",
    project: "muxdock",
    branch: "feat/settings-ui-v2",
    context: 68,
  },
  {
    name: "Codex",
    icon: "/icons/codex.svg",
    status: "Waiting",
    tone: "waiting",
    project: "share-runtime",
    branch: "main +3 −1",
    context: 31,
  },
  {
    name: "OpenCode",
    icon: "/icons/opencode.svg",
    status: "Idle",
    tone: "idle",
    project: "website",
    branch: "main",
    context: 12,
  },
];

const providerMarks = [
  { name: "Claude Code", icon: "/icons/claude-code.svg", className: "claude" },
  { name: "Codex", icon: "/icons/codex.svg", className: "codex" },
  { name: "OpenCode", icon: "/icons/opencode.svg", className: "opencode" },
];

function Brand({ compact = false, homeLabel }: { compact?: boolean; homeLabel: string }) {
  return (
    <a className="brand" href="#top" aria-label={homeLabel}>
      <img src="/muxdock-icon.svg" alt="" width={30} height={30} />
      {!compact && <span>MuxDock</span>}
    </a>
  );
}

function LanguageSwitch({ locale, label }: { locale: Locale; label: string }) {
  return (
    <nav className="language-switch" aria-label={label}>
      <Link href="/" lang="en" hrefLang="en" aria-current={locale === "en" ? "page" : undefined}>
        EN
      </Link>
      <Link href="/zh/" lang="zh-CN" hrefLang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>
        中文
      </Link>
    </nav>
  );
}

function AgentCard({ agent }: { agent: (typeof agents)[number] }) {
  return (
    <article className={`agent-card ${agent.tone}`}>
      <div className="agent-card-top">
        <span className="agent-icon-wrap">
          <img className={`agent-icon ${agent.name.toLowerCase().replace(" ", "-")}`} src={agent.icon} alt="" />
        </span>
        <div>
          <strong>{agent.name}</strong>
          <span>{agent.project}</span>
        </div>
        <span className="agent-status">
          <i />
          {agent.status}
        </span>
      </div>
      <div className="agent-branch">
        <img src="/icons/git-branch.svg" alt="" />
        <span>{agent.branch}</span>
      </div>
      <div className="context-row">
        <span>Context</span>
        <span>{agent.context}%</span>
      </div>
      <div className="context-track" aria-hidden="true">
        <span style={{ width: `${agent.context}%` }} />
      </div>
    </article>
  );
}

function ProductWindow({ t }: { t: SiteCopy }) {
  return (
    <div className="product-stage" aria-label={t.labels.productPreview}>
      <div className="stage-glow" />
      <div className="product-window">
        <div className="window-titlebar">
          <Brand compact homeLabel={t.labels.home} />
          <span className="window-title">MuxDock</span>
          <div className="window-controls" aria-hidden="true">
            <i />
            <i />
            <i className="close" />
          </div>
        </div>
        <div className="window-tabs">
          <span className="tab active"><i className="status-dot" /> muxdock · Codex</span>
          <span className="tab"><i /> prod-api · Claude</span>
          <span className="tab-add">+</span>
          <span className="share-chip"><img src="/icons/live-share.svg" alt="" /> Live Share</span>
        </div>
        <div className="workbench">
          <aside className="activity-rail" aria-hidden="true">
            <span className="rail-active"><img src="/icons/subagent.svg" alt="" /></span>
            <span><img src="/icons/open-session.svg" alt="" /></span>
            <span><img src="/icons/terminal.svg" alt="" /></span>
            <span className="rail-bottom"><img src="/icons/gear.svg" alt="" /></span>
          </aside>
          <aside className="agent-panel">
            <div className="panel-heading">
              <span>AGENTS</span>
              <span>Recent⌄&nbsp;&nbsp; + New⌄</span>
            </div>
            <div className="agent-list">
              {agents.map((agent) => <AgentCard key={agent.name} agent={agent} />)}
            </div>
          </aside>
          <section className="terminal-panel">
            <div className="terminal-toolbar">
              <span><b>›_</b> D:\git\muxdock</span>
              <span className="terminal-actions">⌕ &nbsp; ···</span>
            </div>
            <div className="terminal-content">
              <p><span className="prompt">PS D:\git\muxdock&gt;</span> codex</p>
              <p className="terminal-spacer" />
              <p><span className="blue">›</span> Add reconnect controls to Live Share</p>
              <p className="muted"><span>•</span> Read crates/muxdock/src/share.rs</p>
              <p className="muted"><span>•</span> Edited recent_live_shares.rs</p>
              <p className="success"><span>✓</span> cargo nextest run --workspace</p>
              <p className="terminal-spacer" />
              <p><span className="green">●</span> Ready for review<span className="cursor" /></p>
            </div>
          </section>
        </div>
        <div className="statusbar">
          <span>local · Codex · gpt-5 · 2 panes</span>
          <span>main ↑1 &nbsp; UTF-8 &nbsp; 100%</span>
        </div>
      </div>
      <div className="live-pill">
        <span className="live-icon"><img src="/icons/live-share.svg" alt="" /></span>
        <span><strong>Live Share</strong><small>2 viewers · E2EE</small></span>
        <i />
      </div>
      <div className="context-pill">
        <span>CONTEXT</span>
        <strong>68%</strong>
        <div><i /></div>
      </div>
    </div>
  );
}

function TerminalPrompt({ t }: { t: SiteCopy }) {
  return (
    <div className="mini-terminal" role="img" aria-label={t.labels.launchPreview}>
      <div className="mini-terminal-bar">
        <span><i /><i /><i /></span>
        <span>muxdock · new session</span>
        <span />
      </div>
      <div className="mini-terminal-body">
        <p><span>01</span><b>{t.workflow.chooseProject}</b><em>muxdock</em></p>
        <p><span>02</span><b>{t.workflow.chooseAgent}</b><em>Codex · high</em></p>
        <p><span>03</span><b>{t.workflow.chooseTarget}</b><em>SSH · nova</em></p>
        <p className="mini-terminal-result"><span>✓</span><b>{t.workflow.sessionReady}</b><em>1.4s</em></p>
      </div>
    </div>
  );
}

export function LandingPage({ locale, release }: { locale: Locale; release?: DownloadRelease | null }) {
  const t = copy[locale];
  const r = routes(locale);
  const version = release?.version ?? latestRelease?.version;

  const navLinks = (
    <>
      <a href="#agents">{t.nav.agents}</a>
      <a href="#live-share">{t.nav.share}</a>
      <a href="#features">{t.nav.features}</a>
      <a href="#faq">{t.nav.faq}</a>
      <Link href={r.changelog}>{t.nav.changelog}</Link>
      <a href={repositoryUrl} rel="noopener">{t.nav.github}</a>
    </>
  );

  return (
    <main id="top" lang={locale === "en" ? "en" : "zh-CN"}>
      <JsonLd data={structuredData(locale, version)} />
      <header className="site-header">
        <div className="header-inner">
          <Brand homeLabel={t.labels.home} />
          <nav className="desktop-nav" aria-label={t.labels.mainNav}>
            {navLinks}
          </nav>
          <LanguageSwitch locale={locale} label={t.labels.language} />
          <Link className="header-cta" href={r.download}>
            <span className="pulse-dot" /> {t.nav.download}
          </Link>
          <details className="mobile-nav">
            <summary aria-label={t.labels.openNav}><span /><span /></summary>
            <nav>
              {navLinks}
              <Link href={r.download}>{t.nav.download}</Link>
            </nav>
          </details>
        </div>
      </header>

      <section className="hero section-shell">
        <div className="hero-copy">
          <div className="eyebrow"><span /> {t.hero.eyebrow}</div>
          <h1>{t.hero.titleLead}<br />{t.hero.titleRest}<span>{t.hero.titleAccent}</span></h1>
          <p>{t.hero.description}</p>
          <div className="hero-actions">
            <Link className="button button-primary" href={r.download}>{t.hero.primary} <span>↓</span></Link>
            <a className="button button-ghost" href={repositoryUrl} rel="noopener">{t.hero.secondary} <span>↗</span></a>
          </div>
          <div className="platform-note">
            <span className="platform-icon">⊞</span>
            <span>Windows 10 21H2+</span>
            <i />
            <span className="platform-icon apple">●</span>
            <span>macOS 12+</span>
            {version && (
              <>
                <i />
                <Link className="platform-version" href={r.changelog}>{t.hero.latest} v{version}</Link>
              </>
            )}
          </div>
        </div>
        <ProductWindow t={t} />
      </section>

      <section className="provider-strip" aria-label={t.labels.supportedAgents}>
        <span className="provider-caption">{t.providers}</span>
        <div className="provider-list">
          {providerMarks.map((provider) => (
            <span key={provider.name} className="provider-mark">
              <img className={provider.className} src={provider.icon} alt="" width={18} height={18} />
              {provider.name}
            </span>
          ))}
          <span className="provider-mark text-mark"><b>›_</b> Shell</span>
          <span className="provider-mark text-mark"><b>⌁</b> SSH</span>
        </div>
      </section>

      <section className="product-intro section-shell" id="product">
        <div className="section-kicker"><span>01</span> {t.intro.kicker}</div>
        <div className="intro-grid">
          <h2>{t.intro.title}</h2>
          <div>
            <p>{t.intro.body}</p>
            <p>{t.intro.detail}</p>
          </div>
        </div>
        <figure className="product-screenshot">
          <img
            src={screenshotPath}
            alt={t.intro.screenshotAlt}
            width={1600}
            height={1000}
            loading="lazy"
            decoding="async"
          />
          <figcaption>{t.intro.screenshotCaption}</figcaption>
        </figure>
      </section>

      <section className="feature-grid section-shell" id="agents">
        <article className="feature-card feature-agents">
          <div className="feature-copy">
            <span className="feature-index">01 / AGENT DOCK</span>
            <h3>{t.agents.title[0]}<br />{t.agents.title[1]}</h3>
            <p>{t.agents.body}</p>
            <ul>
              {t.agents.bullets.map((bullet) => <li key={bullet}><span />{bullet}</li>)}
            </ul>
          </div>
          <div className="agent-dock-demo" aria-hidden="true">
            <div className="demo-head"><b>Agents</b><span>Recent⌄ &nbsp; + New⌄</span></div>
            <AgentCard agent={agents[0]} />
            <AgentCard agent={agents[1]} />
            <div className="agent-demo-footer"><span className="pulse-dot" /> 2 sessions active</div>
          </div>
        </article>

        <article className="feature-card feature-share" id="live-share">
          <div className="feature-copy">
            <span className="feature-index">02 / LIVE SHARE</span>
            <h3>{t.share.title[0]}<br />{t.share.title[1]}</h3>
            <p>{t.share.body}</p>
          </div>
          <div className="share-orbit" aria-hidden="true">
            <div className="orbit-line line-one" />
            <div className="orbit-line line-two" />
            <div className="host-node">
              <img src="/muxdock-icon.svg" alt="" />
              <span>HOST</span>
              <strong>muxdock</strong>
            </div>
            <div className="viewer-node viewer-one"><i />{t.share.viewers[0]}</div>
            <div className="viewer-node viewer-two"><i />{t.share.viewers[1]}</div>
            <div className="encrypted-label">E2EE · LIVE</div>
          </div>
          <div className="share-capabilities">
            {t.share.capabilities.map((capability) => <span key={capability}>{capability}</span>)}
          </div>
        </article>

        <article className="feature-card feature-remote">
          <div className="feature-copy">
            <span className="feature-index">03 / LOCAL + SSH</span>
            <h3>{t.remote.title[0]}<br />{t.remote.title[1]}</h3>
            <p>{t.remote.body}</p>
          </div>
          <div className="remote-console">
            <div className="remote-route" aria-hidden="true">
              <span className="route-node local"><b>LOCAL</b><i>Windows</i></span>
              <span className="route-line"><i /></span>
              <span className="route-node remote"><b>SSH</b><i>prod-api</i></span>
            </div>
            <ul className="remote-details">
              {t.remote.details.map((detail) => <li key={detail}><i className="ok">✓</i> {detail}</li>)}
            </ul>
          </div>
        </article>

        <article className="feature-card feature-layout">
          <div className="feature-copy">
            <span className="feature-index">04 / NATIVE WORKBENCH</span>
            <h3>{t.layout.title[0]}<br />{t.layout.title[1]}</h3>
            <p>{t.layout.body}</p>
          </div>
          <div className="layout-demo" aria-hidden="true">
            <div className="layout-sidebar"><span /><span /><span /></div>
            <div className="layout-main">
              <div className="layout-pane pane-a"><span>CODEX</span><i /></div>
              <div className="layout-stack">
                <div className="layout-pane pane-b"><span>CLAUDE</span><i /></div>
                <div className="layout-pane pane-c"><span>SHELL</span><i /></div>
              </div>
            </div>
          </div>
        </article>
      </section>

      <section className="highlights section-shell" id="features">
        <div className="highlights-head">
          <div className="section-kicker"><span>02</span> {t.highlights.kicker}</div>
          <h2>{t.highlights.title[0]}<br />{t.highlights.title[1]}</h2>
          <p>{t.highlights.body}</p>
        </div>
        <div className="highlight-grid">
          {t.highlights.items.map((item) => (
            <article className="highlight-card" key={item.tag}>
              <span className="highlight-icon"><img src={item.icon} alt="" width={18} height={18} /></span>
              <span className="highlight-tag">{item.tag}</span>
              <h3>{item.title}</h3>
              <p>{item.body}</p>
              {"link" in item && (
                <Link className="highlight-link" href={`${r.download}#linux-host`}>{item.link} →</Link>
              )}
            </article>
          ))}
        </div>
      </section>

      <section className="workflow section-shell" id="workflow">
        <div className="workflow-copy">
          <div className="section-kicker"><span>03</span> {t.workflow.kicker}</div>
          <h2>{t.workflow.title[0]}<br />{t.workflow.title[1]}</h2>
          <p>{t.workflow.body}</p>
          <div className="workflow-points">
            {t.workflow.points.map((point, index) => (
              <div key={point[0]}>
                <b>{String(index + 1).padStart(2, "0")}</b>
                <span><strong>{point[0]}</strong><small>{point[1]}</small></span>
              </div>
            ))}
          </div>
        </div>
        <TerminalPrompt t={t} />
      </section>

      <section className="native-band">
        <div className="native-inner section-shell">
          <div>
            <span className="section-kicker light"><span>04</span> {t.native.kicker}</span>
            <h2>{t.native.title[0]}<br />{t.native.title[1]}</h2>
          </div>
          <div className="native-specs">
            {t.native.specs.map((spec) => (
              <div key={spec[0]}><strong>{spec[0]}</strong><span>{spec[1]}</span></div>
            ))}
          </div>
        </div>
      </section>

      <section className="faq section-shell" id="faq">
        <div className="faq-head">
          <div className="section-kicker"><span>05</span> {t.faq.kicker}</div>
          <h2>{t.faq.title}</h2>
        </div>
        <div className="faq-list">
          {t.faq.items.map((item) => (
            <details key={item.q}>
              <summary><h3>{item.q}</h3></summary>
              <p>{item.a}</p>
            </details>
          ))}
        </div>
      </section>

      <section className="release section-shell" id="release">
        <div className="release-card">
          <div className="release-copy">
            <span className="release-badge"><i /> {t.release.badge}</span>
            <h2>{t.release.title[0]}<br />{t.release.title[1]}</h2>
            <p>{t.release.body}</p>
            <div className="release-actions">
              <Link className="button button-primary" href={r.download}>{t.release.downloads} <span>→</span></Link>
              <a className="release-text-link" href={repositoryUrl} rel="noopener">{t.release.source} <span>↗</span></a>
              <Link className="release-text-link" href={r.changelog}>{t.release.notes} <span>→</span></Link>
            </div>
          </div>
          <div className="release-visual" aria-hidden="true">
            <div className="release-ring ring-one" />
            <div className="release-ring ring-two" />
            <div className="release-ring ring-three" />
            <img src="/muxdock-icon.svg" alt="" />
            <span>{t.release.mark}</span>
          </div>
        </div>
      </section>

      <footer>
        <div className="footer-inner section-shell">
          <Brand homeLabel={t.labels.home} />
          <p>{t.footer}</p>
          <nav aria-label={t.labels.footerNav}>
            <Link className="footer-link" href={r.download}>{t.nav.download}</Link>
            <Link className="footer-link" href={r.changelog}>{t.nav.changelog}</Link>
            <a className="footer-link" href={repositoryUrl} rel="noopener">{t.nav.github}</a>
            <Link className="footer-link" href={r.codeSigning}>{t.codeSigning}</Link>
            <span>© 2026 MuxDock</span>
          </nav>
        </div>
      </footer>
    </main>
  );
}
