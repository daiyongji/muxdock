import type { Metadata, Viewport } from "next";
import releaseNotes from "./release-notes.json";

export type Locale = "en" | "zh";

export const siteUrl = (process.env.NEXT_PUBLIC_SITE_URL ?? "https://www.muxdock.com").replace(/\/$/, "");
export const repositoryUrl = "https://github.com/daiyongji/muxdock";
export const screenshotPath = "/screenshots/muxdock-agent-dock-windows.webp";

export type ReleaseNote = { version: string; date: string; en: string[]; zh: string[] };

/** Release notes, newest first (imported by `npm run import-notes`). */
export const releases: ReleaseNote[] = releaseNotes;
export const latestRelease: ReleaseNote | undefined = releases[0];

const ogImage = {
  url: "/og.png",
  width: 1280,
  height: 640,
  alt: "MuxDock — Your AI agents, one native workbench.",
};

/** The English and Chinese routes of one page. */
export type PagePaths = { en: string; zh: string };

export function languageAlternates(paths: PagePaths) {
  return { en: paths.en, "zh-CN": paths.zh, "x-default": paths.en };
}

/** Title, description, canonical, hreflang and social cards for one page. */
export function pageMetadata({
  locale,
  paths,
  title,
  description,
  keywords,
}: {
  locale: Locale;
  paths: PagePaths;
  title: string;
  description: string;
  keywords?: string[];
}): Metadata {
  const url = paths[locale];
  return {
    title: { absolute: title },
    description,
    ...(keywords ? { keywords } : {}),
    alternates: { canonical: url, languages: languageAlternates(paths) },
    openGraph: {
      type: "website",
      url,
      locale: locale === "zh" ? "zh_CN" : "en_US",
      alternateLocale: [locale === "zh" ? "en_US" : "zh_CN"],
      siteName: "MuxDock",
      title,
      description,
      images: [ogImage],
    },
    twitter: {
      card: "summary_large_image",
      title,
      description,
      images: [ogImage.url],
    },
  };
}

/** Shared by both root layouts; each page adds its own title and description. */
export const rootMetadata: Metadata = {
  metadataBase: new URL(siteUrl),
  applicationName: "MuxDock",
  authors: [{ name: "MuxDock", url: repositoryUrl }],
  creator: "MuxDock",
  publisher: "MuxDock",
  category: "technology",
  icons: {
    icon: "/muxdock-icon.svg",
    shortcut: "/muxdock-icon.svg",
    apple: "/muxdock-icon.svg",
  },
  formatDetection: { telephone: false, email: false, address: false },
};

export const rootViewport: Viewport = {
  themeColor: "#07090d",
  colorScheme: "dark",
};
