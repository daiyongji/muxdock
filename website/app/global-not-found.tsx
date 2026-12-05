import type { Metadata, Viewport } from "next";
import Link from "next/link";
import "./globals.css";
import { rootMetadata, rootViewport } from "./site";

/* eslint-disable @next/next/no-img-element */

// The site has one root layout per language, so the 404 page brings its own
// <html> (Next's global-not-found).
export const metadata: Metadata = {
  ...rootMetadata,
  // Next adds <meta name="robots" content="noindex"> to the 404 page itself.
  title: "Page not found — MuxDock",
};
export const viewport: Viewport = rootViewport;

export default function GlobalNotFound() {
  return (
    <html lang="en">
      <body>
        <main className="not-found-page section-shell">
          <img src="/muxdock-icon.svg" alt="" width={56} height={56} />
          <h1>404</h1>
          <p>This page could not be found.</p>
          <p lang="zh-CN">找不到这个页面。</p>
          <nav>
            <Link href="/">MuxDock home</Link>
            <Link href="/zh/" lang="zh-CN">中文首页</Link>
            <Link href="/download/">Download</Link>
          </nav>
        </main>
      </body>
    </html>
  );
}
