import type { Metadata } from "next";
import { ReleaseNotesPage, releaseNotesMetadata } from "../../../release-notes-page";

export const metadata: Metadata = releaseNotesMetadata("zh");

export default function ChineseReleaseNotes() {
  return <ReleaseNotesPage locale="zh" />;
}
