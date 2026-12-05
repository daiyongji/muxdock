import type { Metadata } from "next";
import { CodeSigningPage } from "../../code-signing-page";
import { pageMetadata } from "../../site";

export const metadata: Metadata = pageMetadata({
  locale: "en",
  paths: { en: "/code-signing/", zh: "/zh/code-signing/" },
  title: "Code signing policy — MuxDock",
  description: "How MuxDock release packages are built and signed, and what the app sends over the network.",
});

export default function CodeSigning() {
  return <CodeSigningPage locale="en" />;
}
