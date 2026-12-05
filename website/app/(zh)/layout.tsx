import type { Metadata, Viewport } from "next";
import "../globals.css";
import { rootMetadata, rootViewport } from "../site";

export const metadata: Metadata = rootMetadata;
export const viewport: Viewport = rootViewport;

export default function ChineseLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="zh-CN">
      <body>{children}</body>
    </html>
  );
}
