import type { Metadata } from "next";
import "./globals.css";

const title = "MuxDock — The native terminal for AI agents";
const description =
  "MuxDock brings Claude Code, Codex, OpenCode, local terminals, and SSH sessions into one native workbench.";

const siteUrl = process.env.NEXT_PUBLIC_SITE_URL ?? "https://www.muxdock.com";

export const metadata: Metadata = {
  metadataBase: new URL(siteUrl),
  title: { default: title, template: "%s · MuxDock" },
  description,
  alternates: {
    canonical: "/",
    languages: { en: "/", "zh-CN": "/zh/" },
  },
  icons: {
    icon: "/muxdock-icon.svg",
    shortcut: "/muxdock-icon.svg",
    apple: "/muxdock-icon.svg",
  },
  keywords: ["MuxDock", "AI Agent", "Terminal", "Claude Code", "Codex", "OpenCode", "SSH"],
  openGraph: {
    type: "website",
    url: "/",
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

export default function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
