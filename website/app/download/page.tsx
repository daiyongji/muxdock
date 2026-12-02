import type { Metadata } from "next";
import { DownloadPage } from "../download-page";
import { loadBetaRelease } from "../beta-release";
import { loadDownloadRelease } from "../download-release";

const title = "Download MuxDock — Windows and macOS";
const description =
  "Download verified native MuxDock releases for Windows 10 21H2+ and macOS 12+.";

export const metadata: Metadata = {
  title: { absolute: title },
  description,
  alternates: {
    canonical: "/download/",
    languages: { en: "/download/", "zh-CN": "/zh/download/" },
  },
  openGraph: {
    type: "website",
    url: "/download/",
    locale: "en_US",
    alternateLocale: ["zh_CN"],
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

export default function Download() {
  return <DownloadPage locale="en" release={loadDownloadRelease()} beta={loadBetaRelease()} />;
}
