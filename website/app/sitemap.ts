import type { MetadataRoute } from "next";
import { languageAlternates, latestRelease, siteUrl, type PagePaths } from "./site";

export const dynamic = "force-static";

// The beta pages are left out: most of the time they only say that there is
// no beta build.
const pages: { paths: PagePaths; priority: number; followsReleases: boolean }[] = [
  { paths: { en: "/", zh: "/zh/" }, priority: 1, followsReleases: true },
  { paths: { en: "/download/", zh: "/zh/download/" }, priority: 0.9, followsReleases: true },
  { paths: { en: "/changelog/", zh: "/zh/changelog/" }, priority: 0.7, followsReleases: true },
  { paths: { en: "/code-signing/", zh: "/zh/code-signing/" }, priority: 0.3, followsReleases: false },
];

function absolute(paths: PagePaths): Record<string, string> {
  return Object.fromEntries(Object.entries(languageAlternates(paths)).map(([lang, path]) => [lang, `${siteUrl}${path}`]));
}

export default function sitemap(): MetadataRoute.Sitemap {
  return pages.flatMap(({ paths, priority, followsReleases }) =>
    (["en", "zh"] as const).map((locale) => ({
      url: `${siteUrl}${paths[locale]}`,
      ...(followsReleases && latestRelease ? { lastModified: latestRelease.date } : {}),
      changeFrequency: followsReleases ? ("weekly" as const) : ("monthly" as const),
      priority,
      alternates: { languages: absolute(paths) },
    })),
  );
}
