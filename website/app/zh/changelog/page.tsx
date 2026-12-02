import type { Metadata } from "next";
import { ReleaseNotesPage } from "../../release-notes-page";

export const metadata: Metadata = {
  title: { absolute: "更新说明 — MuxDock" },
  description: "了解 MuxDock Windows 与 macOS 版本的最新改进。",
  alternates: {
    canonical: "/zh/changelog/",
    languages: { en: "/changelog/", "zh-CN": "/zh/changelog/" },
  },
};

export default function ChineseReleaseNotes() {
  return <ReleaseNotesPage locale="zh" />;
}