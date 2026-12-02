#!/usr/bin/env node

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
} from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const ARTIFACT_IDS = [
  "windows-x86_64",
  "windows-x86_64-portable",
  "macos-aarch64",
  "macos-x86_64",
];
const REQUIRED_STABLE_ARTIFACT_IDS = [
  "windows-x86_64",
  "macos-aarch64",
  "macos-x86_64",
];
const UPDATE_PLATFORM_FORMATS = {
  "windows-x86_64": "wix",
  "macos-x86_64": "app",
  "macos-aarch64": "app",
};
const HOST_TARGETS = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];
const HOST_ARCHIVE_MAX_BYTES = 256 * 1024 * 1024;
const HOST_VERSION_PATTERN = /^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)-host\.[1-9]\d*$/;
const scriptPath = fileURLToPath(import.meta.url);
const websiteRoot = path.resolve(path.dirname(scriptPath), "..");

function isRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function httpsUrl(value, field) {
  if (typeof value !== "string") {
    throw new Error(`${field} must be a string`);
  }
  let parsed;
  try {
    parsed = new URL(value);
  } catch {
    throw new Error(`${field} must be a valid URL`);
  }
  if (parsed.protocol !== "https:") {
    throw new Error(`${field} must use HTTPS`);
  }
  if (parsed.username || parsed.password) {
    throw new Error(`${field} must not contain credentials`);
  }
  return parsed.toString();
}

function hostVersion(value) {
  if (typeof value !== "string" || value.length > 64 || !HOST_VERSION_PATTERN.test(value)) {
    throw new Error("Host version must use vX.Y.Z-host.N with N >= 1");
  }
  return value;
}

function hostArchiveName(version, target) {
  return `muxdock-host-${version}-${target}.tar.gz`;
}

export function validateHostManifest(value) {
  if (!isRecord(value)
    || Object.keys(value).length !== 3
    || Object.keys(value).some((key) => !["schema", "version", "artifacts"].includes(key))
    || value.schema !== 1) {
    throw new Error("Host manifest requires exactly schema: 1, version, and artifacts");
  }
  const version = hostVersion(value.version);
  if (!isRecord(value.artifacts)
    || Object.keys(value.artifacts).length !== HOST_TARGETS.length
    || Object.keys(value.artifacts).some((target) => !HOST_TARGETS.includes(target))) {
    throw new Error("Host manifest requires exactly both supported Linux musl targets");
  }
  const artifacts = {};
  for (const target of HOST_TARGETS) {
    const artifact = value.artifacts[target];
    if (!isRecord(artifact)
      || Object.keys(artifact).length !== 3
      || Object.keys(artifact).some((key) => !["file", "sha256", "size"].includes(key))
      || artifact.file !== hostArchiveName(version, target)) {
      throw new Error(`Host artifacts.${target} requires its exact archive basename, sha256, and size`);
    }
    if (typeof artifact.sha256 !== "string" || !/^[a-f0-9]{64}$/.test(artifact.sha256)) {
      throw new Error(`Host artifacts.${target}.sha256 must be 64 lowercase hexadecimal characters`);
    }
    if (!Number.isSafeInteger(artifact.size) || artifact.size <= 0 || artifact.size > HOST_ARCHIVE_MAX_BYTES) {
      throw new Error(`Host artifacts.${target}.size must be a positive integer byte count no larger than 256 MiB`);
    }
    artifacts[target] = { file: artifact.file, sha256: artifact.sha256, size: artifact.size };
  }
  return { schema: 1, version, artifacts };
}

function readHostManifest(manifestPath) {
  const manifestStat = statSync(manifestPath, { throwIfNoEntry: false });
  if (!manifestStat?.isFile() || manifestStat.size > 64 * 1024) {
    throw new Error("Host manifest must be a file no larger than 64 KiB");
  }
  const raw = readFileSync(manifestPath);
  const text = raw.toString("utf8");
  if (!Buffer.from(text, "utf8").equals(raw)) {
    throw new Error("Host manifest must be valid UTF-8");
  }
  const value = JSON.parse(text);
  // Match the bootstrap's duplicate-key rejection instead of silently keeping
  // JSON.parse's final value and publishing a manifest the installer rejects.
  const tokens = text.match(/"(?:\\[\s\S]|[^"\\])*"|[{}[\]:,]|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/g) ?? [];
  const objects = [];
  for (let index = 0; index < tokens.length; index += 1) {
    const token = tokens[index];
    if (token === "{") objects.push(new Set());
    else if (token === "[") objects.push(null);
    else if (token === "}" || token === "]") objects.pop();
    else if (token.startsWith('"') && tokens[index + 1] === ":") {
      const keys = objects.at(-1);
      const key = JSON.parse(token);
      if (keys?.has(key)) throw new Error("Host manifest contains a duplicate field");
      if (["schema", "size"].includes(key) && !/^(?:0|[1-9]\d*)$/.test(tokens[index + 2])) {
        throw new Error("Host schema and size must use JSON integer literals");
      }
      keys?.add(key);
    }
  }
  const release = validateHostManifest(value);
  return { raw, release };
}

export function stageHostArtifacts(outDir, manifestPath, baseUrl) {
  const hostedBase = httpsUrl(baseUrl, "Host release base URL");
  const { raw, release } = readHostManifest(manifestPath);
  const sourceRoot = path.dirname(manifestPath);
  const expectedSums = Object.values(release.artifacts)
    .sort((left, right) => left.file.localeCompare(right.file))
    .map((artifact) => `${artifact.sha256}  ${artifact.file}\n`).join("");
  const sumsPath = path.join(sourceRoot, "SHA256SUMS");
  if (readFileSync(sumsPath, "utf8") !== expectedSums) {
    throw new Error("Host SHA256SUMS must exactly match the two archive hashes and basenames");
  }
  const manifestSha256 = createHash("sha256").update(raw).digest("hex");
  const inputs = [
    ...Object.values(release.artifacts).map((artifact) => ({ ...artifact, source: path.join(sourceRoot, artifact.file) })),
    { file: "manifest.json", source: manifestPath, size: raw.length, sha256: manifestSha256 },
    { file: "SHA256SUMS", source: sumsPath, size: Buffer.byteLength(expectedSums), sha256: hashFile(sumsPath) },
  ];
  // Verify every input before staging any of them. A mismatched package must
  // never produce a candidate preview channel manifest.
  for (const input of inputs) {
    const actual = statSync(input.source, { throwIfNoEntry: false });
    if (!actual?.isFile() || actual.size !== input.size || hashFile(input.source) !== input.sha256) {
      throw new Error(`Host artifact ${input.file} does not match its size and SHA-256`);
    }
  }
  const persistentArtifacts = inputs.map((input) => {
    const relativePath = `releases/${release.version}/${input.file}`;
    const destination = path.join(outDir, "host", ...relativePath.split("/"));
    mkdirSync(path.dirname(destination), { recursive: true });
    copyFileSync(input.source, destination);
    return { relativePath, sha256: input.sha256, size: input.size };
  });
  const channelPath = path.join(outDir, "host", "channels", "preview", "latest.json");
  mkdirSync(path.dirname(channelPath), { recursive: true });
  copyFileSync(manifestPath, channelPath);
  return {
    release,
    persistentArtifacts,
    publicArtifacts: persistentArtifacts.map((artifact) => ({
      url: pageUrl(hostedBase, `/host/${artifact.relativePath}`), sha256: artifact.sha256, size: artifact.size,
    })),
    channel: { version: release.version, sha256: manifestSha256, size: raw.length },
  };
}

export function validateDownloadManifest(value) {
  if (!isRecord(value)) {
    throw new Error("download manifest must be an object");
  }
  if (typeof value.version !== "string" || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(value.version)) {
    throw new Error("version must be SemVer without a leading v");
  }
  if (typeof value.publishedAt !== "string" || Number.isNaN(Date.parse(value.publishedAt))) {
    throw new Error("publishedAt must be an RFC 3339 date or timestamp");
  }
  if (value.channel !== "preview" && value.channel !== "stable") {
    throw new Error("channel must be preview or stable");
  }
  if (!isRecord(value.artifacts)) {
    throw new Error("artifacts must be an object");
  }

  const artifacts = {};
  const unknownIds = Object.keys(value.artifacts).filter((id) => !ARTIFACT_IDS.includes(id));
  if (unknownIds.length > 0) {
    throw new Error(`unknown artifact ${unknownIds[0]}`);
  }
  for (const id of ARTIFACT_IDS.filter((candidate) => value.artifacts[candidate] !== undefined)) {
    const artifact = value.artifacts[id];
    if (!isRecord(artifact)) {
      throw new Error(`artifacts.${id} must be an object`);
    }
    if (typeof artifact.sha256 !== "string" || !/^[a-f0-9]{64}$/i.test(artifact.sha256)) {
      throw new Error(`artifacts.${id}.sha256 must be a 64-character hexadecimal digest`);
    }
    if (!Number.isSafeInteger(artifact.size) || artifact.size <= 0) {
      throw new Error(`artifacts.${id}.size must be a positive integer byte count`);
    }
    if (artifact.signature !== "signed" && artifact.signature !== "unsigned") {
      throw new Error(`artifacts.${id}.signature must be signed or unsigned`);
    }
    artifacts[id] = {
      url: httpsUrl(artifact.url, `artifacts.${id}.url`),
      sha256: artifact.sha256.toLowerCase(),
      size: artifact.size,
      signature: artifact.signature,
    };
    if (artifact.sourcePath !== undefined) {
      if (typeof artifact.sourcePath !== "string" || artifact.sourcePath.trim() === "" || artifact.sourcePath.includes("\0")) {
        throw new Error(`artifacts.${id}.sourcePath must be a non-empty local path`);
      }
      artifacts[id].sourcePath = artifact.sourcePath;
    }
  }
  if (Object.keys(artifacts).length === 0) {
    throw new Error("download manifest must contain at least one artifact");
  }
  if (value.channel === "stable") {
    for (const id of REQUIRED_STABLE_ARTIFACT_IDS) {
      if (!artifacts[id]) {
        throw new Error(`stable download manifest requires artifacts.${id}`);
      }
    }
  }

  const result = {
    version: value.version,
    publishedAt: value.publishedAt,
    channel: value.channel,
    artifacts,
  };
  if (value.notesUrl !== undefined) {
    result.notesUrl = httpsUrl(value.notesUrl, "notesUrl");
  }
  return result;
}

export function validateUpdateManifest(value, { baseUrl = null, expectedVersion = null } = {}) {
  if (!isRecord(value)) {
    throw new Error("update manifest must be an object");
  }
  const unknownFields = Object.keys(value)
    .filter((field) => !["version", "notes", "pub_date", "platforms"].includes(field));
  if (unknownFields.length > 0) {
    throw new Error(`unknown update manifest field ${unknownFields[0]}`);
  }
  if (typeof value.version !== "string" || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(value.version)) {
    throw new Error("update manifest version must be SemVer without a leading v");
  }
  if (expectedVersion !== null && value.version !== expectedVersion) {
    throw new Error(`update manifest version ${value.version} does not match download version ${expectedVersion}`);
  }
  if (value.notes !== undefined && typeof value.notes !== "string") {
    throw new Error("update manifest notes must be a string");
  }
  if (value.pub_date !== undefined
    && (typeof value.pub_date !== "string" || Number.isNaN(Date.parse(value.pub_date)))) {
    throw new Error("update manifest pub_date must be an RFC 3339 date or timestamp");
  }
  if (!isRecord(value.platforms)) {
    throw new Error("update manifest platforms must be an object");
  }

  const unknownPlatforms = Object.keys(value.platforms)
    .filter((id) => UPDATE_PLATFORM_FORMATS[id] === undefined);
  if (unknownPlatforms.length > 0) {
    throw new Error(`unknown update platform ${unknownPlatforms[0]}`);
  }

  const platforms = {};
  for (const [id, expectedFormat] of Object.entries(UPDATE_PLATFORM_FORMATS)) {
    const platform = value.platforms[id];
    if (!isRecord(platform)) {
      throw new Error(`update manifest requires platforms.${id}`);
    }
    const unknownPlatformFields = Object.keys(platform)
      .filter((field) => !["url", "signature", "format"].includes(field));
    if (unknownPlatformFields.length > 0) {
      throw new Error(`unknown platforms.${id} field ${unknownPlatformFields[0]}`);
    }
    if (platform.format !== expectedFormat) {
      throw new Error(`platforms.${id}.format must be ${expectedFormat}`);
    }
    if (typeof platform.signature !== "string" || platform.signature.trim() === "") {
      throw new Error(`platforms.${id}.signature must be non-empty`);
    }
    const url = httpsUrl(platform.url, `platforms.${id}.url`);
    if (baseUrl !== null) {
      const publicPath = artifactPublicPath({ url }, baseUrl);
      const expectedPrefix = `releases/v${value.version}/`;
      if (!publicPath.startsWith(expectedPrefix)) {
        throw new Error(`platforms.${id}.url must be below /${expectedPrefix}`);
      }
    }
    platforms[id] = {
      url,
      signature: platform.signature.trim(),
      format: expectedFormat,
    };
  }

  return {
    version: value.version,
    ...(value.notes !== undefined ? { notes: value.notes } : {}),
    ...(value.pub_date !== undefined ? { pub_date: value.pub_date } : {}),
    platforms,
  };
}

const BETA_MAX_HIGHLIGHTS = 12;
const BETA_MAX_HIGHLIGHT_LENGTH = 300;

function betaHighlights(value, field) {
  if (!Array.isArray(value) || value.length === 0 || value.length > BETA_MAX_HIGHLIGHTS) {
    throw new Error(`${field} must list 1 to ${BETA_MAX_HIGHLIGHTS} changes`);
  }
  return value.map((item, index) => {
    if (typeof item !== "string" || !item.trim() || item.length > BETA_MAX_HIGHLIGHT_LENGTH) {
      throw new Error(`${field}[${index}] must be non-empty text of at most ${BETA_MAX_HIGHLIGHT_LENGTH} characters`);
    }
    return item.trim();
  });
}

/**
 * A beta build for the /beta/ page: a commit from main between releases. It
 * never enters an updater channel, and its files live below
 * /releases/beta/<commit>/, apart from the immutable release directories.
 */
export function validateBetaManifest(value) {
  if (!isRecord(value)) {
    throw new Error("beta manifest must be an object");
  }
  const allowed = ["version", "commit", "publishedAt", "highlights", "artifacts"];
  const unknown = Object.keys(value).filter((key) => !allowed.includes(key));
  if (unknown.length > 0) {
    throw new Error(`beta manifest has unknown field ${unknown[0]}`);
  }
  if (typeof value.version !== "string" || !/^\d+\.\d+\.\d+$/.test(value.version)) {
    throw new Error("beta version must be the base release version, such as 0.1.33");
  }
  if (typeof value.commit !== "string" || !/^[0-9a-f]{7,12}$/.test(value.commit)) {
    throw new Error("beta commit must be 7 to 12 lowercase hexadecimal characters");
  }
  if (typeof value.publishedAt !== "string" || Number.isNaN(Date.parse(value.publishedAt))) {
    throw new Error("beta publishedAt must be an RFC 3339 date or timestamp");
  }
  if (!isRecord(value.highlights)) {
    throw new Error("beta highlights must hold en and zh lists");
  }
  const stand = validateDownloadManifest({
    version: value.version,
    publishedAt: value.publishedAt,
    channel: "preview",
    artifacts: value.artifacts,
  });
  for (const [id, artifact] of Object.entries(stand.artifacts)) {
    if (!new URL(artifact.url).pathname.startsWith(`/releases/beta/${value.commit}/`)) {
      throw new Error(`beta artifacts.${id}.url must be below /releases/beta/${value.commit}/`);
    }
  }
  return {
    version: value.version,
    commit: value.commit,
    publishedAt: value.publishedAt,
    highlights: {
      en: betaHighlights(value.highlights.en, "highlights.en"),
      zh: betaHighlights(value.highlights.zh, "highlights.zh"),
    },
    artifacts: stand.artifacts,
  };
}

function publicBetaRelease(beta) {
  return {
    version: beta.version,
    commit: beta.commit,
    publishedAt: beta.publishedAt,
    highlights: beta.highlights,
    artifacts: publicDownloadRelease({ ...beta, channel: "preview" }).artifacts,
  };
}

function publicDownloadRelease(release) {
  return {
    version: release.version,
    publishedAt: release.publishedAt,
    channel: release.channel,
    ...(release.notesUrl ? { notesUrl: release.notesUrl } : {}),
    artifacts: Object.fromEntries(Object.entries(release.artifacts).map(([id, artifact]) => [id, {
      url: artifact.url,
      sha256: artifact.sha256,
      size: artifact.size,
      signature: artifact.signature,
    }])),
  };
}

export function validateRemoteRoot(value) {
  if (
    typeof value !== "string"
    || !/^\/[A-Za-z0-9._/-]+$/.test(value)
    || value.includes("//")
    || value.split("/").includes("..")
    || value.endsWith("/")
  ) {
    throw new Error("remote root must be a simple absolute POSIX path without '..' or a trailing slash");
  }
  const segments = value.split("/").filter(Boolean);
  if (segments.length < 3) {
    throw new Error("remote root is too broad; use a dedicated website directory");
  }
  return value;
}

export function validateSshHost(value) {
  if (typeof value !== "string" || !/^(?:[A-Za-z0-9._-]+@)?[A-Za-z0-9._-]+$/.test(value)) {
    throw new Error("SSH host must be a host or user@host name; use ~/.ssh/config for ports and keys");
  }
  return value;
}

function nextValue(argv, index, flag) {
  const value = argv[index + 1];
  if (!value || value.startsWith("--")) {
    throw new Error(`${flag} requires a value`);
  }
  return value;
}

export function parseArgs(argv, env = process.env) {
  const options = {
    publish: false,
    help: false,
    downloadManifest: null,
    updateManifest: null,
    hostManifest: null,
    betaManifest: null,
    promoteChannel: false,
    host: env.MUXDOCK_WWW_HOST || null,
    remoteRoot: env.MUXDOCK_WWW_ROOT || "/opt/muxdock/website",
    baseUrl: env.NEXT_PUBLIC_SITE_URL || "https://www.muxdock.com",
    healthUrl: env.MUXDOCK_LIVE_SHARE_HEALTH_URL || "https://share.muxdock.com/healthz",
    processNames: (env.MUXDOCK_WWW_PROCESS_NAMES || "caddy,muxdock-broker").split(",").filter(Boolean),
    remoteSudo: false,
    skipLiveShareCheck: false,
    skipProcessCheck: false,
  };

  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    switch (arg) {
      case "--download-manifest":
        options.downloadManifest = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--update-manifest":
        options.updateManifest = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--beta-manifest":
        options.betaManifest = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--host-manifest":
        options.hostManifest = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--promote-channel":
        options.promoteChannel = true;
        break;
      case "--publish":
        options.publish = true;
        break;
      case "--host":
        options.host = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--remote-root":
        options.remoteRoot = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--remote-sudo":
        options.remoteSudo = true;
        break;
      case "--base-url":
        options.baseUrl = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--health-url":
        options.healthUrl = nextValue(argv, index, arg);
        index += 1;
        break;
      case "--processes":
        options.processNames = nextValue(argv, index, arg).split(",").filter(Boolean);
        index += 1;
        break;
      case "--skip-live-share-check":
        options.skipLiveShareCheck = true;
        break;
      case "--skip-process-check":
        options.skipProcessCheck = true;
        break;
      case "--help":
      case "-h":
        options.help = true;
        break;
      default:
        throw new Error(`unknown argument: ${arg}`);
    }
  }

  if (options.help) {
    return options;
  }
  options.remoteRoot = validateRemoteRoot(options.remoteRoot);
  options.baseUrl = httpsUrl(options.baseUrl, "base URL").replace(/\/$/, "");
  options.healthUrl = httpsUrl(options.healthUrl, "health URL");
  if (options.processNames.length === 0 || options.processNames.some((name) => !/^[A-Za-z0-9._-]+$/.test(name))) {
    throw new Error("process names must be a non-empty comma-separated list of simple executable names");
  }
  if (options.remoteSudo && !options.publish) {
    throw new Error("--remote-sudo requires --publish");
  }
  if (options.promoteChannel && (!options.publish || !options.updateManifest)) {
    throw new Error("--promote-channel requires --publish and --update-manifest");
  }
  if (options.promoteChannel && options.downloadManifest) {
    throw new Error("--promote-channel is a channel-only operation; omit --download-manifest");
  }
  if (options.promoteChannel && options.hostManifest) {
    throw new Error("--promote-channel is a desktop channel-only operation; omit --host-manifest");
  }
  if (options.promoteChannel && options.betaManifest) {
    throw new Error("--promote-channel is a desktop channel-only operation; omit --beta-manifest");
  }
  if (options.betaManifest && !options.downloadManifest) {
    // Without the stable manifest the rebuilt download page would say
    // downloads are pending and drop every current release link.
    throw new Error("--beta-manifest also requires --download-manifest so the stable downloads stay listed");
  }
  if (options.updateManifest && !options.promoteChannel && !options.downloadManifest) {
    throw new Error("staging an update manifest also requires --download-manifest");
  }
  if (options.publish) {
    if (!options.host) {
      throw new Error("--publish requires --host or MUXDOCK_WWW_HOST");
    }
    if (env.NODE_TLS_REJECT_UNAUTHORIZED === "0") {
      throw new Error("publication refuses NODE_TLS_REJECT_UNAUTHORIZED=0; configure a trusted CA instead");
    }
    options.host = validateSshHost(options.host);
    if (new URL(options.baseUrl).hostname === "www.muxdock.com"
      && (options.skipLiveShareCheck || options.skipProcessCheck)) {
      throw new Error("production publication cannot skip Live Share health or process checks");
    }
  }
  return options;
}

function run(command, args, { cwd = websiteRoot, env = process.env, capture = false } = {}) {
  const result = spawnSync(command, args, {
    cwd,
    env,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: capture ? ["inherit", "pipe", "inherit"] : "inherit",
  });
  if (result.error) {
    throw new Error(`cannot run ${command}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(" ")} failed with exit ${result.status}`);
  }
  return capture ? result.stdout.trim() : "";
}

function walkFiles(directory, root = directory) {
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkFiles(absolute, root));
    } else if (entry.isFile()) {
      files.push({ absolute, relative: path.relative(root, absolute).replaceAll("\\", "/") });
    } else {
      throw new Error(`release output contains unsupported entry: ${absolute}`);
    }
  }
  return files;
}

export function hashDirectory(directory) {
  const hash = createHash("sha256");
  for (const file of walkFiles(directory)) {
    hash.update(file.relative);
    hash.update("\0");
    hash.update(readFileSync(file.absolute));
    hash.update("\0");
  }
  return hash.digest("hex");
}

function hashFile(file) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

function artifactPublicPath(artifact, baseUrl) {
  const url = new URL(artifact.url);
  if (url.origin !== new URL(`${baseUrl}/`).origin) {
    throw new Error(`${artifact.url} has a local source but is not hosted by ${baseUrl}`);
  }
  if (url.search || url.hash || !/^\/releases\/[A-Za-z0-9._/-]+$/.test(url.pathname)) {
    throw new Error(`${artifact.url} must use a simple path below /releases/`);
  }
  const segments = url.pathname.slice(1).split("/");
  if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) {
    throw new Error(`${artifact.url} contains an unsafe path segment`);
  }
  return segments.join("/");
}

export function stageLocalArtifacts(outDir, release, manifestDirectory, baseUrl) {
  const persistentArtifacts = [];
  for (const [id, artifact] of Object.entries(release.artifacts)) {
    if (!artifact.sourcePath) {
      continue;
    }
    const source = path.resolve(manifestDirectory, artifact.sourcePath);
    const sourceStat = statSync(source, { throwIfNoEntry: false });
    if (!sourceStat?.isFile()) {
      throw new Error(`artifacts.${id}.sourcePath is not a file: ${source}`);
    }
    if (sourceStat.size !== artifact.size) {
      throw new Error(`artifacts.${id}.sourcePath has ${sourceStat.size} bytes, expected ${artifact.size}`);
    }
    const sourceSha256 = hashFile(source);
    if (sourceSha256 !== artifact.sha256) {
      throw new Error(`artifacts.${id}.sourcePath SHA-256 ${sourceSha256} does not match the manifest`);
    }

    const publicPath = artifactPublicPath(artifact, baseUrl);
    const destination = path.join(outDir, ...publicPath.split("/"));
    mkdirSync(path.dirname(destination), { recursive: true });
    copyFileSync(source, destination);
    persistentArtifacts.push({
      relativePath: publicPath.slice("releases/".length),
      sha256: artifact.sha256,
    });
  }
  return persistentArtifacts;
}

export function collectUpdateArtifacts(update, manifestDirectory, baseUrl, outDir = null) {
  const persistentArtifacts = [];
  const publicArtifacts = [];
  const seenPaths = new Set();

  for (const [id, platform] of Object.entries(update.platforms)) {
    const publicPath = artifactPublicPath(platform, baseUrl);
    const relativePath = publicPath.slice("releases/".length);
    if (!relativePath.startsWith(`v${update.version}/`)) {
      throw new Error(`platforms.${id}.url does not match update version ${update.version}`);
    }
    if (seenPaths.has(relativePath) || seenPaths.has(`${relativePath}.sig`)) {
      throw new Error(`duplicate update artifact path: ${relativePath}`);
    }
    seenPaths.add(relativePath);
    seenPaths.add(`${relativePath}.sig`);

    const artifactName = path.posix.basename(relativePath);
    const source = path.resolve(manifestDirectory, artifactName);
    const signatureSource = `${source}.sig`;
    const sourceStat = statSync(source, { throwIfNoEntry: false });
    const signatureStat = statSync(signatureSource, { throwIfNoEntry: false });
    if (!sourceStat?.isFile()) {
      throw new Error(`update artifact for platforms.${id} is missing: ${source}`);
    }
    if (!signatureStat?.isFile()) {
      throw new Error(`update signature for platforms.${id} is missing: ${signatureSource}`);
    }
    const signature = readFileSync(signatureSource, "utf8").trim();
    if (signature !== platform.signature) {
      throw new Error(`update signature for platforms.${id} does not match the manifest`);
    }

    const files = [
      {
        source,
        relativePath,
        url: platform.url,
        size: sourceStat.size,
        sha256: hashFile(source),
      },
      {
        source: signatureSource,
        relativePath: `${relativePath}.sig`,
        url: `${platform.url}.sig`,
        size: signatureStat.size,
        sha256: hashFile(signatureSource),
      },
    ];
    for (const file of files) {
      if (outDir !== null) {
        const destination = path.join(outDir, "releases", ...file.relativePath.split("/"));
        mkdirSync(path.dirname(destination), { recursive: true });
        copyFileSync(file.source, destination);
      }
      persistentArtifacts.push({ relativePath: file.relativePath, sha256: file.sha256 });
      publicArtifacts.push({ url: file.url, size: file.size, sha256: file.sha256 });
    }
  }

  return { persistentArtifacts, publicArtifacts };
}

export function mergePersistentArtifacts(...groups) {
  const merged = new Map();
  for (const artifact of groups.flat()) {
    const previous = merged.get(artifact.relativePath);
    if (previous && previous.sha256 !== artifact.sha256) {
      throw new Error(`conflicting immutable artifact bytes for ${artifact.relativePath}`);
    }
    merged.set(artifact.relativePath, artifact);
  }
  return [...merged.values()];
}

function verifyBuildOutput(outDir, release) {
  const required = [
    "index.html",
    "zh/index.html",
    "download/index.html",
    "zh/download/index.html",
    "og.png",
    "install-host.sh",
  ];
  for (const relative of required) {
    const file = path.join(outDir, ...relative.split("/"));
    if (!statSync(file, { throwIfNoEntry: false })?.isFile()) {
      throw new Error(`static export is missing ${relative}`);
    }
  }

  const englishDownload = readFileSync(path.join(outDir, "download", "index.html"), "utf8");
  if (release) {
    if (!englishDownload.includes(`data-release-version="${release.version}"`)) {
      throw new Error("download page did not embed the supplied release version");
    }
    if (!englishDownload.includes(`data-release-channel="${release.channel}"`)) {
      throw new Error("download page did not embed the supplied release channel");
    }
    for (const [id, artifact] of Object.entries(release.artifacts)) {
      if (!englishDownload.includes(artifact.url)) {
        throw new Error(`download page did not embed artifacts.${id}.url`);
      }
    }
  } else if (!englishDownload.includes('data-release-state="pending"')) {
    throw new Error("download page did not fail closed without a release manifest");
  }
}

function verifyBetaOutput(outDir, beta) {
  const pages = ["beta/index.html", "zh/beta/index.html"].map((relative) => {
    const file = path.join(outDir, ...relative.split("/"));
    if (!statSync(file, { throwIfNoEntry: false })?.isFile()) {
      throw new Error(`static export is missing ${relative}`);
    }
    return readFileSync(file, "utf8");
  });
  const downloads = ["download/index.html", "zh/download/index.html"]
    .map((relative) => readFileSync(path.join(outDir, ...relative.split("/")), "utf8"));
  if (!beta) {
    if (pages.some((html) => !html.includes('data-beta-state="none"'))) {
      throw new Error("beta page did not say there is no beta without a beta manifest");
    }
    if (downloads.some((html) => /href="(?:\/zh)?\/beta\/"/.test(html))) {
      throw new Error("download page links to a beta that does not exist");
    }
    return;
  }
  for (const html of pages) {
    if (!html.includes(`data-beta-commit="${beta.commit}"`)) {
      throw new Error("beta page did not embed the supplied beta commit");
    }
    for (const [id, artifact] of Object.entries(beta.artifacts)) {
      if (!html.includes(artifact.url)) {
        throw new Error(`beta page did not embed artifacts.${id}.url`);
      }
    }
  }
  if (!downloads[0].includes('href="/beta/"') || !downloads[1].includes('href="/zh/beta/"')) {
    throw new Error("download pages did not link to the beta page");
  }
}

function shQuote(value) {
  return `'${value.replaceAll("'", `'"'"'`)}'`;
}

export function wrapRemoteScript(script, remoteSudo) {
  return remoteSudo ? `sudo -n sh -c ${shQuote(script)}` : script;
}

function validatePersistentHostArtifacts(artifacts, channel) {
  if (!Array.isArray(artifacts) || (channel === null && artifacts.length !== 0)) {
    throw new Error("persistent Host artifacts require a matching preview channel candidate");
  }
  if (channel === null) return;
  if (!isRecord(channel)) throw new Error("Host channel metadata is invalid");
  const version = hostVersion(channel.version);
  const expected = new Set([
    ...HOST_TARGETS.map((target) => `releases/${version}/${hostArchiveName(version, target)}`),
    `releases/${version}/manifest.json`, `releases/${version}/SHA256SUMS`,
  ]);
  if (artifacts.length !== expected.size) {
    throw new Error("persistent Host release requires two archives, manifest.json and SHA256SUMS");
  }
  for (const artifact of artifacts) {
    if (!isRecord(artifact) || !expected.delete(artifact.relativePath)
      || typeof artifact.sha256 !== "string" || !/^[a-f0-9]{64}$/.test(artifact.sha256)
      || !Number.isSafeInteger(artifact.size) || artifact.size <= 0) {
      throw new Error("persistent Host artifact metadata is invalid");
    }
  }
  const manifest = artifacts.find((artifact) => artifact.relativePath === `releases/${version}/manifest.json`);
  if (manifest.sha256 !== channel.sha256 || manifest.size !== channel.size) {
    throw new Error("Host preview candidate must exactly match the immutable manifest");
  }
}

export function buildRemoteActivationScript({
  remoteRoot,
  releaseId,
  remoteArchive,
  archiveSha256,
  persistentArtifacts = [],
  enableChannels = false,
  hostArtifacts = [],
  hostChannel = null,
}) {
  validateRemoteRoot(remoteRoot);
  if (!/^[a-f0-9]{12}$/.test(releaseId)) {
    throw new Error("release ID must be 12 lowercase hexadecimal characters");
  }
  if (!/^\/tmp\/[A-Za-z0-9._-]+$/.test(remoteArchive)) {
    throw new Error("remote archive must be a simple file directly under /tmp");
  }
  if (!/^[a-f0-9]{64}$/.test(archiveSha256)) {
    throw new Error("archive SHA-256 is invalid");
  }
  if (typeof enableChannels !== "boolean") {
    throw new Error("enableChannels must be a boolean");
  }
  validatePersistentHostArtifacts(hostArtifacts, hostChannel);
  const seenArtifactPaths = new Set();
  for (const artifact of persistentArtifacts) {
    if (!isRecord(artifact)
      || typeof artifact.relativePath !== "string"
      || !/^[A-Za-z0-9._/-]+$/.test(artifact.relativePath)
      || artifact.relativePath.split("/").some((segment) => segment === "" || segment === "." || segment === "..")
      || !/^[a-f0-9]{64}$/.test(artifact.sha256)) {
      throw new Error("persistent artifact metadata is invalid");
    }
    if (seenArtifactPaths.has(artifact.relativePath)) {
      throw new Error(`duplicate persistent artifact path: ${artifact.relativePath}`);
    }
    seenArtifactPaths.add(artifact.relativePath);
  }

  const artifactSteps = persistentArtifacts.flatMap((artifact) => {
    const parent = path.posix.dirname(artifact.relativePath);
    return [
      `source="$staging/releases/${artifact.relativePath}"`,
      `destination="$public_assets/${artifact.relativePath}"`,
      "test -f \"$source\"",
      `mkdir -p -- "$public_assets/${parent}"`,
      "chmod 0755 -- \"$public_assets\"",
      `chmod 0755 -- "$public_assets/${parent}"`,
      "if test -e \"$destination\"; then",
      "  test -f \"$destination\"",
      `  test "$(sha256sum "$destination" | cut -d ' ' -f 1)" = ${shQuote(artifact.sha256)}`,
      "  rm -f -- \"$source\"",
      "else",
      "  mv -- \"$source\" \"$destination\"",
      "fi",
      "chmod 0644 -- \"$destination\"",
      `test "$(sha256sum "$destination" | cut -d ' ' -f 1)" = ${shQuote(artifact.sha256)}`,
    ];
  });

  const hostArtifactSteps = hostArtifacts.flatMap((artifact) => {
    const parent = path.posix.dirname(artifact.relativePath);
    return [
      `source="$staging/host/${artifact.relativePath}"`,
      `destination="$public_host/${artifact.relativePath}"`,
      "test -f \"$source\"",
      `test "$(wc -c < "$source" | tr -d '[:space:]')" = ${shQuote(String(artifact.size))}`,
      `test "$(sha256sum "$source" | cut -d ' ' -f 1)" = ${shQuote(artifact.sha256)}`,
      `mkdir -p -- "$public_host/${parent}"`,
      `chmod 0755 -- "$public_host" "$public_host/releases" "$public_host/${parent}"`,
      "if test -e \"$destination\"; then",
      "  test -f \"$destination\"",
      `  test "$(wc -c < "$destination" | tr -d '[:space:]')" = ${shQuote(String(artifact.size))}`,
      `  test "$(sha256sum "$destination" | cut -d ' ' -f 1)" = ${shQuote(artifact.sha256)}`,
      "  rm -f -- \"$source\"",
      "else",
      "  mv -- \"$source\" \"$destination\"",
      "fi",
      "chmod 0644 -- \"$destination\"",
      `test "$(sha256sum "$destination" | cut -d ' ' -f 1)" = ${shQuote(artifact.sha256)}`,
    ];
  });

  return [
    "set -eu",
    `root=${shQuote(remoteRoot)}`,
    `release="$root/releases/${releaseId}"`,
    `staging="$root/releases/.${releaseId}.tmp.$$"`,
    `next="$root/.current.next.${releaseId}.$$"`,
    "public_assets=\"$root/public-releases\"",
    "public_channels=\"$root/public-channels\"",
    "public_host=\"$root/public-host\"",
    "host_channel_next=",
    `archive=${shQuote(remoteArchive)}`,
    "cleanup() {",
    "  rm -rf -- \"$staging\"",
    "  rm -f -- \"$next\" \"$archive\"",
    "  if test -n \"$host_channel_next\"; then rm -f -- \"$host_channel_next\"; fi",
    "}",
    "trap cleanup EXIT HUP INT TERM",
    "test -d \"$root/releases\"",
    "test ! -e \"$release\"",
    "actual_sha=\"$(sha256sum \"$archive\" | cut -d ' ' -f 1)\"",
    `test "$actual_sha" = ${shQuote(archiveSha256)}`,
    "mkdir -- \"$staging\"",
    "tar -xzf \"$archive\" -C \"$staging\"",
    "find \"$staging\" -type d -exec chmod 0755 {} +",
    "find \"$staging\" -type f -exec chmod 0644 {} +",
    "test -f \"$staging/index.html\"",
    "test -f \"$staging/zh/index.html\"",
    "test -f \"$staging/download/index.html\"",
    "test -f \"$staging/zh/download/index.html\"",
    ...(hostChannel ? ["test -f \"$staging/install-host.sh\""] : []),
    ...(persistentArtifacts.length > 0 ? ["mkdir -p -- \"$public_assets\"", ...artifactSteps] : []),
    "if test -d \"$public_assets\"; then",
    "  rm -rf -- \"$staging/releases\"",
    "  ln -s -- \"$public_assets\" \"$staging/releases\"",
    "fi",
    ...(enableChannels ? ["mkdir -p -- \"$public_channels\""] : []),
    "if test -d \"$public_channels\"; then",
    "  chmod 0755 -- \"$public_channels\"",
    "  rm -rf -- \"$staging/channels\"",
    "  ln -s -- \"$public_channels\" \"$staging/channels\"",
    "fi",
    ...hostArtifactSteps,
    ...(hostChannel ? [
      "mkdir -p -- \"$public_host/channels/preview\"",
      "chmod 0755 -- \"$public_host/channels\" \"$public_host/channels/preview\"",
      `host_channel_next="$public_host/channels/preview/.latest.json.next.${releaseId}.$$"`,
      "cp -- \"$staging/host/channels/preview/latest.json\" \"$host_channel_next\"",
      "chmod 0644 -- \"$host_channel_next\"",
      `test "$(wc -c < "$host_channel_next" | tr -d '[:space:]')" = ${shQuote(String(hostChannel.size))}`,
      `test "$(sha256sum "$host_channel_next" | cut -d ' ' -f 1)" = ${shQuote(hostChannel.sha256)}`,
    ] : []),
    "if test -d \"$public_host\"; then",
    "  rm -rf -- \"$staging/host\"",
    "  ln -s -- \"$public_host\" \"$staging/host\"",
    "fi",
    "mv -- \"$staging\" \"$release\"",
    "ln -s -- \"$release\" \"$next\"",
    ...(hostChannel ? [
      // The manifest becomes visible only after every immutable byte is checked.
      // Moving on its destination filesystem prevents partially served JSON.
      "mv -f -- \"$host_channel_next\" \"$public_host/channels/preview/latest.json\"",
      `test "$(sha256sum "$public_host/channels/preview/latest.json" | cut -d ' ' -f 1)" = ${shQuote(hostChannel.sha256)}`,
    ] : []),
    "mv -Tf -- \"$next\" \"$root/current\"",
    "test \"$(readlink -f \"$root/current\")\" = \"$release\"",
    "printf '%s\\n' \"$release\"",
  ].join("\n");
}

export function buildRemoteChannelPromotionScript({
  remoteRoot,
  channel,
  remoteCandidate,
  candidateSha256,
}) {
  validateRemoteRoot(remoteRoot);
  if (typeof channel !== "string" || !/^[A-Za-z0-9._-]+$/.test(channel)) {
    throw new Error("channel must be a simple name");
  }
  if (!/^\/tmp\/[A-Za-z0-9._-]+$/.test(remoteCandidate)) {
    throw new Error("remote channel candidate must be a simple file directly under /tmp");
  }
  if (!/^[a-f0-9]{64}$/.test(candidateSha256)) {
    throw new Error("channel candidate SHA-256 is invalid");
  }

  return [
    "set -eu",
    `root=${shQuote(remoteRoot)}`,
    `channel=${shQuote(channel)}`,
    `candidate=${shQuote(remoteCandidate)}`,
    "channels=\"$root/public-channels\"",
    "channel_dir=\"$channels/$channel\"",
    "next=\"$channel_dir/.latest.json.next.$$\"",
    "cleanup() {",
    "  rm -f -- \"$candidate\" \"$next\"",
    "}",
    "trap cleanup EXIT HUP INT TERM",
    "test -L \"$root/current/channels\"",
    "test \"$(readlink -f \"$root/current/channels\")\" = \"$channels\"",
    "test -d \"$channels\"",
    "actual_sha=\"$(sha256sum \"$candidate\" | cut -d ' ' -f 1)\"",
    `test "$actual_sha" = ${shQuote(candidateSha256)}`,
    "mkdir -p -- \"$channel_dir\"",
    "chmod 0755 -- \"$channels\" \"$channel_dir\"",
    "cp -- \"$candidate\" \"$next\"",
    "chmod 0644 -- \"$next\"",
    `test "$(sha256sum "$next" | cut -d ' ' -f 1)" = ${shQuote(candidateSha256)}`,
    "mv -f -- \"$next\" \"$channel_dir/latest.json\"",
    `test "$(sha256sum "$channel_dir/latest.json" | cut -d ' ' -f 1)" = ${shQuote(candidateSha256)}`,
    "printf '%s\\n' \"$channel_dir/latest.json\"",
  ].join("\n");
}

function remotePreflightScript(remoteRoot, releaseId) {
  return [
    "set -eu",
    `root=${shQuote(remoteRoot)}`,
    "test -d \"$root/releases\"",
    "test -L \"$root/current\"",
    `test ! -e "$root/releases/${releaseId}"`,
    "readlink -f \"$root/current\"",
  ].join("\n");
}

function remoteProcessScript(processNames) {
  const names = processNames.map(shQuote).join(" ");
  return [
    "set -eu",
    `for name in ${names}; do`,
    "  pid=\"$(pgrep -xo -- \"$name\" || true)\"",
    "  test -n \"$pid\"",
    "  printf '%s=%s\\n' \"$name\" \"$pid\"",
    "done",
  ].join("\n");
}

async function probe(url, expectedStatus) {
  const response = await fetch(url, {
    cache: "no-store",
    headers: { "user-agent": "MuxDock-website-release/1" },
    redirect: "follow",
    signal: AbortSignal.timeout(15_000),
  });
  await response.body?.cancel();
  if (response.status !== expectedStatus) {
    throw new Error(`${url} returned HTTP ${response.status}, expected ${expectedStatus}`);
  }
}

export async function verifyPublishedArtifact(artifact) {
  const response = await fetch(artifact.url, {
    cache: "no-store",
    headers: { "user-agent": "MuxDock-website-release/1" },
    redirect: "follow",
    signal: AbortSignal.timeout(5 * 60_000),
  });
  if (!response.ok || !response.body) {
    await response.body?.cancel();
    throw new Error(`${artifact.url} returned HTTP ${response.status}`);
  }

  const hash = createHash("sha256");
  let size = 0;
  for await (const chunk of response.body) {
    hash.update(chunk);
    size += chunk.byteLength;
  }
  const sha256 = hash.digest("hex");
  if (size !== artifact.size) {
    throw new Error(`${artifact.url} downloaded ${size} bytes, expected ${artifact.size}`);
  }
  if (sha256 !== artifact.sha256) {
    throw new Error(`${artifact.url} SHA-256 ${sha256} does not match the manifest`);
  }
}

async function probeAvailable(url) {
  let response = await fetch(url, {
    method: "HEAD",
    cache: "no-store",
    headers: { "user-agent": "MuxDock-website-release/1" },
    redirect: "follow",
    signal: AbortSignal.timeout(20_000),
  });
  if (response.status === 405 || response.status === 501) {
    await response.body?.cancel();
    response = await fetch(url, {
      cache: "no-store",
      headers: { "user-agent": "MuxDock-website-release/1" },
      redirect: "follow",
      signal: AbortSignal.timeout(20_000),
    });
  }
  await response.body?.cancel();
  if (response.status < 200 || response.status >= 400) {
    throw new Error(`${url} returned HTTP ${response.status}`);
  }
}

export async function probeExactFile(url, localFile, cacheBuster) {
  const publicUrl = new URL(url);
  publicUrl.searchParams.set("release", cacheBuster);
  const response = await fetch(publicUrl, {
    cache: "no-store",
    headers: { "user-agent": "MuxDock-website-release/1" },
    redirect: "follow",
    signal: AbortSignal.timeout(20_000),
  });
  if (response.status !== 200) {
    await response.body?.cancel();
    throw new Error(`${url} returned HTTP ${response.status}, expected 200`);
  }
  const actual = Buffer.from(await response.arrayBuffer());
  const expected = readFileSync(localFile);
  if (!actual.equals(expected)) {
    throw new Error(`${url} does not match the expected local file`);
  }
}

export async function probeExactPage(url, localFile, releaseId) {
  try {
    await probeExactFile(url, localFile, releaseId);
  } catch (error) {
    if (error instanceof Error && error.message.endsWith("does not match the expected local file")) {
      throw new Error(`${url} does not match the activated local release`);
    }
    throw error;
  }
}

function pageUrl(baseUrl, pathname) {
  return new URL(pathname, `${baseUrl}/`).toString();
}

function printHelp() {
  console.log(`MuxDock website release

Usage:
  npm run release
  npm run release -- --download-manifest deploy/downloads.json
  npm run release -- --download-manifest <file> --update-manifest <file> --publish --host user@host
  npm run release -- --update-manifest <file> --publish --promote-channel --host user@host
  npm run release -- --download-manifest <desktop.json> --host-manifest <host/manifest.json> --publish --host user@host

Options:
  --download-manifest <file>  Embed a verified public-download manifest.
  --update-manifest <file>    Stage signed updater files from its directory.
  --host-manifest <file>      Verify Linux Host packages and publish its preview channel.
  --beta-manifest <file>      Publish a beta build on /beta/ (needs --download-manifest).
  --promote-channel          Atomically publish stable/latest.json only.
  --publish                   Upload and atomically activate the archive.
  --host <user@host>          SSH target (or MUXDOCK_WWW_HOST).
  --remote-root <path>        Default: /opt/muxdock/website.
  --remote-sudo               Activate through non-interactive sudo.
  --base-url <https-url>      Default: https://www.muxdock.com.
  --health-url <https-url>    Default: https://share.muxdock.com/healthz.
  --processes <a,b>           Processes whose PIDs must remain unchanged.
  --skip-live-share-check     For a non-production target only.
  --skip-process-check        For a non-production target only.
  -h, --help                  Show this help.

Without --publish the script only builds, verifies, and writes an ignored
.deploy archive. Channel promotion is a separate explicit operation after
smoke acceptance. Neither operation reloads Caddy or restarts Live Share.`);
}

async function promoteUpdateChannel(options, update, manifestPath, manifestDirectory) {
  const channel = "stable";
  const { publicArtifacts } = collectUpdateArtifacts(
    update,
    manifestDirectory,
    options.baseUrl,
  );
  const candidateSha256 = hashFile(manifestPath);
  const cacheBuster = candidateSha256.slice(0, 12);
  const channelUrl = pageUrl(options.baseUrl, `/channels/${channel}/latest.json`);

  console.log(`[release] verifying immutable v${update.version} updater artifacts`);
  await probe(pageUrl(options.baseUrl, "/"), 200);
  await probe(pageUrl(options.baseUrl, "/zh/"), 200);
  for (const artifact of publicArtifacts) {
    await verifyPublishedArtifact(artifact);
  }
  if (!options.skipLiveShareCheck) {
    await probe(options.healthUrl, 204);
  }
  if (options.remoteSudo) {
    run("ssh", [options.host, "sudo -n true"]);
  }

  const processesBefore = options.skipProcessCheck
    ? null
    : run("ssh", [options.host, remoteProcessScript(options.processNames)], { capture: true });
  const remoteCandidate = `/tmp/muxdock-channel-${channel}-${cacheBuster}.json`;
  run("scp", [manifestPath, `${options.host}:${remoteCandidate}`]);
  const promotionScript = buildRemoteChannelPromotionScript({
    remoteRoot: options.remoteRoot,
    channel,
    remoteCandidate,
    candidateSha256,
  });
  const promotedPath = run("ssh", [
    options.host,
    wrapRemoteScript(promotionScript, options.remoteSudo),
  ], { capture: true });
  console.log(`[release] promoted ${promotedPath}`);

  await probeExactFile(channelUrl, manifestPath, cacheBuster);
  if (!options.skipLiveShareCheck) {
    await probe(options.healthUrl, 204);
  }
  if (!options.skipProcessCheck) {
    const processesAfter = run("ssh", [options.host, remoteProcessScript(options.processNames)], { capture: true });
    if (processesAfter !== processesBefore) {
      throw new Error(`process PID snapshot changed\nbefore:\n${processesBefore}\nafter:\n${processesAfter}`);
    }
  }
  console.log(`[release] ${channelUrl} exactly matches v${update.version}; Live Share processes were not restarted`);
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    printHelp();
    return;
  }

  let release = null;
  let downloadManifestDirectory = process.cwd();
  if (options.downloadManifest) {
    const manifestPath = path.resolve(process.cwd(), options.downloadManifest);
    downloadManifestDirectory = path.dirname(manifestPath);
    const raw = readFileSync(manifestPath, "utf8");
    try {
      release = validateDownloadManifest(JSON.parse(raw));
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(`invalid download manifest ${manifestPath}: ${detail}`);
    }
  }

  let update = null;
  let updateManifestPath = null;
  let updateManifestDirectory = process.cwd();
  if (options.updateManifest) {
    updateManifestPath = path.resolve(process.cwd(), options.updateManifest);
    updateManifestDirectory = path.dirname(updateManifestPath);
    const raw = readFileSync(updateManifestPath, "utf8");
    try {
      update = validateUpdateManifest(JSON.parse(raw), {
        baseUrl: options.baseUrl,
        expectedVersion: release?.version ?? null,
      });
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(`invalid update manifest ${updateManifestPath}: ${detail}`);
    }
  }
  if (update && release && release.channel !== "stable") {
    throw new Error("signed updater artifacts require a stable download manifest");
  }
  if (options.promoteChannel) {
    await promoteUpdateChannel(
      options,
      update,
      updateManifestPath,
      updateManifestDirectory,
    );
    return;
  }
  const hostManifestPath = options.hostManifest ? path.resolve(process.cwd(), options.hostManifest) : null;
  const hostRelease = hostManifestPath ? readHostManifest(hostManifestPath).release : null;
  const publicRelease = release ? publicDownloadRelease(release) : null;

  let beta = null;
  let betaManifestDirectory = process.cwd();
  if (options.betaManifest) {
    const manifestPath = path.resolve(process.cwd(), options.betaManifest);
    betaManifestDirectory = path.dirname(manifestPath);
    try {
      beta = validateBetaManifest(JSON.parse(readFileSync(manifestPath, "utf8")));
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(`invalid beta manifest ${manifestPath}: ${detail}`);
    }
  }
  const publicBeta = beta ? publicBetaRelease(beta) : null;

  const buildEnv = { ...process.env, NEXT_PUBLIC_SITE_URL: options.baseUrl };
  if (publicRelease) {
    buildEnv.MUXDOCK_DOWNLOAD_RELEASE_JSON = JSON.stringify(publicRelease);
  } else {
    delete buildEnv.MUXDOCK_DOWNLOAD_RELEASE_JSON;
  }
  if (publicBeta) {
    buildEnv.MUXDOCK_BETA_RELEASE_JSON = JSON.stringify(publicBeta);
  } else {
    delete buildEnv.MUXDOCK_BETA_RELEASE_JSON;
  }

  console.log(`[release] building ${release ? `${release.channel} download release v${release.version}` : "pre-release website"}`);
  run(process.execPath, [path.join(websiteRoot, "scripts", "prepare-host-installer.mjs")], { env: buildEnv });
  run(process.execPath, [path.join(websiteRoot, "node_modules", "next", "dist", "bin", "next"), "build"], { env: buildEnv });
  run(process.execPath, ["--test", "tests/rendered-html.test.mjs", "tests/release-script.test.mjs"], { env: buildEnv });
  run(process.execPath, [
    path.join(websiteRoot, "node_modules", "eslint", "bin", "eslint.js"),
    ".",
    "--ignore-pattern",
    "dist",
    "--ignore-pattern",
    ".next",
  ], { env: buildEnv });

  const outDir = path.join(websiteRoot, "out");
  const downloadArtifacts = release
    ? stageLocalArtifacts(outDir, release, downloadManifestDirectory, options.baseUrl)
    : [];
  const stagedUpdate = update
    ? collectUpdateArtifacts(update, updateManifestDirectory, options.baseUrl, outDir)
    : { persistentArtifacts: [], publicArtifacts: [] };
  const stagedHost = hostManifestPath
    ? stageHostArtifacts(outDir, hostManifestPath, options.baseUrl)
    : { persistentArtifacts: [], publicArtifacts: [], channel: null };
  const betaArtifacts = beta
    ? stageLocalArtifacts(outDir, beta, betaManifestDirectory, options.baseUrl)
    : [];
  const persistentArtifacts = mergePersistentArtifacts(
    downloadArtifacts,
    stagedUpdate.persistentArtifacts,
    betaArtifacts,
  );
  verifyBuildOutput(outDir, publicRelease);
  verifyBetaOutput(outDir, publicBeta);
  const contentHash = hashDirectory(outDir);
  const releaseId = contentHash.slice(0, 12);
  const label = `${release ? `v${release.version}-${release.channel}` : hostRelease?.version ?? "preview"}${beta ? `-beta-${beta.commit}` : ""}`;
  const deployDir = path.join(websiteRoot, ".deploy");
  const archiveName = `muxdock-www-${label}-${releaseId}.tar.gz`;
  const archivePath = path.join(deployDir, archiveName);
  mkdirSync(deployDir, { recursive: true });
  rmSync(archivePath, { force: true });
  run("tar", ["-czf", archivePath, "-C", outDir, "."]);
  if (!existsSync(archivePath)) {
    throw new Error("tar completed without creating the release archive");
  }
  const archiveSha256 = hashFile(archivePath);

  console.log(`[release] archive ${archivePath}`);
  console.log(`[release] content ${contentHash}`);
  console.log(`[release] archive SHA-256 ${archiveSha256}`);

  if (!options.publish) {
    console.log("[release] staged locally; pass --publish and --host to activate it");
    return;
  }

  console.log(`[release] preflighting ${options.host}`);
  await probe(pageUrl(options.baseUrl, "/"), 200);
  await probe(pageUrl(options.baseUrl, "/zh/"), 200);
  if (!options.skipLiveShareCheck) {
    await probe(options.healthUrl, 204);
  }
  if (release) {
    for (const artifact of Object.values(release.artifacts)) {
      if (!artifact.sourcePath) {
        await verifyPublishedArtifact(artifact);
      }
    }
    if (release.notesUrl) {
      await probeAvailable(release.notesUrl);
    }
  }
  if (beta) {
    for (const artifact of Object.values(beta.artifacts)) {
      if (!artifact.sourcePath) {
        await verifyPublishedArtifact(artifact);
      }
    }
  }

  if (options.remoteSudo) {
    run("ssh", [options.host, "sudo -n true"]);
  }

  const previousTarget = run("ssh", [
    options.host,
    remotePreflightScript(options.remoteRoot, releaseId),
  ], { capture: true });
  const processesBefore = options.skipProcessCheck
    ? null
    : run("ssh", [options.host, remoteProcessScript(options.processNames)], { capture: true });
  console.log(`[release] current target ${previousTarget}`);

  const remoteArchive = `/tmp/${archiveName}`;
  run("scp", [archivePath, `${options.host}:${remoteArchive}`]);
  const activationScript = buildRemoteActivationScript({
    remoteRoot: options.remoteRoot,
    releaseId,
    remoteArchive,
    archiveSha256,
    persistentArtifacts,
    enableChannels: update !== null,
    hostArtifacts: stagedHost.persistentArtifacts,
    hostChannel: stagedHost.channel,
  });
  const activatedTarget = run("ssh", [
    options.host,
    wrapRemoteScript(activationScript, options.remoteSudo),
  ], { capture: true });
  console.log(`[release] activated ${activatedTarget}`);

  await probeExactPage(pageUrl(options.baseUrl, "/"), path.join(outDir, "index.html"), releaseId);
  await probeExactPage(pageUrl(options.baseUrl, "/zh/"), path.join(outDir, "zh", "index.html"), releaseId);
  await probeExactPage(pageUrl(options.baseUrl, "/download/"), path.join(outDir, "download", "index.html"), releaseId);
  await probeExactPage(pageUrl(options.baseUrl, "/zh/download/"), path.join(outDir, "zh", "download", "index.html"), releaseId);
  await probeExactFile(pageUrl(options.baseUrl, "/install-host.sh"), path.join(outDir, "install-host.sh"), releaseId);
  await probeExactPage(pageUrl(options.baseUrl, "/beta/"), path.join(outDir, "beta", "index.html"), releaseId);
  await probeExactPage(pageUrl(options.baseUrl, "/zh/beta/"), path.join(outDir, "zh", "beta", "index.html"), releaseId);
  if (release) {
    for (const artifact of Object.values(release.artifacts)) {
      await verifyPublishedArtifact(artifact);
    }
  }
  if (beta) {
    for (const artifact of Object.values(beta.artifacts)) {
      await verifyPublishedArtifact(artifact);
    }
  }
  for (const artifact of stagedUpdate.publicArtifacts) {
    await verifyPublishedArtifact(artifact);
  }
  for (const artifact of stagedHost.publicArtifacts) {
    await verifyPublishedArtifact(artifact);
  }
  if (hostManifestPath) {
    await probeExactFile(pageUrl(options.baseUrl, "/host/channels/preview/latest.json"), hostManifestPath, releaseId);
  }
  if (!options.skipLiveShareCheck) {
    await probe(options.healthUrl, 204);
  }
  if (!options.skipProcessCheck) {
    const processesAfter = run("ssh", [options.host, remoteProcessScript(options.processNames)], { capture: true });
    if (processesAfter !== processesBefore) {
      throw new Error(`process PID snapshot changed\nbefore:\n${processesBefore}\nafter:\n${processesAfter}`);
    }
  }
  console.log("[release] public pages and immutable artifacts verified; Live Share processes were not restarted");
  if (update) {
    console.log("[release] stable/latest.json is still unchanged; run --promote-channel only after smoke acceptance");
  }
}

const isMain = process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url;
if (isMain) {
  main().catch((error) => {
    console.error(`[release] ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  });
}
