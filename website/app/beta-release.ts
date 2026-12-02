import {
  DOWNLOAD_ARTIFACT_IDS,
  parseArtifact,
  type DownloadArtifact,
  type DownloadArtifactId,
} from "./download-release";

/**
 * A beta build: made from `main` between releases so testers can try fixes
 * early. It never reaches the in-app updater, so the page is the only way to
 * get it, and the page has to say what is in it.
 */
export type BetaRelease = {
  /** The release the build is based on (its binary reports this version). */
  version: string;
  /** Short commit the build was made from; shown beside the app's version. */
  commit: string;
  publishedAt: string;
  highlights: { en: string[]; zh: string[] };
  artifacts: Partial<Record<DownloadArtifactId, DownloadArtifact>>;
};

const MAX_HIGHLIGHTS = 12;
const MAX_HIGHLIGHT_LENGTH = 300;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseHighlights(value: unknown, field: string): string[] {
  if (!Array.isArray(value) || value.length === 0 || value.length > MAX_HIGHLIGHTS) {
    throw new Error(`${field} must list 1 to ${MAX_HIGHLIGHTS} changes`);
  }
  return value.map((item, index) => {
    if (typeof item !== "string" || !item.trim() || item.length > MAX_HIGHLIGHT_LENGTH) {
      throw new Error(`${field}[${index}] must be non-empty text of at most ${MAX_HIGHLIGHT_LENGTH} characters`);
    }
    return item.trim();
  });
}

export function parseBetaRelease(value: unknown): BetaRelease {
  if (!isRecord(value)) {
    throw new Error("beta release must be an object");
  }
  if (typeof value.version !== "string" || !/^\d+\.\d+\.\d+$/.test(value.version)) {
    throw new Error("beta release version must be the base release version, such as 0.1.33");
  }
  if (typeof value.commit !== "string" || !/^[0-9a-f]{7,12}$/.test(value.commit)) {
    throw new Error("beta release commit must be 7 to 12 lowercase hexadecimal characters");
  }
  if (typeof value.publishedAt !== "string" || Number.isNaN(Date.parse(value.publishedAt))) {
    throw new Error("beta release publishedAt must be an RFC 3339 date or timestamp");
  }
  if (!isRecord(value.highlights)) {
    throw new Error("beta release highlights must hold en and zh lists");
  }
  if (!isRecord(value.artifacts)) {
    throw new Error("beta release artifacts must be an object");
  }
  const artifactValues = value.artifacts;
  const unknownIds = Object.keys(artifactValues).filter(
    (id) => !(DOWNLOAD_ARTIFACT_IDS as readonly string[]).includes(id),
  );
  if (unknownIds.length > 0) {
    throw new Error(`beta release contains unknown artifact ${unknownIds[0]}`);
  }
  const artifacts = Object.fromEntries(
    DOWNLOAD_ARTIFACT_IDS
      .filter((id) => artifactValues[id] !== undefined)
      .map((id) => [id, parseArtifact(artifactValues[id], `artifacts.${id}`)]),
  ) as Partial<Record<DownloadArtifactId, DownloadArtifact>>;
  if (Object.keys(artifacts).length === 0) {
    throw new Error("beta release must contain at least one artifact");
  }
  for (const [id, artifact] of Object.entries(artifacts)) {
    // Beta files live apart from the immutable release directories.
    if (!new URL(artifact.url).pathname.startsWith(`/releases/beta/${value.commit}/`)) {
      throw new Error(`artifacts.${id}.url must be below /releases/beta/${value.commit}/`);
    }
  }

  return {
    version: value.version,
    commit: value.commit,
    publishedAt: value.publishedAt,
    highlights: {
      en: parseHighlights(value.highlights.en, "highlights.en"),
      zh: parseHighlights(value.highlights.zh, "highlights.zh"),
    },
    artifacts,
  };
}

/**
 * Like the stable release, a beta appears only when the release script
 * validated its manifest and injected the public JSON. Without it the beta
 * page says there is no beta build and the download page shows no link.
 */
export function loadBetaRelease(): BetaRelease | null {
  const raw = process.env.MUXDOCK_BETA_RELEASE_JSON?.trim();
  if (!raw) {
    return null;
  }
  try {
    return parseBetaRelease(JSON.parse(raw));
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`invalid MUXDOCK_BETA_RELEASE_JSON: ${detail}`);
  }
}
