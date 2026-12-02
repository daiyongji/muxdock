export const DOWNLOAD_ARTIFACT_IDS = [
  "windows-x86_64",
  "windows-x86_64-portable",
  "macos-aarch64",
  "macos-x86_64",
] as const;

const REQUIRED_STABLE_ARTIFACT_IDS = [
  "windows-x86_64",
  "macos-aarch64",
  "macos-x86_64",
] as const;

export type DownloadArtifactId = (typeof DOWNLOAD_ARTIFACT_IDS)[number];

export type DownloadChannel = "preview" | "stable";
export type DownloadSignature = "signed" | "unsigned";

export type DownloadArtifact = {
  url: string;
  sha256: string;
  size: number;
  signature: DownloadSignature;
};

export type DownloadRelease = {
  version: string;
  publishedAt: string;
  channel: DownloadChannel;
  notesUrl?: string;
  artifacts: Partial<Record<DownloadArtifactId, DownloadArtifact>>;
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readHttpsUrl(value: unknown, field: string): string {
  if (typeof value !== "string") {
    throw new Error(`${field} must be a string`);
  }

  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new Error(`${field} must be a valid URL`);
  }
  if (url.protocol !== "https:") {
    throw new Error(`${field} must use HTTPS`);
  }
  return url.toString();
}

function readSignature(value: unknown, field: string): DownloadSignature {
  if (value === "signed" || value === "unsigned") {
    return value;
  }
  throw new Error(`${field} must be signed or unsigned`);
}

export function parseArtifact(value: unknown, field: string): DownloadArtifact {
  if (!isRecord(value)) {
    throw new Error(`${field} must be an object`);
  }
  if (typeof value.sha256 !== "string" || !/^[a-f0-9]{64}$/i.test(value.sha256)) {
    throw new Error(`${field}.sha256 must be a 64-character hexadecimal digest`);
  }
  if (!Number.isSafeInteger(value.size) || (value.size as number) <= 0) {
    throw new Error(`${field}.size must be a positive integer byte count`);
  }

  return {
    url: readHttpsUrl(value.url, `${field}.url`),
    sha256: value.sha256.toLowerCase(),
    size: value.size as number,
    signature: readSignature(value.signature, `${field}.signature`),
  };
}

export function parseDownloadRelease(value: unknown): DownloadRelease {
  if (!isRecord(value)) {
    throw new Error("download release must be an object");
  }
  if (typeof value.version !== "string" || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(value.version)) {
    throw new Error("download release version must be SemVer without a leading v");
  }
  if (typeof value.publishedAt !== "string" || Number.isNaN(Date.parse(value.publishedAt))) {
    throw new Error("download release publishedAt must be an RFC 3339 date or timestamp");
  }
  if (value.channel !== "preview" && value.channel !== "stable") {
    throw new Error("download release channel must be preview or stable");
  }
  if (!isRecord(value.artifacts)) {
    throw new Error("download release artifacts must be an object");
  }
  const artifactValues = value.artifacts;
  const unknownIds = Object.keys(artifactValues).filter(
    (id) => !(DOWNLOAD_ARTIFACT_IDS as readonly string[]).includes(id),
  );
  if (unknownIds.length > 0) {
    throw new Error(`download release contains unknown artifact ${unknownIds[0]}`);
  }

  const artifacts = Object.fromEntries(
    DOWNLOAD_ARTIFACT_IDS
      .filter((id) => artifactValues[id] !== undefined)
      .map((id) => [id, parseArtifact(artifactValues[id], `artifacts.${id}`)]),
  ) as Partial<Record<DownloadArtifactId, DownloadArtifact>>;
  if (Object.keys(artifacts).length === 0) {
    throw new Error("download release must contain at least one artifact");
  }
  if (value.channel === "stable") {
    for (const id of REQUIRED_STABLE_ARTIFACT_IDS) {
      if (!artifacts[id]) {
        throw new Error(`stable download release requires artifacts.${id}`);
      }
    }
  }

  const release: DownloadRelease = {
    version: value.version,
    publishedAt: value.publishedAt,
    channel: value.channel,
    artifacts,
  };
  if (value.notesUrl !== undefined) {
    release.notesUrl = readHttpsUrl(value.notesUrl, "notesUrl");
  }
  return release;
}

/**
 * The normal development build intentionally has no public release. The
 * release script validates a manifest and injects this public JSON only for a
 * release build, so an incomplete release can never produce live links.
 */
export function loadDownloadRelease(): DownloadRelease | null {
  const raw = process.env.MUXDOCK_DOWNLOAD_RELEASE_JSON?.trim();
  if (!raw) {
    return null;
  }

  try {
    return parseDownloadRelease(JSON.parse(raw));
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`invalid MUXDOCK_DOWNLOAD_RELEASE_JSON: ${detail}`);
  }
}
