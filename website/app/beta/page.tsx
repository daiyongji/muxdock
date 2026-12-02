import type { Metadata } from "next";
import { BetaPage } from "../beta-page";
import { loadBetaRelease } from "../beta-release";

const title = "MuxDock Beta — Try the next release early";
const description =
  "Download the MuxDock beta build for Windows to try fixes before the next release.";

export const metadata: Metadata = {
  title: { absolute: title },
  description,
  alternates: {
    canonical: "/beta/",
    languages: { en: "/beta/", "zh-CN": "/zh/beta/" },
  },
  openGraph: {
    type: "website",
    url: "/beta/",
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

export default function Beta() {
  return <BetaPage locale="en" beta={loadBetaRelease()} />;
}
