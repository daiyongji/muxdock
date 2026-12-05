import type { Metadata } from "next";
import { loadDownloadRelease } from "../download-release";
import { LandingPage, landingMetadata } from "../landing-page";

export const metadata: Metadata = landingMetadata("en");

export default function Home() {
  return <LandingPage locale="en" release={loadDownloadRelease()} />;
}
