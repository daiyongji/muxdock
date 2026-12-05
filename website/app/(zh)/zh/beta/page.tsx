import type { Metadata } from "next";
import { BetaPage } from "../../../beta-page";
import { loadBetaRelease } from "../../../beta-release";
import { pageMetadata } from "../../../site";

export const metadata: Metadata = pageMetadata({
  locale: "zh",
  paths: { en: "/beta/", zh: "/zh/beta/" },
  title: "MuxDock 测试版 — 抢先试用下个版本",
  description: "下载 MuxDock Windows 测试版，在下个正式版之前试用新的修复。",
});

export default function Beta() {
  return <BetaPage locale="zh" beta={loadBetaRelease()} />;
}
