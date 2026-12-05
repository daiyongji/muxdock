import type { Metadata } from "next";
import { CodeSigningPage } from "../../code-signing-page";

export const metadata: Metadata = {
  title: { absolute: "代码签名政策 — MuxDock" },
  description: "MuxDock 安装包如何构建和签名，以及程序会通过网络发送什么。",
  alternates: {
    canonical: "/zh/code-signing/",
    languages: { en: "/code-signing/", "zh-CN": "/zh/code-signing/" },
  },
};

export default function CodeSigningZh() {
  return <CodeSigningPage locale="zh" />;
}
