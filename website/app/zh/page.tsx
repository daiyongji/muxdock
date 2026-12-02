import type { Metadata } from "next";
import { LandingPage } from "../landing-page";

const title = "MuxDock — 为 AI Agent 而生的原生终端";
const description =
  "MuxDock 把 Claude Code、Codex、OpenCode、本地终端与 SSH 会话装进同一个原生工作台。";

export const metadata: Metadata = {
  title: { absolute: title },
  description,
  alternates: {
    canonical: "/zh/",
    languages: { en: "/", "zh-CN": "/zh/" },
  },
  openGraph: {
    type: "website",
    url: "/zh/",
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

export default function ChineseHome() {
  return <LandingPage locale="zh" />;
}
