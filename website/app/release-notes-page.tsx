import type { Metadata } from "next";
import Link from "next/link";
import { Fragment } from "react";
import { latestRelease, pageMetadata, releases, repositoryUrl, type Locale } from "./site";

/* eslint-disable @next/next/no-img-element */

const copy = {
  en: {
    title: "Release notes",
    metaTitle: "MuxDock release notes — what's new in each version",
    metaDescription: (version: string) =>
      `What's new in every MuxDock release for Windows and macOS: Agent Dock, Live Share, SSH sessions, shared projects and fixes. Latest: v${version}.`,
    intro: "What's new in each MuxDock release. Installed copies update themselves from inside the app; new downloads always get the latest version.",
    latest: "Latest",
    download: "Download MuxDock",
    source: "Source on GitHub",
    home: "MuxDock home",
    language: "Language",
    dateLocale: "en-US",
  },
  zh: {
    title: "更新说明",
    metaTitle: "MuxDock 更新说明 — 每个版本的新功能与修复",
    metaDescription: (version: string) =>
      `MuxDock Windows 与 macOS 每个版本的更新内容：Agent Dock、Live Share、SSH 会话、共享工程与问题修复。最新版本 v${version}。`,
    intro: "MuxDock 每个版本的更新内容。已安装的 MuxDock 会在应用内自动更新；新下载的安装包始终是最新版本。",
    latest: "最新",
    download: "下载 MuxDock",
    source: "GitHub 源代码",
    home: "MuxDock 首页",
    language: "语言",
    dateLocale: "zh-CN",
  },
} as const;

export function releaseNotesMetadata(locale: Locale): Metadata {
  const t = copy[locale];
  return pageMetadata({
    locale,
    paths: { en: "/changelog/", zh: "/zh/changelog/" },
    title: t.metaTitle,
    description: t.metaDescription(latestRelease?.version ?? "0.1"),
  });
}

/** Release notes are plain text with `code` spans and bare https links. */
function NoteText({ text }: { text: string }) {
  return (
    <>
      {text.split(/(`[^`]+`|https:\/\/[^\s)，。]+)/).map((part, index) => {
        if (part.startsWith("`") && part.endsWith("`") && part.length > 1) {
          return <code key={index}>{part.slice(1, -1)}</code>;
        }
        if (part.startsWith("https://")) {
          return <a key={index} href={part} rel="noopener">{part}</a>;
        }
        return <Fragment key={index}>{part}</Fragment>;
      })}
    </>
  );
}

function formatDate(date: string, locale: string): string {
  return new Intl.DateTimeFormat(locale, { dateStyle: "long", timeZone: "UTC" }).format(new Date(`${date}T00:00:00Z`));
}

export function ReleaseNotesPage({ locale }: { locale: Locale }) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  const download = `${home}download/`;
  return (
    <main className="release-notes-page" lang={locale === "zh" ? "zh-CN" : "en"}>
      <header className="site-header">
        <div className="header-inner">
          <Link className="brand" href={home} aria-label={t.home}>
            <img src="/muxdock-icon.svg" alt="" width={30} height={30} />
            <span>MuxDock</span>
          </Link>
          <nav className="language-switch" aria-label={t.language}>
            <Link href="/changelog/" lang="en" hrefLang="en" aria-current={locale === "en" ? "page" : undefined}>EN</Link>
            <Link href="/zh/changelog/" lang="zh-CN" hrefLang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>中文</Link>
          </nav>
          <Link className="header-cta" href={download}>{t.download}</Link>
        </div>
      </header>
      <div className="release-notes-content section-shell">
        <h1>{t.title}</h1>
        <p className="release-notes-intro">{t.intro}</p>
        <p className="release-notes-links">
          <Link className="download-back-link" href={download}>{t.download} →</Link>
          <a className="download-back-link" href={repositoryUrl} rel="noopener">{t.source} ↗</a>
        </p>
        {releases.map((release, index) => (
          <article id={`v${release.version}`} key={release.version}>
            <div className="release-notes-meta">
              <h2>
                <a href={`#v${release.version}`}>v{release.version}</a>
              </h2>
              {index === 0 && <span className="release-notes-latest">{t.latest}</span>}
              <time dateTime={release.date}>{formatDate(release.date, t.dateLocale)}</time>
            </div>
            <ul>
              {release[locale].map((item) => (
                <li key={item}><NoteText text={item} /></li>
              ))}
            </ul>
          </article>
        ))}
      </div>
    </main>
  );
}
