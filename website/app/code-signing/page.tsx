import type { Metadata } from "next";
import { CodeSigningPage } from "../code-signing-page";

export const metadata: Metadata = {
  title: { absolute: "Code signing policy — MuxDock" },
  description: "How MuxDock release packages are built and signed, and what the app sends over the network.",
  alternates: {
    canonical: "/code-signing/",
    languages: { en: "/code-signing/", "zh-CN": "/zh/code-signing/" },
  },
};

export default function CodeSigning() {
  return <CodeSigningPage locale="en" />;
}
