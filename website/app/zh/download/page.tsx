import type { Metadata } from "next";
import { DownloadPage } from "../../download-page";
import { loadBetaRelease } from "../../beta-release";
import { loadDownloadRelease } from "../../download-release";

const title = "下载 MuxDock — Windows 与 macOS";
const description = "下载经过验证的 MuxDock 原生版本，支持 Windows 10 21H2+ 与 macOS 12+。";

export const metadata: Metadata = {
  title: { absolute: title },
  description,
  alternates: {
    canonical: "/zh/download/",
    languages: { en: "/download/", "zh-CN": "/zh/download/" },
  },
  openGraph: {
    type: "website",
    url: "/zh/download/",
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

export default function ChineseDownload() {
  return <DownloadPage locale="zh" release={loadDownloadRelease()} beta={loadBetaRelease()} />;
}
