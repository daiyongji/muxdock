import type { Metadata } from "next";
import { BetaPage } from "../../beta-page";
import { loadBetaRelease } from "../../beta-release";

const title = "MuxDock 测试版 — 抢先试用下个版本";
const description = "下载 MuxDock Windows 测试版，在下个正式版之前试用新的修复。";

export const metadata: Metadata = {
  title: { absolute: title },
  description,
  alternates: {
    canonical: "/zh/beta/",
    languages: { en: "/beta/", "zh-CN": "/zh/beta/" },
  },
  openGraph: {
    type: "website",
    url: "/zh/beta/",
    locale: "zh_CN",
    alternateLocale: ["en_US"],
    siteName: "MuxDock",
    title,
    description,
    images: [{ url: "/og.png", alt: "MuxDock — Your AI agents, one native workbench." }],
  },
  twitter: {
    card: "summary_large_image",
    title,
    description,
    images: ["/og.png"],
  },
};

export default function Beta() {
  return <BetaPage locale="zh" beta={loadBetaRelease()} />;
}
