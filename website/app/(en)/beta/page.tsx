import type { Metadata } from "next";
import { BetaPage } from "../../beta-page";
import { loadBetaRelease } from "../../beta-release";
import { pageMetadata } from "../../site";

export const metadata: Metadata = pageMetadata({
  locale: "en",
  paths: { en: "/beta/", zh: "/zh/beta/" },
  title: "MuxDock Beta — Try the next release early",
  description: "Download the MuxDock beta build for Windows to try fixes before the next release.",
});

export default function Beta() {
  return <BetaPage locale="en" beta={loadBetaRelease()} />;
}
