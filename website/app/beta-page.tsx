import Link from "next/link";
import type { BetaRelease } from "./beta-release";
import { DownloadHeader, DownloadOption, formatPublishedAt } from "./download-page";
import type { Locale } from "./landing-page";

/* The brand icon is decorative beside the visible MuxDock wordmark. */
/* eslint-disable @next/next/no-img-element */

const copy = {
  en: {
    home: "MuxDock home",
    status: "Beta",
    statusNone: "No beta",
    title: "MuxDock Beta",
    description: "Fixes and features from the next release, ready to try now.",
    basedOn: "Based on",
    build: "build",
    published: "Published",
    cautionTitle: "This is a test build",
    caution: [
      "It is not signed, so Windows may warn before it opens.",
      "It does not update itself. Check this page for newer betas.",
      "It shares settings and sessions with your installed MuxDock. Quit the installed app before you open the beta.",
    ],
    whatsNew: "What's in this beta",
    windows: "Windows",
    requirement: "Windows 10 21H2+ · x86-64",
    portable: "Portable .zip",
    architecture: "x64",
    portableHow: "Unzip it anywhere and run muxdock.exe. Nothing is installed.",
    unavailable: "Not in this beta",
    size: "File size",
    sha: "SHA-256 checksum",
    windowsHelp: "Blocked by Smart App Control?",
    noneTitle: "There is no beta build right now",
    noneBody: "The current release already has everything that has been tested.",
    stable: "Download the current release",
    back: "Back to MuxDock",
    footer: "Agent-native terminal for Windows and macOS.",
  },
  zh: {
    home: "MuxDock 首页",
    status: "测试版",
    statusNone: "暂无测试版",
    title: "MuxDock 测试版",
    description: "下个正式版里的修复和新功能，现在就能试用。",
    basedOn: "基于",
    build: "构建",
    published: "发布于",
    cautionTitle: "这是测试版",
    caution: [
      "未做代码签名，打开时 Windows 可能会提示风险。",
      "不会自动更新，有新的测试版请回到本页下载。",
      "与已安装的 MuxDock 共用设置和会话。打开测试版前，请先退出已安装的 MuxDock。",
    ],
    whatsNew: "本测试版的变化",
    windows: "Windows",
    requirement: "Windows 10 21H2+ · x86-64",
    portable: "Portable .zip",
    architecture: "x64",
    portableHow: "解压到任意位置，运行 muxdock.exe 即可，不需要安装。",
    unavailable: "本测试版未提供",
    size: "文件大小",
    sha: "SHA-256 校验值",
    windowsHelp: "被智能应用控制拦截？",
    noneTitle: "目前没有测试版",
    noneBody: "已经测试过的内容都在当前正式版里。",
    stable: "下载当前正式版",
    back: "返回 MuxDock",
    footer: "面向 Windows 与 macOS 的 Agent 原生终端。",
  },
} as const;

export function BetaPage({ locale, beta }: { locale: Locale; beta: BetaRelease | null }) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  const download = locale === "zh" ? "/zh/download/" : "/download/";
  const portable = beta?.artifacts["windows-x86_64-portable"];
  return (
    <main
      id="top"
      className="download-page beta-page"
      lang={locale === "zh" ? "zh-CN" : "en"}
      data-beta-state={beta ? "available" : "none"}
      data-beta-commit={beta?.commit}
    >
      <DownloadHeader
        locale={locale}
        status={beta ? t.status : t.statusNone}
        paths={{ en: "/beta/", zh: "/zh/beta/" }}
        downloadIsCurrent={false}
      />

      <section className="download-simple section-shell">
        <div className="download-intro">
          <h1>{t.title}</h1>
          <p>{t.description}</p>
          {beta && (
            <div className="download-release-meta">
              <strong>{t.basedOn} v{beta.version} · {t.build} {beta.commit}</strong>
              <span>{t.published} <time dateTime={beta.publishedAt}>{formatPublishedAt(beta.publishedAt, locale)}</time></span>
            </div>
          )}
        </div>

        {beta ? (
          <>
            <aside className="download-note beta-caution">
              <strong>{t.cautionTitle}</strong>
              <ul>
                {t.caution.map((line) => <li key={line}>{line}</li>)}
              </ul>
            </aside>

            <section className="beta-highlights" aria-labelledby="beta-highlights-title">
              <h2 id="beta-highlights-title">{t.whatsNew}</h2>
              <ul>
                {beta.highlights[locale].map((line) => <li key={line}>{line}</li>)}
              </ul>
            </section>

            <div className="download-platform-grid beta-platform-grid">
              <article className="download-platform-card">
                <div className="download-platform-icon windows" aria-hidden="true">⊞</div>
                <h2>{t.windows}</h2>
                <p>{t.requirement}</p>
                <DownloadOption
                  artifact={portable}
                  label={t.portable}
                  detail={t.architecture}
                  unavailable={t.unavailable}
                  sizeLabel={t.size}
                  shaLabel={t.sha}
                />
                <p className="beta-portable-how">{t.portableHow}</p>
                {portable?.signature === "unsigned" && (
                  <aside className="download-windows-notice">
                    <a href={`${download}#windows-startup-help`}>{t.windowsHelp} →</a>
                  </aside>
                )}
              </article>
            </div>
          </>
        ) : (
          <aside className="download-note">
            <strong>{t.noneTitle}</strong>
            <p>{t.noneBody}</p>
          </aside>
        )}

        <p className="download-beta-link">
          <Link href={download}>{t.stable} →</Link>
        </p>
        <Link className="download-back-link" href={home}>← {t.back}</Link>
      </section>

      <footer>
        <div className="footer-inner section-shell">
          <Link className="brand" href={home} aria-label={t.home}>
            <img src="/muxdock-icon.svg" alt="" />
            <span>MuxDock</span>
          </Link>
          <p>{t.footer}</p>
          <span>© 2026 MuxDock</span>
        </div>
      </footer>
    </main>
  );
}
