import type { Metadata } from "next";
import { DownloadPage } from "../../download-page";
import { loadBetaRelease } from "../../beta-release";
import { loadDownloadRelease } from "../../download-release";
import { pageMetadata } from "../../site";

export const metadata: Metadata = pageMetadata({
  locale: "en",
  paths: { en: "/download/", zh: "/zh/download/" },
  title: "Download MuxDock — Windows and macOS",
  description:
    "Download MuxDock free: the open-source terminal for Claude Code, Codex and OpenCode. Windows 10 21H2+ (MSI or portable ZIP) and macOS 12+ (Apple silicon and Intel), with SHA-256 checksums.",
});

export default function Download() {
  return <DownloadPage locale="en" release={loadDownloadRelease()} beta={loadBetaRelease()} />;
}
