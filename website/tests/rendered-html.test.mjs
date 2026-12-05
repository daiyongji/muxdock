import assert from "node:assert/strict";
import { access, readFile, stat } from "node:fs/promises";
import test from "node:test";

test("serves a complete Linux Host installer beside bilingual download instructions", async () => {
  const source = (await readFile(new URL("../../packaging/linux-host/bootstrap.sh", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  assert.equal(await readFile(new URL("../out/install-host.sh", import.meta.url), "utf8"), source);
  for (const route of ["download", "zh/download"]) {
    const html = await readFile(new URL(`../out/${route}/index.html`, import.meta.url), "utf8");
    assert.match(html, /id="linux-host"/);
    assert.match(html, /curl -fsSL https:\/\/www\.muxdock\.com\/install-host\.sh \| bash/);
    assert.match(html, /Python 3\.11\+/);
    assert.match(html, /muxdock-hostctl/);
    assert.match(html, /href="\/install-host.sh"/);
    assert.match(html, /href="\/host\/channels\/preview\/latest.json"/);
  }
});

test("exports English as the default MuxDock landing page", async () => {
  const html = await readFile(new URL("../out/index.html", import.meta.url), "utf8");
  assert.match(html, /<html lang="en">/i);
  assert.match(html, /<title>MuxDock — Native terminal for Claude Code, Codex &amp; OpenCode<\/title>/i);
  assert.match(html, /Your AI agents/);
  assert.match(html, /One workbench for the tools you already use/);
  assert.match(html, /Agent Dock/);
  assert.match(html, /Live Share/);
  assert.match(html, /Windows 10 21H2\+/);
  assert.doesNotMatch(html, /Windows 11\+/);
  assert.match(html, /macOS 12\+/);
  assert.match(html, /href="\/zh\/"/);
  assert.match(html, /href="\/download\/"/);
  assert.doesNotMatch(html, /你的 AI Agent/);
  assert.match(html, /https:\/\/www\.muxdock\.com\/og\.png/);
  assert.match(html, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/?"/);
  assert.doesNotMatch(html, /codex-preview|SkeletonPreview|Your site is taking shape/);
  // The release shipped and the source is public: no "being finished" copy.
  assert.doesNotMatch(html, /public release is being finished|PUBLIC RELEASE TRACK/i);
  assert.match(html, /href="https:\/\/github\.com\/daiyongji\/muxdock"/);
  assert.match(html, /href="\/changelog\/"/);
  assert.match(html, /id="features"/);
  assert.match(html, /Shared projects on your own server/);
  assert.match(html, /Session Connect|SESSION CONNECT/);
  assert.match(html, /id="faq"/);
  assert.match(html, /<img[^>]+src="\/screenshots\/muxdock-agent-dock-windows\.webp"[^>]+alt="MuxDock on Windows/);
  assert.match(html, /<link rel="alternate" hrefLang="x-default" href="https:\/\/www\.muxdock\.com\/"/);
  assert.match(html, /<meta property="og:image:width" content="1280"/);
});

/** The schema.org graph of a page, parsed. */
function structuredData(html) {
  const blocks = [...html.matchAll(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)];
  assert.equal(blocks.length, 1, "one JSON-LD block");
  return JSON.parse(blocks[0][1])["@graph"];
}

test("describes the app, the site and the FAQ as schema.org data in both languages", async () => {
  for (const [route, lang, faqTitle] of [["index.html", "en", /What is MuxDock\?/], ["zh/index.html", "zh-CN", /MuxDock 是什么？/]]) {
    const html = await readFile(new URL(`../out/${route}`, import.meta.url), "utf8");
    const graph = structuredData(html);
    const app = graph.find((node) => node["@type"] === "SoftwareApplication");
    assert.equal(app.name, "MuxDock");
    assert.equal(app.applicationCategory, "DeveloperApplication");
    assert.equal(app.isAccessibleForFree, true);
    assert.deepEqual(app.offers, { "@type": "Offer", price: "0", priceCurrency: "USD" });
    assert.equal(app.inLanguage, lang);
    assert.match(app.downloadUrl, /^https:\/\/www\.muxdock\.com\/(zh\/)?download\/$/);
    assert.match(app.softwareVersion, /^\d+\.\d+\.\d+$/);
    assert.deepEqual(app.sameAs, ["https://github.com/daiyongji/muxdock"]);
    assert.ok(graph.some((node) => node["@type"] === "WebSite"));
    const faq = graph.find((node) => node["@type"] === "FAQPage");
    assert.ok(faq.mainEntity.length >= 6);
    assert.match(faq.mainEntity[0].name, faqTitle);
    // Every FAQ answer in the data is also visible on the page.
    for (const question of faq.mainEntity) {
      assert.ok(html.includes(question.name.replaceAll("&", "&amp;")), question.name);
    }
  }
});

test("exports a complete Chinese route with reciprocal language navigation", async () => {
  const html = await readFile(new URL("../out/zh/index.html", import.meta.url), "utf8");
  assert.match(html, /<main id="top" lang="zh-CN">/i);
  assert.match(html, /<html lang="zh-CN">/i);
  assert.match(html, /<title>MuxDock — 为 Claude Code、Codex、OpenCode 打造的原生终端<\/title>/i);
  assert.match(html, /你的 AI Agent/);
  assert.match(html, /一套工作台，连接你已经在用的工具/);
  assert.match(html, /<a lang="en"[^>]*href="\/"[^>]*>EN<\/a>/);
  assert.match(html, /href="\/zh\/download\/"/);
  assert.match(html, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/zh\/"/);
  assert.match(html, /https:\/\/www\.muxdock\.com\/og\.png/);
});

test("exports bilingual download routes with a fail-closed release state", async () => {
  const [english, chinese] = await Promise.all([
    readFile(new URL("../out/download/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/zh/download/index.html", import.meta.url), "utf8"),
  ]);

  assert.match(english, /<title>Download MuxDock — Windows and macOS<\/title>/i);
  assert.match(english, /Download MuxDock/);
  assert.match(english, /Windows 10 21H2\+/);
  assert.doesNotMatch(english, /Windows 11\+/);
  assert.match(english, /macOS 12\+/);
  assert.doesNotMatch(english, /macOS 14\+/);
  assert.match(english, /class="download-platform-grid"/);
  assert.match(english, /<h2>Windows<\/h2>/);
  assert.match(english, /<h2>macOS<\/h2>/);
  assert.match(english, /Apple silicon/);
  assert.match(english, />Intel</);
  assert.match(english, /href="\/zh\/download\/"/);
  assert.match(english, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/download\/"/);
  assert.doesNotMatch(english, /download-hero|download-channel|download-details/);

  assert.match(chinese, /<main id="top" class="download-page" lang="zh-CN"/i);
  assert.match(chinese, /<title>下载 MuxDock — Windows 与 macOS<\/title>/i);
  assert.match(chinese, /下载 MuxDock/);
  assert.match(chinese, /Windows 10 21H2\+/);
  assert.doesNotMatch(chinese, /Windows 11\+/);
  assert.match(chinese, /href="\/download\/"/);
  assert.match(chinese, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/zh\/download\/"/);

  const injected = process.env.MUXDOCK_DOWNLOAD_RELEASE_JSON;
  if (injected) {
    const release = JSON.parse(injected);
    assert.match(english, new RegExp(`data-release-version="${release.version.replaceAll(".", "\\.")}"`));
    const renderedVersion = `v(?:<!-- -->)?${release.version.replaceAll(".", "\\.")}`;
    assert.match(english, new RegExp(`<strong>${renderedVersion}<\\/strong>`));
    assert.match(chinese, new RegExp(`<strong>${renderedVersion}<\\/strong>`));
    // The independent Linux Host preview appears after the desktop downloads.
    assert.doesNotMatch(english.split('id="linux-host"')[0], /\b(?:Preview|Stable)\b/);
    assert.doesNotMatch(chinese.split('id="linux-host"')[0], /预览版|稳定版/);
    const unsignedWindows = ["windows-x86_64", "windows-x86_64-portable"]
      .some((id) => release.artifacts[id]?.signature === "unsigned");
    for (const html of [english, chinese]) {
      if (unsignedWindows) {
        assert.match(html, /href="#windows-startup-help"/);
        assert.match(html, /id="windows-startup-help"/);
        assert.match(html, /href="https:\/\/support\.microsoft\.com\//);
      } else {
        assert.doesNotMatch(html, /id="windows-startup-help"/);
      }
    }
    for (const artifact of Object.values(release.artifacts)) {
      assert.ok(english.includes(artifact.url));
    }
    if (release.channel === "preview") {
      assert.match(english, /data-release-channel="preview"/);
      assert.match(english, /Download \.msi/);
      if (release.artifacts["windows-x86_64-portable"]) {
        assert.match(english, /Portable \.zip/);
        assert.match(chinese, /Portable \.zip/);
      }
      assert.doesNotMatch(english, /Preview notes|Unknown publisher|SmartScreen|not code-signed/);
      assert.doesNotMatch(english, /UNSIGNED \.msi|Download unsigned/);
      assert.match(chinese, /下载 \.msi/);
      assert.doesNotMatch(chinese, /预览版说明|未知发布者|SmartScreen|未做代码签名|下载未签名/);
    }
  } else {
    assert.match(english, /data-release-state="pending"/);
    assert.match(english, /Coming soon/);
    assert.match(chinese, /即将开放/);
    assert.doesNotMatch(english, /href="https:\/\/[^" ]+\.(?:msi|dmg|zip)"/i);
    assert.doesNotMatch(english, /id="windows-startup-help"/);
    assert.doesNotMatch(chinese, /id="windows-startup-help"/);
  }
});

test("exports bilingual beta routes that appear only with a beta build", async () => {
  const [english, chinese, download, zhDownload] = await Promise.all([
    readFile(new URL("../out/beta/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/zh/beta/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/download/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/zh/download/index.html", import.meta.url), "utf8"),
  ]);
  assert.match(english, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/beta\/"/);
  assert.match(chinese, /<link rel="canonical" href="https:\/\/www\.muxdock\.com\/zh\/beta\/"/);
  assert.match(english, /href="\/zh\/beta\/"/);
  assert.match(chinese, /href="\/beta\/"/);
  assert.match(english, /href="\/download\/"/);

  const injected = process.env.MUXDOCK_BETA_RELEASE_JSON;
  if (!injected) {
    assert.match(english, /data-beta-state="none"/);
    assert.match(english, /There is no beta build right now/);
    assert.match(chinese, /目前没有测试版/);
    assert.doesNotMatch(english, /href="https:\/\/[^" ]+\.zip"/);
    assert.doesNotMatch(download, /href="\/beta\/"/);
    assert.doesNotMatch(zhDownload, /href="\/zh\/beta\/"/);
    return;
  }
  const beta = JSON.parse(injected);
  for (const html of [english, chinese]) {
    assert.match(html, new RegExp(`data-beta-commit="${beta.commit}"`));
    for (const artifact of Object.values(beta.artifacts)) {
      assert.ok(html.includes(artifact.url));
      assert.ok(html.includes(artifact.sha256));
    }
  }
  // It is plainly a test build: unsigned, no self-update, shared settings.
  assert.match(english, /This is a test build/);
  assert.match(english, /does not update itself/);
  assert.match(english, /Quit the installed app/);
  assert.match(chinese, /这是测试版/);
  assert.match(chinese, /不会自动更新/);
  assert.match(chinese, /先退出已安装的 MuxDock/);
  for (const line of beta.highlights.en) {
    assert.ok(english.includes(line), line);
  }
  for (const line of beta.highlights.zh) {
    assert.ok(chinese.includes(line), line);
  }
  assert.match(download, /href="\/beta\/"/);
  assert.match(zhDownload, /href="\/zh\/beta\/"/);
});

test("keeps starter artifacts out and ships brand assets", async () => {
  const [page, landingPage, layout, css, packageJson, ogImage] = await Promise.all([
    readFile(new URL("../app/(en)/page.tsx", import.meta.url), "utf8"),
    readFile(new URL("../app/landing-page.tsx", import.meta.url), "utf8"),
    readFile(new URL("../app/site.ts", import.meta.url), "utf8"),
    readFile(new URL("../app/globals.css", import.meta.url), "utf8"),
    readFile(new URL("../package.json", import.meta.url), "utf8"),
    stat(new URL("../out/og.png", import.meta.url)),
  ]);

  assert.match(page, /locale="en"/);
  assert.match(landingPage, /id="live-share"/);
  assert.match(landingPage, /className="language-switch"/);
  assert.match(layout, /metadataBase/);
  assert.match(css, /prefers-reduced-motion:\s*reduce/);
  assert.match(packageJson, /"name": "muxdock-website"/);
  assert.doesNotMatch(packageJson, /react-loading-skeleton/);
  assert.ok(ogImage.size > 100_000);

  await access(new URL("../public/muxdock-icon.svg", import.meta.url));
  await access(new URL("../public/fonts/JetBrainsMono-Regular.ttf", import.meta.url));
  await assert.rejects(access(new URL("../.openai/hosting.json", import.meta.url)));
  await assert.rejects(access(new URL("../app/_sites-preview", import.meta.url)));
});

test("keeps the landing-page type scale compact", async () => {
  const css = await readFile(new URL("../app/globals.css", import.meta.url), "utf8");

  assert.match(css, /\.hero h1\s*\{[^}]*font-size:\s*clamp\(40px,\s*4vw,\s*60px\)/s);
  assert.match(css, /\.intro-grid h2\s*\{[^}]*font-size:\s*clamp\(28px,\s*2\.3vw,\s*34px\)/s);
  assert.match(css, /\.feature-copy h3\s*\{[^}]*font-size:\s*clamp\(23px,\s*2vw,\s*28px\)/s);
  assert.match(css, /\.workflow h2\s*\{[^}]*font-size:\s*clamp\(29px,\s*2\.5vw,\s*36px\)/s);
  assert.match(css, /@media \(max-width:\s*720px\)[\s\S]*?\.hero h1\s*\{[^}]*font-size:\s*clamp\(34px,\s*9\.6vw,\s*40px\)/);
});

test("keeps the Windows download action in the compact first-screen flow", async () => {
  const [html, css] = await Promise.all([
    readFile(new URL("../out/download/index.html", import.meta.url), "utf8"),
    readFile(new URL("../app/globals.css", import.meta.url), "utf8"),
  ]);

  assert.ok(html.indexOf("download-intro") < html.indexOf("download-platform-grid"));
  assert.ok(html.indexOf("download-platform-grid") < html.indexOf("download-option"));
  assert.doesNotMatch(html, /download-hero|download-channel|download-details/);
  assert.match(css, /\.download-simple\s*\{[^}]*padding-top:\s*64px/s);
  assert.match(css, /\.download-platform-grid\s*\{[^}]*margin:\s*42px auto 0/s);
});

test("keeps feature-card copy and diagram labels readable", async () => {
  const css = await readFile(new URL("../app/globals.css", import.meta.url), "utf8");

  assert.match(css, /\.feature-index\s*\{[^}]*color:\s*#95a2b1;[^}]*font-size:\s*10px/s);
  assert.match(css, /\.feature-copy > p\s*\{[^}]*color:\s*#b7c1ce;[^}]*font-size:\s*16px/s);
  assert.match(css, /\.agent-dock-demo \.agent-card-top div > span,[^{]+\{\s*font-size:\s*10px/s);
  assert.match(css, /\.viewer-node\s*\{[^}]*color:\s*#d0d7e1;[^}]*font-size:\s*9px/s);
  assert.match(css, /\.share-capabilities span\s*\{[^}]*color:\s*#a8b3c0;[^}]*font-size:\s*9px/s);
  assert.match(css, /\.remote-details\s*\{[^}]*color:\s*#adb8c6;[^}]*font-size:\s*11px/s);
  assert.match(css, /\.layout-pane span\s*\{[^}]*color:\s*#a7b2c0;[^}]*font-size:\s*9px/s);
});

test("exports a bilingual code signing policy linked from the home and download pages", async () => {
  const [en, zh] = await Promise.all([
    readFile(new URL("../out/code-signing/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/zh/code-signing/index.html", import.meta.url), "utf8"),
  ]);
  for (const html of [en, zh]) {
    // Windows packages are unsigned: the policy must not name a signing service.
    assert.doesNotMatch(html, /SignPath/);
    assert.match(html, /href="https:\/\/github\.com\/daiyongji"/);
    assert.match(html, /gh attestation verify/);
    assert.match(html, /share\.muxdock\.com/);
    assert.match(html, /href="https:\/\/github\.com\/daiyongji\/muxdock\/blob\/main\/LICENSE"/);
  }
  assert.match(en, /<title>Code signing policy — MuxDock<\/title>/);
  assert.match(en, /Settings → Advanced → Updates → Automatic updates/);
  assert.match(en, /License and warranty/);
  assert.match(en, /without warranty of any kind/);
  assert.match(zh, /<title>代码签名政策 — MuxDock<\/title>/);
  assert.match(zh, /设置 → 高级 → 更新 → 自动更新/);
  assert.match(zh, /许可与免责/);
  assert.match(zh, /不附带任何形式的担保/);
  for (const route of ["index.html", "download/index.html"]) {
    const html = await readFile(new URL(`../out/${route}`, import.meta.url), "utf8");
    assert.match(html, /href="\/code-signing\/"[^>]*>Code signing policy</);
  }
  assert.match(en, /Windows packages are not code-signed\./);
  assert.match(zh, /Windows 安装包没有代码签名。/);
  const enDownload = await readFile(new URL("../out/download/index.html", import.meta.url), "utf8");
  assert.match(enDownload, /Windows packages are not code-signed\. When you open one, Windows SmartScreen may warn/);
  assert.doesNotMatch(enDownload, /SignPath/);
  assert.match(enDownload, /href="\/code-signing\/"[^>]*>code signing policy</);
  const zhDownload = await readFile(new URL("../out/zh/download/index.html", import.meta.url), "utf8");
  assert.match(zhDownload, /Windows 安装包没有代码签名。打开时 Windows SmartScreen 可能提示/);
  assert.doesNotMatch(zhDownload, /SignPath/);
  assert.match(zhDownload, /href="\/zh\/code-signing\/"[^>]*>代码签名政策</);
  for (const route of ["zh/index.html", "zh/download/index.html"]) {
    const html = await readFile(new URL(`../out/${route}`, import.meta.url), "utf8");
    assert.match(html, /href="\/zh\/code-signing\/"[^>]*>代码签名政策</);
  }
});

test("gives every page an <html lang> that matches its language", async () => {
  for (const route of ["index.html", "download/index.html", "changelog/index.html", "code-signing/index.html", "beta/index.html"]) {
    const english = await readFile(new URL(`../out/${route}`, import.meta.url), "utf8");
    const chinese = await readFile(new URL(`../out/zh/${route}`, import.meta.url), "utf8");
    assert.match(english, /<html lang="en">/, route);
    assert.match(chinese, /<html lang="zh-CN">/, `zh/${route}`);
    assert.match(english, /hrefLang="x-default"/, route);
    assert.match(chinese, /hrefLang="x-default"/, `zh/${route}`);
  }
  const notFound = await readFile(new URL("../out/404.html", import.meta.url), "utf8");
  assert.match(notFound, /<meta name="robots" content="noindex"/);
  assert.match(notFound, /This page could not be found\./);
  assert.match(notFound, /href="\/zh\/"/);
});

test("publishes robots.txt and a bilingual sitemap", async () => {
  const [robots, sitemap] = await Promise.all([
    readFile(new URL("../out/robots.txt", import.meta.url), "utf8"),
    readFile(new URL("../out/sitemap.xml", import.meta.url), "utf8"),
  ]);
  assert.match(robots, /^User-Agent: \*$/m);
  assert.match(robots, /^Allow: \/$/m);
  assert.match(robots, /^Disallow: \/channels\/$/m);
  assert.match(robots, /^Sitemap: https:\/\/www\.muxdock\.com\/sitemap\.xml$/m);
  for (const path of ["/", "/zh/", "/download/", "/zh/download/", "/changelog/", "/zh/changelog/", "/code-signing/", "/zh/code-signing/"]) {
    assert.match(sitemap, new RegExp(`<loc>https://www\\.muxdock\\.com${path.replaceAll("/", "\\/")}</loc>`), path);
  }
  assert.doesNotMatch(sitemap, /\/beta\//);
  assert.match(sitemap, /hreflang="x-default"/);
});

test("lists every imported release note, newest first, in both languages", async () => {
  const notes = JSON.parse(await readFile(new URL("../app/release-notes.json", import.meta.url), "utf8"));
  assert.ok(notes.length > 0);
  const [english, chinese] = await Promise.all([
    readFile(new URL("../out/changelog/index.html", import.meta.url), "utf8"),
    readFile(new URL("../out/zh/changelog/index.html", import.meta.url), "utf8"),
  ]);
  const latest = notes[0].version;
  assert.match(english, new RegExp(`<title>MuxDock release notes — what&#x27;s new in each version</title>`));
  assert.match(english, new RegExp(`Latest: v${latest.replaceAll(".", "\\.")}`));
  let previous = -1;
  for (const note of notes) {
    const at = english.indexOf(`id="v${note.version}"`);
    assert.ok(at > previous, `v${note.version} in order`);
    previous = at;
    assert.ok(chinese.includes(`id="v${note.version}"`), `zh v${note.version}`);
  }
  assert.match(english, /href="https:\/\/github\.com\/daiyongji\/muxdock"/);
  assert.match(chinese, /MuxDock 已以 MIT 许可证开源/);
  assert.doesNotMatch(english, /v0\.1\.4</);
});
