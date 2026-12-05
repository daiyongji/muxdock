import type { Metadata, Viewport } from "next";
import "../globals.css";
import { rootMetadata, rootViewport } from "../site";

// English and Chinese pages have separate root layouts so that each page's
// <html lang> matches its language.
export const metadata: Metadata = rootMetadata;
export const viewport: Viewport = rootViewport;

export default function EnglishLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
