import type { Metadata } from "next";
import { ReleaseNotesPage } from "../release-notes-page";

export const metadata: Metadata = {
  title: { absolute: "Release notes — MuxDock" },
  description: "What’s new in MuxDock for Windows and macOS.",
  alternates: {
    canonical: "/changelog/",
    languages: { en: "/changelog/", "zh-CN": "/zh/changelog/" },
  },
};

export default function ReleaseNotes() {
  return <ReleaseNotesPage locale="en" />;
}