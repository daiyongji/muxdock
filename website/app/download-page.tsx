import Link from "next/link";
import type { BetaRelease } from "./beta-release";
import type { DownloadArtifact, DownloadRelease } from "./download-release";
import type { Locale } from "./landing-page";
import { LinuxHostInstall } from "./linux-host-install";

/* The brand icon is decorative beside the visible MuxDock wordmark. */
/* eslint-disable @next/next/no-img-element */

const copy = {
  en: {
    labels: {
      home: "MuxDock home",
      mainNav: "Main navigation",
      openNav: "Open navigation",
      language: "Language",
    },
    nav: { product: "Product", agents: "Agent Dock", share: "Live Share", download: "Download" },
    statusPending: "Release pending",
    title: "Download MuxDock",
    description: "Native desktop app for Windows and macOS.",
    published: "Published",
    notes: "Release notes",
    windows: {
      title: "Windows",
      requirement: "Windows 10 21H2+ · x86-64",
      package: "Download .msi",
      portable: "Portable .zip",
      architecture: "x64",
    },
    windowsHelp: {
      notice: "Windows 11 may block unsigned downloads with Smart App Control.",
      link: "See startup instructions",
      title: "Blocked by Smart App Control on Windows 11?",
      body: "If you see “Smart App Control blocked an app that may be unsafe” when opening MuxDock, Windows could not verify its publisher. The unsigned MSI and Portable ZIP can both be affected.",
      impact: "Turning this setting off reduces protection against untrusted apps across your device. Smart App Control has no option to allow only MuxDock. Continue only on a device you are authorized to manage and if you accept this change.",
      steps: [
        "Open Start, search for Windows Security, and open it.",
        "Select App & browser control → Smart App Control settings.",
        "Select Off and confirm any system prompts.",
        "Open MuxDock again.",
      ],
      managed: "For a work or school device, or if the setting is unavailable, contact your IT administrator.",
      restore: "Whether you can turn it back on depends on your Windows version and updates. Read Microsoft’s guidance before changing the setting.",
      source: "Microsoft: Smart App Control FAQ",
    },
    macos: {
      title: "macOS",
      requirement: "macOS 12+",
      package: ".dmg",
      arm: "Apple silicon",
      intel: "Intel",
    },
    unavailable: "Coming soon",
    sha: "SHA-256 checksum",
    size: "File size",
    verifiedTitle: "Verified downloads",
    verifiedBody: "Published files are served over HTTPS and checked byte-for-byte before and after release. File integrity checks do not establish an OS-trusted publisher signature.",
    pendingTitle: "Downloads are not open yet",
    pendingBody: "Downloads appear here only after their release checks are complete.",
    requirementNote:
      "Requires 64-bit Windows 10 version 21H2 or later. Claude Code, Codex, and OpenCode are installed separately. SSH projects reuse system OpenSSH.",
    back: "Back to MuxDock",
    betaPrompt: "Want to try fixes before the next release?",
    betaLink: "Get the beta build",
    footer: "Agent-native terminal for Windows and macOS.",
    codeSigning: "Code signing policy",
    signing: {
      title: "Code signing",
      before:
        "Windows packages are not code-signed. When you open one, Windows SmartScreen may warn “Windows protected your PC”: select More info, then Run anyway. How the packages are built and how updates are signed is described in the ",
      link: "code signing policy",
      after: ".",
    },
  },
  zh: {
    labels: {
      home: "MuxDock 首页",
      mainNav: "主导航",
      openNav: "打开导航",
      language: "语言",
    },
    nav: { product: "产品", agents: "Agent Dock", share: "Live Share", download: "下载" },
    statusPending: "等待发布",
    title: "下载 MuxDock",
    description: "适用于 Windows 与 macOS 的原生桌面应用。",
    published: "发布于",
    notes: "更新说明",
    windows: {
      title: "Windows",
      requirement: "Windows 10 21H2+ · x86-64",
      package: "下载 .msi",
      portable: "Portable .zip",
      architecture: "x64",
    },
    windowsHelp: {
      notice: "未签名的下载包可能被 Windows 11 智能应用控制拦截。",
      link: "查看运行受阻时的处理步骤",
      title: "Windows 11 提示智能应用控制已阻止应用？",
      body: "打开 MuxDock 时若出现“智能应用控制已阻止可能不安全的应用”，表示 Windows 无法验证其发布者。未签名的 MSI 安装版和 Portable ZIP 都可能遇到此提示。",
      impact: "关闭此功能会降低整台电脑对不受信任应用的防护；智能应用控制没有仅放行 MuxDock 的选项。仅在你有权管理的电脑上，并接受这一影响后操作。",
      steps: [
        "在开始菜单搜索并打开「Windows 安全中心」。",
        "进入「应用和浏览器控制」→「智能应用控制设置」。",
        "选择「关闭」，按系统提示确认。",
        "重新打开 MuxDock。",
      ],
      managed: "公司或学校管理的电脑，或设置选项不可用时，请联系 IT 管理员。",
      restore: "能否重新开启取决于 Windows 版本和更新状态，操作前请阅读微软说明。",
      source: "微软官方说明：智能应用控制常见问题",
    },
    macos: {
      title: "macOS",
      requirement: "macOS 12+",
      package: ".dmg",
      arm: "Apple 芯片",
      intel: "Intel",
    },
    unavailable: "即将开放",
    sha: "SHA-256 校验值",
    size: "文件大小",
    verifiedTitle: "下载文件已验证",
    verifiedBody: "公开文件通过 HTTPS 提供，并在发布前后进行完整字节校验。文件完整性校验不等于系统认可的发布者签名。",
    pendingTitle: "下载暂未开放",
    pendingBody: "下载文件完成发布检查后才会出现在这里。",
    requirementNote:
      "需要 64 位 Windows 10 21H2 或更高版本。Claude Code、Codex 与 OpenCode 需要单独安装；SSH 项目复用系统 OpenSSH。",
    back: "返回 MuxDock",
    betaPrompt: "想在下个正式版之前先试用新的修复？",
    betaLink: "下载测试版",
    footer: "面向 Windows 与 macOS 的 Agent 原生终端。",
    codeSigning: "代码签名政策",
    signing: {
      title: "代码签名",
      before: "Windows 安装包没有代码签名。打开时 Windows SmartScreen 可能提示“Windows 已保护你的电脑”，点「更多信息」，再点「仍要运行」。安装包如何构建、更新包如何签名，见",
      link: "代码签名政策",
      after: "。",
    },
  },
} as const;

export function formatBytes(bytes: number): string {
  const gib = 1024 ** 3;
  const mib = 1024 ** 2;
  return bytes >= gib ? `${(bytes / gib).toFixed(1)} GiB` : `${(bytes / mib).toFixed(1)} MiB`;
}

export function formatPublishedAt(value: string, locale: Locale): string {
  return new Intl.DateTimeFormat(locale === "zh" ? "zh-CN" : "en-US", {
    dateStyle: "medium",
    timeZone: "UTC",
  }).format(new Date(value));
}

/**
 * Site header for the download pages. `paths` are this page's English and
 * Chinese routes for the language switch; `status` is the pill on the right.
 */
export function DownloadHeader({
  locale,
  status,
  paths,
  downloadIsCurrent,
}: {
  locale: Locale;
  status: string;
  paths: { en: string; zh: string };
  downloadIsCurrent: boolean;
}) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  const current = downloadIsCurrent ? "page" : undefined;

  return (
    <header className="site-header">
      <div className="header-inner">
        <Link className="brand" href={home} aria-label={t.labels.home}>
          <img src="/muxdock-icon.svg" alt="" />
          <span>MuxDock</span>
        </Link>
        <nav className="desktop-nav" aria-label={t.labels.mainNav}>
          <Link href={`${home}#product`}>{t.nav.product}</Link>
          <Link href={`${home}#agents`}>{t.nav.agents}</Link>
          <Link href={`${home}#live-share`}>{t.nav.share}</Link>
          <Link href={locale === "zh" ? "/zh/download/" : "/download/"} aria-current={current}>
            {t.nav.download}
          </Link>
        </nav>
        <nav className="language-switch" aria-label={t.labels.language}>
          <Link href={paths.en} lang="en" aria-current={locale === "en" ? "page" : undefined}>EN</Link>
          <Link href={paths.zh} lang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>中文</Link>
        </nav>
        <span className="header-cta">
          <span className="pulse-dot" /> {status}
        </span>
        <details className="mobile-nav">
          <summary aria-label={t.labels.openNav}><span /><span /></summary>
          <nav>
            <Link href={`${home}#product`}>{t.nav.product}</Link>
            <Link href={`${home}#agents`}>{t.nav.agents}</Link>
            <Link href={`${home}#live-share`}>{t.nav.share}</Link>
            <Link href={locale === "zh" ? "/zh/download/" : "/download/"} aria-current={current}>
              {t.nav.download}
            </Link>
          </nav>
        </details>
      </div>
    </header>
  );
}

export function DownloadOption({
  artifact,
  label,
  detail,
  unavailable,
  sizeLabel,
  shaLabel,
}: {
  artifact: DownloadArtifact | undefined;
  label: string;
  detail: string;
  unavailable: string;
  sizeLabel: string;
  shaLabel: string;
}) {
  return (
    <div className="download-option-wrap">
      {artifact ? (
        <a className="download-option" href={artifact.url}>
          <span>{label}</span><small>{detail} ↓</small>
        </a>
      ) : (
        <span className="download-option download-option-disabled" aria-disabled="true">
          <span>{label}</span><small>{detail} · {unavailable}</small>
        </span>
      )}
      {artifact && (
        <div className="download-option-meta">
          <span>{sizeLabel}<strong>{formatBytes(artifact.size)}</strong></span>
          <details>
            <summary>{shaLabel}</summary>
            <code>{artifact.sha256}</code>
          </details>
        </div>
      )}
    </div>
  );
}

export function DownloadPage({
  locale,
  release,
  beta = null,
}: {
  locale: Locale;
  release: DownloadRelease | null;
  beta?: BetaRelease | null;
}) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  const windows = release?.artifacts["windows-x86_64"];
  const windowsPortable = release?.artifacts["windows-x86_64-portable"];
  const showWindowsHelp = windows?.signature === "unsigned" || windowsPortable?.signature === "unsigned";
  const macArm = release?.artifacts["macos-aarch64"];
  const macIntel = release?.artifacts["macos-x86_64"];
  const notesUrl = release?.notesUrl ?? (release?.version === "0.1.4" ? `${home}changelog/#v0.1.4` : undefined);
  return (
    <main
      id="top"
      className="download-page"
      lang={locale === "zh" ? "zh-CN" : "en"}
      data-release-state={release ? "available" : "pending"}
      data-release-version={release?.version}
      data-release-channel={release?.channel}
    >
      <DownloadHeader
        locale={locale}
        status={release ? `v${release.version}` : t.statusPending}
        paths={{ en: "/download/", zh: "/zh/download/" }}
        downloadIsCurrent
      />

      <section className="download-simple section-shell">
        <div className="download-intro">
          <h1>{t.title}</h1>
          <p>{t.description}</p>
          {release && (
            <div className="download-release-meta">
              <strong>v{release.version}</strong>
              <span>{t.published} <time dateTime={release.publishedAt}>{formatPublishedAt(release.publishedAt, locale)}</time></span>
              {notesUrl && <a href={notesUrl}>{t.notes} ↗</a>}
            </div>
          )}
        </div>

        <div className="download-platform-grid">
          <article className="download-platform-card">
            <div className="download-platform-icon windows" aria-hidden="true">⊞</div>
            <h2>{t.windows.title}</h2>
            <p>{t.windows.requirement}</p>
            <DownloadOption
              artifact={windows}
              label={t.windows.package}
              detail={t.windows.architecture}
              unavailable={t.unavailable}
              sizeLabel={t.size}
              shaLabel={t.sha}
            />
            <DownloadOption
              artifact={windowsPortable}
              label={t.windows.portable}
              detail={t.windows.architecture}
              unavailable={t.unavailable}
              sizeLabel={t.size}
              shaLabel={t.sha}
            />
            {showWindowsHelp && (
              <aside className="download-windows-notice">
                <p>{t.windowsHelp.notice}</p>
                <a href="#windows-startup-help">{t.windowsHelp.link} ↓</a>
              </aside>
            )}
          </article>

          <article className="download-platform-card">
            <div className="download-platform-icon macos" aria-hidden="true">●</div>
            <h2>{t.macos.title}</h2>
            <p>{t.macos.requirement}</p>
            <DownloadOption
              artifact={macArm}
              label={t.macos.package}
              detail={t.macos.arm}
              unavailable={t.unavailable}
              sizeLabel={t.size}
              shaLabel={t.sha}
            />
            <DownloadOption
              artifact={macIntel}
              label={t.macos.package}
              detail={t.macos.intel}
              unavailable={t.unavailable}
              sizeLabel={t.size}
              shaLabel={t.sha}
            />
          </article>
        </div>

        <LinuxHostInstall locale={locale} />

        {showWindowsHelp && (
          <section id="windows-startup-help" className="download-windows-help" aria-labelledby="windows-startup-title">
            <h2 id="windows-startup-title">{t.windowsHelp.title}</h2>
            <p>{t.windowsHelp.body}</p>
            <p className="download-windows-impact">{t.windowsHelp.impact}</p>
            <ol>
              {t.windowsHelp.steps.map((step) => <li key={step}>{step}</li>)}
            </ol>
            <p>{t.windowsHelp.managed}</p>
            <p>{t.windowsHelp.restore}</p>
            <a href="https://support.microsoft.com/en-us/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions">
              {t.windowsHelp.source} ↗
            </a>
          </section>
        )}

        {release?.channel === "stable" && (
          <aside className="download-note">
            <strong>{t.verifiedTitle}</strong>
            <p>{t.verifiedBody}</p>
          </aside>
        )}

        {!release && (
          <aside className="download-note">
            <strong>{t.pendingTitle}</strong>
            <p>{t.pendingBody}</p>
          </aside>
        )}

        <aside className="download-note" id="code-signing">
          <strong>{t.signing.title}</strong>
          <p>
            {t.signing.before}
            <Link href={locale === "zh" ? "/zh/code-signing/" : "/code-signing/"}>{t.signing.link}</Link>
            {t.signing.after}
          </p>
        </aside>

        {beta && (
          <p className="download-beta-link">
            {t.betaPrompt}{" "}
            <Link href={locale === "zh" ? "/zh/beta/" : "/beta/"}>{t.betaLink} →</Link>
          </p>
        )}

        <p className="download-requirement-note">{t.requirementNote}</p>
        <Link className="download-back-link" href={home}>← {t.back}</Link>
      </section>

      <footer>
        <div className="footer-inner section-shell">
          <Link className="brand" href={home} aria-label={t.labels.home}>
            <img src="/muxdock-icon.svg" alt="" />
            <span>MuxDock</span>
          </Link>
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
