import type { Metadata } from "next";
import { DownloadPage } from "../../../download-page";
import { loadBetaRelease } from "../../../beta-release";
import { loadDownloadRelease } from "../../../download-release";
import { pageMetadata } from "../../../site";

export const metadata: Metadata = pageMetadata({
  locale: "zh",
  paths: { en: "/download/", zh: "/zh/download/" },
  title: "下载 MuxDock — Windows 与 macOS",
  description:
    "免费下载 MuxDock：为 Claude Code、Codex 和 OpenCode 打造的开源原生终端。支持 Windows 10 21H2+（MSI 安装包或 Portable ZIP）与 macOS 12+（Apple 芯片和 Intel），附 SHA-256 校验值。",
});

export default function ChineseDownload() {
  return <DownloadPage locale="zh" release={loadDownloadRelease()} beta={loadBetaRelease()} />;
}
