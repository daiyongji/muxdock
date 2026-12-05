import Link from "next/link";

/* Decorative product mockups use the repository's small SVG assets directly. */
/* eslint-disable @next/next/no-img-element */

export type Locale = "en" | "zh";

const copy = {
  en: {
    labels: {
      home: "MuxDock home",
      mainNav: "Main navigation",
      openNav: "Open navigation",
      productPreview: "MuxDock product interface preview",
      launchPreview: "MuxDock session launch flow",
      supportedAgents: "Supported agents",
      language: "Language",
    },
    nav: {
      product: "Product",
      agents: "Agent Dock",
      share: "Live Share",
      workflow: "Workflow",
      download: "Download",
      status: "Download",
    },
    hero: {
      eyebrow: "AGENT-NATIVE TERMINAL · WINDOWS + MACOS",
      titleLead: "Your AI agents",
      titleRest: "deserve a real ",
      titleAccent: "workbench.",
      description:
        "MuxDock brings Claude Code, Codex, OpenCode, local terminals, and SSH sessions into one native workbench—status, context, Git, and sharing at a glance.",
      primary: "Explore MuxDock",
      secondary: "See Live Share",
    },
    providers: "One workbench for the tools you already use",
    intro: {
      title: "A terminal should know more than which process is open.",
      body: "MuxDock knows which agent is working, which project it belongs to, how much context is left, and whether remote sessions are healthy.",
      detail: "What you get is not more tabs. It is a live map of the work.",
    },
    agents: {
      title: ["Stop guessing", "who is still running."],
      body: "Running, waiting, errors, context, model, Git changes, and quota—continuously updated on one card.",
      bullets: [
        "Claude Code / Codex / OpenCode",
        "One status language for local and SSH",
        "Launch recent or new sessions in one click",
      ],
    },
    share: {
      title: ["Share the work,", "not your credentials."],
      body: "Share a live local or SSH terminal with end-to-end encryption. Teammates can collaborate, send attachments, and open files you authorize—without receiving host credentials.",
      capabilities: ["Terminal input", "Attachments", "Safe file fetch"],
    },
    remote: {
      title: ["Remote, with the same", "context as local."],
      body: "Reuse OpenSSH configuration and system credentials. Project, agent, Git, usage, and live status travel back across SSH into the same Dock.",
      details: ["OpenSSH config", "Agent status", "Git + worktree", "Secure attachments"],
    },
    layout: {
      title: ["Splits, drag and drop, multiple windows.", "Your layout comes back with you."],
      body: "A native terminal canvas and persistent workspaces keep every agent, shell, and task context exactly where it belongs.",
    },
    workflow: {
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
      title: ["Not an Electron shell.", "A terminal rebuilt for agents."],
      specs: [
        ["Rust", "A stable, controllable core"],
        ["iced", "Native cross-platform UI"],
        ["wgpu", "GPU terminal rendering"],
        ["xterm", "Built on open protocols"],
      ],
    },
    release: {
      badge: "PUBLIC RELEASE TRACK",
      title: ["The workbench is here.", "The public release is being finished."],
      body: "Windows and macOS packages, signing, and online updates are being prepared. The download page always shows the verified release state—never a partial or dead installer link.",
      downloads: "Open downloads",
      backToTop: "Back to top",
      mark: "PREVIEW",
    },
    footer: "Agent-native terminal for Windows and macOS.",
    codeSigning: "Code signing policy",
  },
  zh: {
    labels: {
      home: "MuxDock 首页",
      mainNav: "主导航",
      openNav: "打开导航",
      productPreview: "MuxDock 产品界面示意",
      launchPreview: "MuxDock 启动流程示意",
      supportedAgents: "支持的 Agent",
      language: "语言",
    },
    nav: {
      product: "产品",
      agents: "Agent Dock",
      share: "Live Share",
      workflow: "工作流",
      download: "下载",
      status: "下载",
    },
    hero: {
      eyebrow: "AGENT-NATIVE TERMINAL · WINDOWS + MACOS",
      titleLead: "你的 AI Agent，",
      titleRest: "值得一个真正的",
      titleAccent: "工作台。",
      description:
        "MuxDock 把 Claude Code、Codex、OpenCode、本地终端与 SSH 会话装进同一个原生工作台——状态、上下文、Git、共享，一眼可见。",
      primary: "探索 MuxDock",
      secondary: "看看 Live Share",
    },
    providers: "一套工作台，连接你已经在用的工具",
    intro: {
      title: "终端不该只知道你打开了一个进程。",
      body: "MuxDock 知道哪个 Agent 正在工作、它在哪个项目、还剩多少上下文，以及远端会话是否健康。",
      detail: "你看到的不是更多标签页，而是一张实时的工作地图。",
    },
    agents: {
      title: ["别再猜", "谁还在跑。"],
      body: "运行、等待、错误、上下文、模型、Git 变更和配额，都在一张卡片上持续更新。",
      bullets: [
        "Claude Code / Codex / OpenCode",
        "本地与 SSH 状态同一套表达",
        "最近会话与新会话一键启动",
      ],
    },
    share: {
      title: ["共享现场，", "不是共享凭据。"],
      body: "把正在运行的本地或 SSH 终端端到端加密分享给队友。对方可以协作输入、发送附件、打开你授权的文件，但拿不到主机凭据。",
      capabilities: ["终端输入", "附件", "安全文件读取"],
    },
    remote: {
      title: ["远端，也像本地一样", "有上下文。"],
      body: "复用 OpenSSH 配置与系统凭据。项目、Agent、Git、使用量和实时状态跨过 SSH 回到同一个 Dock。",
      details: ["OpenSSH 配置", "Agent 状态", "Git + worktree", "安全附件"],
    },
    layout: {
      title: ["分屏、拖放、多窗口。", "布局跟着你回来。"],
      body: "原生终端画布与可持久化工作区，让 Agent、shell 和任务上下文各就各位。",
    },
    workflow: {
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
      title: ["不是 Electron 外壳。", "是一台为 Agent 重做的终端。"],
      specs: [
        ["Rust", "稳定、可控的核心"],
        ["iced", "原生跨平台界面"],
        ["wgpu", "GPU 终端渲染"],
        ["xterm", "遵循公开协议"],
      ],
    },
    release: {
      badge: "公开发布准备",
      title: ["工作台已经成形。", "公开发布，正在收尾。"],
      body: "Windows 与 macOS 安装包、签名和在线更新通道正在准备中。下载页始终展示已经验证的发布状态，不会提前放出残缺或失效的安装链接。",
      downloads: "查看下载页",
      backToTop: "回到顶部",
      mark: "预览",
    },
    footer: "面向 Windows 与 macOS 的 Agent 原生终端。",
    codeSigning: "代码签名政策",
  },
} as const;

type SiteCopy = (typeof copy)[Locale];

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
      <img src="/muxdock-icon.svg" alt="" />
      {!compact && <span>MuxDock</span>}
    </a>
  );
}

function LanguageSwitch({ locale, label }: { locale: Locale; label: string }) {
  return (
    <nav className="language-switch" aria-label={label}>
      <Link href="/" lang="en" aria-current={locale === "en" ? "page" : undefined}>
        EN
      </Link>
      <Link href="/zh/" lang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>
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
    <div className="mini-terminal" aria-label={t.labels.launchPreview}>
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

export function LandingPage({ locale }: { locale: Locale }) {
  const t = copy[locale];
  const downloadHref = locale === "zh" ? "/zh/download/" : "/download/";

  return (
    <main id="top" lang={locale === "en" ? "en" : "zh-CN"}>
      <header className="site-header">
        <div className="header-inner">
          <Brand homeLabel={t.labels.home} />
          <nav className="desktop-nav" aria-label={t.labels.mainNav}>
            <a href="#product">{t.nav.product}</a>
            <a href="#agents">{t.nav.agents}</a>
            <a href="#live-share">{t.nav.share}</a>
            <a href="#workflow">{t.nav.workflow}</a>
            <Link href={downloadHref}>{t.nav.download}</Link>
          </nav>
          <LanguageSwitch locale={locale} label={t.labels.language} />
          <Link className="header-cta" href={downloadHref}>
            <span className="pulse-dot" /> {t.nav.status}
          </Link>
          <details className="mobile-nav">
            <summary aria-label={t.labels.openNav}><span /><span /></summary>
            <nav>
              <a href="#product">{t.nav.product}</a>
              <a href="#agents">{t.nav.agents}</a>
              <a href="#live-share">{t.nav.share}</a>
              <a href="#workflow">{t.nav.workflow}</a>
              <Link href={downloadHref}>{t.nav.download}</Link>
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
            <a className="button button-primary" href="#product">{t.hero.primary} <span>↘</span></a>
            <a className="button button-ghost" href="#live-share">{t.hero.secondary} <span>→</span></a>
          </div>
          <div className="platform-note">
            <span className="platform-icon">⊞</span>
            <span>Windows 10 21H2+</span>
            <i />
            <span className="platform-icon apple">●</span>
            <span>macOS 12+</span>
            <i />
            <span>Rust · iced · wgpu</span>
          </div>
        </div>
        <ProductWindow t={t} />
      </section>

      <section className="provider-strip" aria-label={t.labels.supportedAgents}>
        <span className="provider-caption">{t.providers}</span>
        <div className="provider-list">
          {providerMarks.map((provider) => (
            <span key={provider.name} className="provider-mark">
              <img className={provider.className} src={provider.icon} alt="" />
              {provider.name}
            </span>
          ))}
          <span className="provider-mark text-mark"><b>›_</b> Shell</span>
          <span className="provider-mark text-mark"><b>⌁</b> SSH</span>
        </div>
      </section>

      <section className="product-intro section-shell" id="product">
        <div className="section-kicker"><span>01</span> BUILT AROUND THE WORK</div>
        <div className="intro-grid">
          <h2>{t.intro.title}</h2>
          <div>
            <p>{t.intro.body}</p>
            <p>{t.intro.detail}</p>
          </div>
        </div>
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
          <div className="agent-dock-demo">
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
            <div className="viewer-node viewer-one"><i />Viewer 01</div>
            <div className="viewer-node viewer-two"><i />Viewer 02</div>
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
            <div className="remote-route">
              <span className="route-node local"><b>LOCAL</b><i>Windows</i></span>
              <span className="route-line"><i /></span>
              <span className="route-node remote"><b>SSH</b><i>prod-api</i></span>
            </div>
            <div className="remote-details">
              {t.remote.details.map((detail) => <span key={detail}><i className="ok">✓</i> {detail}</span>)}
            </div>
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

      <section className="workflow section-shell" id="workflow">
        <div className="workflow-copy">
          <div className="section-kicker"><span>02</span> ZERO-FRICTION TO WORK</div>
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
            <span className="section-kicker light"><span>03</span> NATIVE BY DESIGN</span>
            <h2>{t.native.title[0]}<br />{t.native.title[1]}</h2>
          </div>
          <div className="native-specs">
            {t.native.specs.map((spec) => (
              <div key={spec[0]}><strong>{spec[0]}</strong><span>{spec[1]}</span></div>
            ))}
          </div>
        </div>
      </section>

      <section className="release section-shell" id="release">
        <div className="release-card">
          <div className="release-copy">
            <span className="release-badge"><i /> {t.release.badge}</span>
            <h2>{t.release.title[0]}<br />{t.release.title[1]}</h2>
            <p>{t.release.body}</p>
            <div className="release-actions">
              <Link className="button button-primary" href={downloadHref}>{t.release.downloads} <span>→</span></Link>
              <a className="release-text-link" href="#top">{t.release.backToTop} <span>↑</span></a>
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
          <span>
            <Link className="footer-link" href={locale === "zh" ? "/zh/code-signing/" : "/code-signing/"}>
              {t.codeSigning}
            </Link>{" "}
            · © 2026 MuxDock
          </span>
        </div>
      </footer>
    </main>
  );
}
