import type { Metadata } from "next";
import { loadDownloadRelease } from "../../download-release";
import { LandingPage, landingMetadata } from "../../landing-page";

export const metadata: Metadata = landingMetadata("zh");

export default function ChineseHome() {
  return <LandingPage locale="zh" release={loadDownloadRelease()} />;
}
