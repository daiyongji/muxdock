import type { Metadata } from "next";
import { CodeSigningPage } from "../../../code-signing-page";
import { pageMetadata } from "../../../site";

export const metadata: Metadata = pageMetadata({
  locale: "zh",
  paths: { en: "/code-signing/", zh: "/zh/code-signing/" },
  title: "代码签名政策 — MuxDock",
  description: "MuxDock 安装包如何构建和签名，以及程序会通过网络发送什么。",
});

export default function CodeSigningZh() {
  return <CodeSigningPage locale="zh" />;
}
