import Link from "next/link";
import type { Locale } from "./landing-page";

/* eslint-disable @next/next/no-img-element */

const repository = "https://github.com/daiyongji/muxdock";
const maintainer = "https://github.com/daiyongji";

type Item = string | { text: string; code?: string; after?: string };

const copy = {
  en: {
    title: "Code signing policy",
    intro:
      "How MuxDock release packages are built and signed, who signs them, and what the app sends over the network.",
    home: "MuxDock home",
    download: "Download MuxDock",
    language: "Language",
    signing: {
      title: "Signing",
      status:
        "Windows packages are not code-signed. When you open one, Windows SmartScreen may warn “Windows protected your PC”: select More info, then Run anyway. With Smart App Control turned on, Windows 11 blocks unsigned apps; the download page explains what to do.",
      macos: "macOS packages are not yet signed or notarized by Apple.",
      updates: [
        "Update packages are always signed. MuxDock installs an update only if its signature matches the update key built into the app.",
        "The maintainer keeps that key offline. It is never in the repository or in CI. Its public half is ",
      ],
    },
    builds: {
      title: "How releases are built",
      items: [
        "Release packages are built from the public source by the release.yml GitHub Actions workflow when a version tag is pushed. This applies from the release after v0.1.37; earlier versions were built on the maintainer's computers.",
        { text: "Each package has a build provenance attestation. To check a download:", code: "gh attestation verify <file> --repo daiyongji/muxdock" },
        "The maintainer downloads these packages and signs the update packages with the update key.",
      ] as Item[],
    },
    team: {
      title: "Team and roles",
      committers: "Committers and reviewers: ",
      reviewNote: ". Contributions from others are reviewed before they are merged.",
      signer: "Update signing: ",
      signerNote: " signs every update package.",
    },
    privacy: {
      title: "Privacy",
      intro:
        "MuxDock collects no telemetry, analytics or crash reports. It uses the network only for these features:",
      items: [
        "Updates: official builds ask www.muxdock.com about once an hour whether a new version exists, and download it when there is one. Installing it is up to you. Turn this off in Settings → Advanced → Updates → Automatic updates.",
        "Live Share and shared projects: only when you start or join one, terminal traffic passes through the relay at share.muxdock.com. It is end-to-end encrypted, so the relay forwards it without being able to read it. Live Share can use another relay (Settings → Broker URL).",
        "Usage on Agent Dock cards: MuxDock uses the sign-in that Claude Code and Codex keep on your computer to ask Anthropic (api.anthropic.com) and OpenAI (chatgpt.com) for your plan's usage. Model providers you add in Settings are asked for their balance with the key you entered, and signing in to GitHub Copilot contacts api.github.com.",
        "SSH: MuxDock connects only to hosts you configure, and copies a small helper program to ~/.muxdock/bin on them to read session status.",
        "The update server and the relay are the only MuxDock servers the app contacts. Like any web server, they see your IP address.",
      ],
    },
    license: {
      title: "License and warranty",
      before: "MuxDock is free software under the ",
      link: "MIT License",
      after:
        '. It is provided "as is", without warranty of any kind, and the maintainer is not liable for damages arising from its use.',
    },
    source: "Source code: ",
    sentenceGap: " ",
    end: ".",
  },
  zh: {
    title: "代码签名政策",
    intro: "MuxDock 安装包如何构建和签名、由谁签名，以及程序会通过网络发送什么。",
    home: "MuxDock 首页",
    download: "下载 MuxDock",
    language: "语言",
    signing: {
      title: "签名",
      status:
        "Windows 安装包没有代码签名。打开时 Windows SmartScreen 可能提示“Windows 已保护你的电脑”，点「更多信息」，再点「仍要运行」。开启了智能应用控制的 Windows 11 会拦截未签名的程序，处理办法见下载页。",
      macos: "macOS 安装包目前还没有经过 Apple 签名和公证。",
      updates: [
        "更新包始终带签名。只有签名与程序内置的更新密钥相符，MuxDock 才会安装更新。",
        "这把密钥由维护者离线保管，从不放进代码仓库或 CI。公钥在 ",
      ],
    },
    builds: {
      title: "如何构建",
      items: [
        "推送版本 tag 后，由 GitHub Actions 的 release.yml 工作流从公开源码构建安装包。从 v0.1.37 之后的版本开始如此；更早的版本在维护者的电脑上构建。",
        { text: "每个安装包都有构建来源证明（attestation）。核对下载文件：", code: "gh attestation verify <文件> --repo daiyongji/muxdock" },
        "维护者下载这些安装包，再用更新密钥为更新包签名。",
      ] as Item[],
    },
    team: {
      title: "团队与分工",
      committers: "提交与审核：",
      reviewNote: "。其他人贡献的改动在合并前都会经过审核。",
      signer: "更新签名：",
      signerNote: " 为每个更新包签名。",
    },
    privacy: {
      title: "隐私",
      intro: "MuxDock 不收集遥测、统计或崩溃报告，只在以下功能中使用网络：",
      items: [
        "更新：官方版本大约每小时向 www.muxdock.com 查询是否有新版本，有新版本就下载，安装与否由你决定。可在「设置 → 高级 → 更新 → 自动更新」中关闭。",
        "Live Share 与共享工程：只有在你发起或加入时，终端数据才经过 share.muxdock.com 的中继。数据端到端加密，中继只转发、无法读取。Live Share 可以改用其他中继（设置 → Broker URL）。",
        "Agent Dock 卡片上的用量：MuxDock 使用 Claude Code 和 Codex 保存在你电脑上的登录凭据，向 Anthropic（api.anthropic.com）和 OpenAI（chatgpt.com）查询你的套餐用量。你在设置里添加的模型服务商，会用你填写的密钥查询余额；登录 GitHub Copilot 时会连接 api.github.com。",
        "SSH：MuxDock 只连接你配置的主机，并在这些主机的 ~/.muxdock/bin 下放一个小的辅助程序，用来读取会话状态。",
        "更新服务器和中继是程序会连接的仅有的 MuxDock 服务器。和所有网站一样，它们能看到你的 IP 地址。",
      ],
    },
    license: {
      title: "许可与免责",
      before: "MuxDock 以 ",
      link: "MIT 许可证",
      after:
        "免费提供，按“原样”提供，不附带任何形式的担保，维护者不对使用本软件造成的损失承担责任。",
    },
    source: "源代码：",
    sentenceGap: "",
    end: "。",
  },
} as const;

function ListItem({ item }: { item: Item }) {
  if (typeof item === "string") return <li>{item}</li>;
  return (
    <li>
      {item.text}
      {item.code && (
        <>
          {" "}
          <code>{item.code}</code>
        </>
      )}
      {item.after}
    </li>
  );
}

export function CodeSigningPage({ locale }: { locale: Locale }) {
  const t = copy[locale];
  const home = locale === "zh" ? "/zh/" : "/";
  return (
    <main className="release-notes-page code-signing-page" lang={locale === "zh" ? "zh-CN" : "en"}>
      <header className="site-header">
        <div className="header-inner">
          <Link className="brand" href={home} aria-label={t.home}>
            <img src="/muxdock-icon.svg" alt="" />
            <span>MuxDock</span>
          </Link>
          <nav className="language-switch" aria-label={t.language}>
            <Link href="/code-signing/" lang="en" aria-current={locale === "en" ? "page" : undefined}>EN</Link>
            <Link href="/zh/code-signing/" lang="zh-CN" aria-current={locale === "zh" ? "page" : undefined}>中文</Link>
          </nav>
          <Link className="header-cta" href={`${home}download/`}>{t.download}</Link>
        </div>
      </header>
      <div className="release-notes-content section-shell">
        <h1>{t.title}</h1>
        <p className="release-notes-intro">{t.intro}</p>

        <section>
          <h2>{t.signing.title}</h2>
          <p>{t.signing.status}</p>
          <p>{t.signing.macos}</p>
          <p>
            {t.signing.updates[0]}
            {t.sentenceGap}
            {t.signing.updates[1]}
            <a href={`${repository}/blob/main/packaging/updater/public-key.txt`}>packaging/updater/public-key.txt</a>
            {t.end}
          </p>
        </section>

        <section>
          <h2>{t.builds.title}</h2>
          <ul>
            {t.builds.items.map((item) => (
              <ListItem key={typeof item === "string" ? item : item.text} item={item} />
            ))}
          </ul>
          <p>
            {t.source}
            <a href={repository}>github.com/daiyongji/muxdock</a> ·{" "}
            <a href={`${repository}/blob/main/.github/workflows/release.yml`}>release.yml</a>
          </p>
        </section>

        <section>
          <h2>{t.team.title}</h2>
          <ul>
            <li>
              {t.team.committers}
              <a href={maintainer}>daiyongji</a>
              {t.team.reviewNote}
            </li>
            <li>
              {t.team.signer}
              <a href={maintainer}>daiyongji</a>
              {t.team.signerNote}
            </li>
          </ul>
        </section>

        <section>
          <h2>{t.privacy.title}</h2>
          <p>{t.privacy.intro}</p>
          <ul>
            {t.privacy.items.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        </section>

        <section>
          <h2>{t.license.title}</h2>
          <p>
            {t.license.before}
            <a href={`${repository}/blob/main/LICENSE`}>{t.license.link}</a>
            {t.license.after}
          </p>
        </section>
      </div>
    </main>
  );
}
