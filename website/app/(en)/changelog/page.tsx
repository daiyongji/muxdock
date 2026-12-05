import type { Metadata } from "next";
import { ReleaseNotesPage, releaseNotesMetadata } from "../../release-notes-page";

export const metadata: Metadata = releaseNotesMetadata("en");

export default function ReleaseNotes() {
  return <ReleaseNotesPage locale="en" />;
}
