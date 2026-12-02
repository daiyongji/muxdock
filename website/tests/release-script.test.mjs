import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { once } from "node:events";
import test from "node:test";
import {
  buildRemoteChannelPromotionScript,
  buildRemoteActivationScript,
  collectUpdateArtifacts,
  mergePersistentArtifacts,
  parseArgs,
  probeExactPage,
  stageLocalArtifacts,
  stageHostArtifacts,
  validateBetaManifest,
  validateDownloadManifest,
  validateUpdateManifest,
  validateHostManifest,
  validateRemoteRoot,
  validateSshHost,
  verifyPublishedArtifact,
  wrapRemoteScript,
} from "../scripts/release.mjs";

const validManifest = {
  version: "0.1.0",
  publishedAt: "2026-08-25T00:00:00Z",
  channel: "stable",
  notesUrl: "https://www.muxdock.com/releases/v0.1.0/notes/",
  artifacts: {
    "windows-x86_64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-x64.msi",
      sha256: "a".repeat(64),
      size: 70 * 1024 * 1024,
      signature: "signed",
    },
    "macos-aarch64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-arm64.dmg",
      sha256: "b".repeat(64),
      size: 80 * 1024 * 1024,
      signature: "signed",
    },
    "macos-x86_64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-x64.dmg",
      sha256: "c".repeat(64),
      size: 84 * 1024 * 1024,
      signature: "signed",
    },
  },
};

const validUpdateManifest = {
  version: "0.1.0",
  notes: "Signed release fixture",
  pub_date: "2026-08-27T00:00:00Z",
  platforms: {
    "windows-x86_64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-0.1.0-windows-x86_64.msi",
      signature: "windows-updater-signature",
      format: "wix",
    },
    "macos-x86_64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-0.1.0-macos-x86_64.app.tar.gz",
      signature: "intel-updater-signature",
      format: "app",
    },
    "macos-aarch64": {
      url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-0.1.0-macos-aarch64.app.tar.gz",
      signature: "arm-updater-signature",
      format: "app",
    },
  },
};

const validHostManifest = {
  schema: 1,
  version: "v0.1.14-host.1",
  artifacts: {
    "x86_64-unknown-linux-musl": {
      file: "muxdock-host-v0.1.14-host.1-x86_64-unknown-linux-musl.tar.gz",
      sha256: "a".repeat(64), size: 10,
    },
    "aarch64-unknown-linux-musl": {
      file: "muxdock-host-v0.1.14-host.1-aarch64-unknown-linux-musl.tar.gz",
      sha256: "b".repeat(64), size: 20,
    },
  },
};

async function hostFixture(directory) {
  const manifest = structuredClone(validHostManifest);
  for (const [target, artifact] of Object.entries(manifest.artifacts)) {
    const bytes = Buffer.from(`Linux Host fixture for ${target}`);
    artifact.size = bytes.length;
    artifact.sha256 = createHash("sha256").update(bytes).digest("hex");
    await writeFile(path.join(directory, artifact.file), bytes);
  }
  const sums = Object.values(manifest.artifacts)
    .sort((left, right) => left.file.localeCompare(right.file))
    .map((artifact) => `${artifact.sha256}  ${artifact.file}\n`).join("");
  const raw = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`);
  const manifestPath = path.join(directory, "manifest.json");
  await writeFile(manifestPath, raw);
  await writeFile(path.join(directory, "SHA256SUMS"), sums);
  return { manifest, raw, manifestPath, sums };
}

function persistentHostFixture() {
  const version = validHostManifest.version;
  const artifacts = Object.values(validHostManifest.artifacts).map(({ file, sha256, size }) => ({
    relativePath: `releases/${version}/${file}`, sha256, size,
  }));
  artifacts.push({ relativePath: `releases/${version}/manifest.json`, sha256: "c".repeat(64), size: 111 });
  artifacts.push({ relativePath: `releases/${version}/SHA256SUMS`, sha256: "d".repeat(64), size: 222 });
  return { artifacts, channel: { version, sha256: "c".repeat(64), size: 111 } };
}

test("Host manifest accepts only the exact versioned two-target schema", () => {
  assert.deepEqual(validateHostManifest(validHostManifest), validHostManifest);
  const invalid = [
    (manifest) => { manifest.schema = 2; },
    (manifest) => { manifest.channel = "preview"; },
    (manifest) => { manifest.version = "v0.1.14-host.0"; },
    (manifest) => { manifest.version = "v00.1.14-host.1"; },
    (manifest) => { manifest.version = "v0.1.14-host.1/../../outside"; },
    (manifest) => { delete manifest.artifacts["aarch64-unknown-linux-musl"]; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-gnu"] = manifest.artifacts["x86_64-unknown-linux-musl"]; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].file = "../other.tar.gz"; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].file = validHostManifest.artifacts["aarch64-unknown-linux-musl"].file; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].sha256 = "A".repeat(64); },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].size = 0; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].size = Number.MAX_SAFE_INTEGER + 1; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].size = 256 * 1024 * 1024 + 1; },
    (manifest) => { manifest.artifacts["x86_64-unknown-linux-musl"].sourcePath = "outside.tar.gz"; },
  ];
  for (const mutate of invalid) {
    const manifest = structuredClone(validHostManifest);
    mutate(manifest);
    assert.throws(() => validateHostManifest(manifest), /Host/);
  }
});

test("Host staging verifies packages and preserves original manifest bytes", async () => {
  const temp = await mkdtemp(path.join(os.tmpdir(), "muxdock-host-stage-test-"));
  try {
    const fixture = await hostFixture(temp);
    const out = path.join(temp, "out");
    const staged = stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com");
    assert.equal(staged.persistentArtifacts.length, 4);
    assert.equal(staged.publicArtifacts.length, 4);
    assert.equal(staged.channel.version, fixture.manifest.version);
    assert.deepEqual(await readFile(path.join(out, "host", "channels", "preview", "latest.json")), fixture.raw);
    assert.deepEqual(await readFile(path.join(out, "host", "releases", fixture.manifest.version, "manifest.json")), fixture.raw);
    for (const artifact of staged.publicArtifacts) {
      assert.match(artifact.url, /^https:\/\/www\.muxdock\.com\/host\/releases\/v0\.1\.14-host\.1\//);
      const stagedPath = path.join(out, ...new URL(artifact.url).pathname.slice(1).split("/"));
      const bytes = await readFile(stagedPath);
      assert.equal(bytes.length, artifact.size);
      assert.equal(createHash("sha256").update(bytes).digest("hex"), artifact.sha256);
    }
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
});

test("Host size, hash and checksum mismatches cannot stage a latest pointer", async () => {
  const temp = await mkdtemp(path.join(os.tmpdir(), "muxdock-host-invalid-test-"));
  try {
    const fixture = await hostFixture(temp);
    const archive = fixture.manifest.artifacts["x86_64-unknown-linux-musl"];
    const out = path.join(temp, "out");
    const original = await readFile(path.join(temp, archive.file));
    await writeFile(path.join(temp, archive.file), Buffer.alloc(archive.size, 0));
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /size and SHA-256/);
    await assert.rejects(readFile(path.join(out, "host", "channels", "preview", "latest.json")), { code: "ENOENT" });
    await writeFile(path.join(temp, archive.file), original.subarray(1));
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /size and SHA-256/);
    await writeFile(path.join(temp, archive.file), original);
    await writeFile(path.join(temp, "SHA256SUMS"), `${fixture.sums}unexpected\n`);
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /SHA256SUMS/);
    await assert.rejects(readFile(path.join(out, "host", "channels", "preview", "latest.json")), { code: "ENOENT" });
    await writeFile(path.join(temp, "SHA256SUMS"), fixture.sums);
    await writeFile(fixture.manifestPath, fixture.raw.toString("utf8").replace('"schema": 1', '"schema": 2, "\\u0073chema": 1'));
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /duplicate field/);
    await writeFile(fixture.manifestPath, Buffer.concat([fixture.raw, Buffer.from([0xff])]));
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /valid UTF-8/);
    await writeFile(fixture.manifestPath, fixture.raw.toString("utf8").replace('"schema": 1', '"schema": 1.0'));
    assert.throws(() => stageHostArtifacts(out, fixture.manifestPath, "https://www.muxdock.com"), /JSON integer literals/);
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
});

test("Host publication is separate from desktop channel promotion", () => {
  const parsed = parseArgs(["--host-manifest", "host/manifest.json"], {});
  assert.equal(parsed.hostManifest, "host/manifest.json");
  assert.equal(parsed.downloadManifest, null);
  assert.equal(parsed.updateManifest, null);
  assert.equal(parsed.promoteChannel, false);
  assert.throws(() => parseArgs([
    "--host-manifest", "host/manifest.json", "--update-manifest", "latest.json",
    "--promote-channel", "--publish", "--host", "muxdock-prod",
  ], {}), /desktop channel-only/);
});

test("stable requires every platform and accepts each native signature state", () => {
  const manifest = validateDownloadManifest(validManifest);
  assert.equal(manifest.version, "0.1.0");
  assert.equal(manifest.artifacts["macos-aarch64"].size, 80 * 1024 * 1024);

  const incomplete = structuredClone(validManifest);
  delete incomplete.artifacts["macos-x86_64"];
  assert.throws(() => validateDownloadManifest(incomplete), /macos-x86_64/);

  const unsignedStable = structuredClone(validManifest);
  unsignedStable.artifacts["windows-x86_64"].signature = "unsigned";
  unsignedStable.artifacts["macos-aarch64"].signature = "unsigned";
  unsignedStable.artifacts["macos-x86_64"].signature = "unsigned";
  assert.equal(
    validateDownloadManifest(unsignedStable).artifacts["windows-x86_64"].signature,
    "unsigned",
  );

  const stableWithUnsignedPortable = structuredClone(validManifest);
  stableWithUnsignedPortable.artifacts["windows-x86_64-portable"] = {
    url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-portable.zip",
    sha256: "d".repeat(64),
    size: 74 * 1024 * 1024,
    signature: "unsigned",
  };
  assert.equal(
    validateDownloadManifest(stableWithUnsignedPortable)
      .artifacts["windows-x86_64-portable"].size,
    74 * 1024 * 1024,
  );

  const preview = validateDownloadManifest({
    version: "0.1.0",
    publishedAt: "2026-08-26T00:00:00Z",
    channel: "preview",
    artifacts: {
      "windows-x86_64": {
        url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-x64-unsigned.msi",
        sha256: "d".repeat(64),
        size: 42,
        signature: "unsigned",
      },
      "windows-x86_64-portable": {
        url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-portable.zip",
        sha256: "e".repeat(64),
        size: 84,
        signature: "unsigned",
      },
    },
  });
  assert.equal(preview.channel, "preview");
  assert.deepEqual(Object.keys(preview.artifacts), [
    "windows-x86_64",
    "windows-x86_64-portable",
  ]);

  const insecure = structuredClone(validManifest);
  insecure.artifacts["windows-x86_64"].url = "http://downloads.example/MuxDock.msi";
  assert.throws(() => validateDownloadManifest(insecure), /HTTPS/);
});

test("update manifest is complete, version-bound, signed, and hosted on www.muxdock.com", () => {
  const manifest = validateUpdateManifest(validUpdateManifest, {
    baseUrl: "https://www.muxdock.com",
    expectedVersion: "0.1.0",
  });
  assert.equal(manifest.platforms["windows-x86_64"].format, "wix");

  const missing = structuredClone(validUpdateManifest);
  delete missing.platforms["macos-aarch64"];
  assert.throws(
    () => validateUpdateManifest(missing, { baseUrl: "https://www.muxdock.com" }),
    /macos-aarch64/,
  );

  const wrongVersion = structuredClone(validUpdateManifest);
  wrongVersion.version = "0.1.1";
  assert.throws(
    () => validateUpdateManifest(wrongVersion, {
      baseUrl: "https://www.muxdock.com",
      expectedVersion: "0.1.0",
    }),
    /does not match download version/,
  );

  const wrongHost = structuredClone(validUpdateManifest);
  wrongHost.platforms["windows-x86_64"].url = "https://downloads.example/releases/v0.1.0/MuxDock.msi";
  assert.throws(
    () => validateUpdateManifest(wrongHost, { baseUrl: "https://www.muxdock.com" }),
    /not hosted by/,
  );
});

test("a beta lives below its own commit directory and never replaces the stable downloads", () => {
  const beta = {
    version: "0.1.33",
    commit: "c83e993",
    publishedAt: "2026-11-27T03:00:00Z",
    highlights: { en: ["Long lines wrap when you zoom in."], zh: ["放大后长行自动换行。"] },
    artifacts: {
      "windows-x86_64-portable": {
        url: "https://www.muxdock.com/releases/beta/c83e993/MuxDock-beta-portable.zip",
        sha256: "B".repeat(64),
        size: 1024,
        signature: "unsigned",
        sourcePath: "MuxDock-beta-portable.zip",
      },
    },
  };
  const accepted = validateBetaManifest(beta);
  assert.equal(accepted.commit, "c83e993");
  assert.equal(accepted.artifacts["windows-x86_64-portable"].sha256, "b".repeat(64));
  assert.equal(accepted.artifacts["windows-x86_64-portable"].sourcePath, "MuxDock-beta-portable.zip");

  const outside = structuredClone(beta);
  outside.artifacts["windows-x86_64-portable"].url = "https://www.muxdock.com/releases/v0.1.33/MuxDock.zip";
  assert.throws(() => validateBetaManifest(outside), /below \/releases\/beta\/c83e993\//);
  assert.throws(() => validateBetaManifest({ ...beta, commit: "C83E993" }), /lowercase hexadecimal/);
  assert.throws(() => validateBetaManifest({ ...beta, version: "0.1.33-beta.1" }), /base release version/);
  assert.throws(() => validateBetaManifest({ ...beta, highlights: { en: [], zh: ["x"] } }), /highlights\.en/);
  assert.throws(() => validateBetaManifest({ ...beta, channel: "stable" }), /unknown field channel/);
  assert.throws(() => validateBetaManifest({ ...beta, artifacts: {} }), /at least one artifact/);

  assert.throws(() => parseArgs(["--beta-manifest", "beta.json"], {}), /requires --download-manifest/);
  const both = parseArgs(["--download-manifest", "downloads.json", "--beta-manifest", "beta.json"], {});
  assert.equal(both.betaManifest, "beta.json");
  assert.throws(
    () => parseArgs([
      "--update-manifest", "latest.json", "--beta-manifest", "beta.json",
      "--promote-channel", "--publish", "--host", "muxdock-prod",
    ], {}),
    /omit --beta-manifest/,
  );
});

test("release stays local unless publish is explicit and named", () => {
  const local = parseArgs([], {});
  assert.equal(local.publish, false);
  assert.equal(local.host, null);
  assert.equal(local.remoteRoot, "/opt/muxdock/website");

  assert.throws(() => parseArgs(["--publish"], {}), /requires --host/);
  assert.throws(
    () => parseArgs(["--publish", "--host", "muxdock-prod"], { NODE_TLS_REJECT_UNAUTHORIZED: "0" }),
    /refuses NODE_TLS_REJECT_UNAUTHORIZED=0/,
  );
  const publish = parseArgs(["--publish", "--host", "muxdock-prod"], {});
  assert.equal(publish.publish, true);
  assert.equal(publish.host, "muxdock-prod");
  assert.equal(publish.remoteSudo, false);
  const sudoPublish = parseArgs(["--publish", "--host", "muxdock-prod", "--remote-sudo"], {});
  assert.equal(sudoPublish.remoteSudo, true);
  assert.throws(() => parseArgs(["--remote-sudo"], {}), /requires --publish/);
  assert.throws(
    () => parseArgs(["--promote-channel", "--publish", "--host", "muxdock-prod"], {}),
    /requires --publish and --update-manifest/,
  );
  const promotion = parseArgs([
    "--update-manifest",
    "latest.json",
    "--promote-channel",
    "--publish",
    "--host",
    "muxdock-prod",
  ], {});
  assert.equal(promotion.promoteChannel, true);
  assert.throws(
    () => parseArgs(["--update-manifest", "latest.json"], {}),
    /also requires --download-manifest/,
  );
  assert.throws(
    () => parseArgs(["--publish", "--host", "muxdock-prod", "--skip-process-check"], {}),
    /production publication cannot skip/,
  );
  const staging = parseArgs([
    "--publish",
    "--host",
    "muxdock-stage",
    "--base-url",
    "https://stage.example.com",
    "--skip-process-check",
  ], {});
  assert.equal(staging.skipProcessCheck, true);
});

test("remote targets reject broad paths and shell-shaped host values", () => {
  assert.equal(validateRemoteRoot("/opt/muxdock/website"), "/opt/muxdock/website");
  assert.throws(() => validateRemoteRoot("/opt/muxdock/../website"), /without '\.\.'/);
  assert.throws(() => validateRemoteRoot("/opt"), /too broad/);
  assert.equal(validateSshHost("ubuntu@muxdock-prod"), "ubuntu@muxdock-prod");
  assert.throws(() => validateSshHost("host; reboot"), /SSH host/);
});

test("activation verifies the archive and pages before one atomic symlink switch", () => {
  const script = buildRemoteActivationScript({
    remoteRoot: "/opt/muxdock/website",
    releaseId: "0123456789ab",
    remoteArchive: "/tmp/muxdock-www-v0.1.0-0123456789ab.tar.gz",
    archiveSha256: "d".repeat(64),
    persistentArtifacts: [{
      relativePath: "v0.1.0/MuxDock-0.1.0-x86_64-unsigned.msi",
      sha256: "e".repeat(64),
    }],
    enableChannels: true,
  });

  assert.match(script, /sha256sum/);
  assert.match(script, /download\/index\.html/);
  assert.match(script, /zh\/download\/index\.html/);
  assert.match(script, /find "\$staging" -type d -exec chmod 0755 \{\} \+/);
  assert.match(script, /find "\$staging" -type f -exec chmod 0644 \{\} \+/);
  assert.match(script, /mv -Tf -- "\$next" "\$root\/current"/);
  assert.match(script, /public-releases/);
  assert.match(script, /MuxDock-0\.1\.0-x86_64-unsigned\.msi/);
  assert.match(script, /ln -s -- "\$public_assets" "\$staging\/releases"/);
  assert.match(script, /public-channels/);
  assert.match(script, /ln -s -- "\$public_channels" "\$staging\/channels"/);
  assert.doesNotMatch(script, /systemctl|reload|restart/i);

  assert.equal(wrapRemoteScript(script, false), script);
  assert.match(wrapRemoteScript(script, true), /^sudo -n sh -c '/);
});

test("ordinary site publication preserves existing desktop channels and Host storage", () => {
  const script = buildRemoteActivationScript({
    remoteRoot: "/opt/muxdock/website", releaseId: "0123456789ab",
    remoteArchive: "/tmp/muxdock-www-preview-0123456789ab.tar.gz", archiveSha256: "d".repeat(64),
  });
  assert.match(script, /if test -d "\$public_assets"; then[\s\S]*ln -s -- "\$public_assets" "\$staging\/releases"/);
  assert.match(script, /if test -d "\$public_channels"; then[\s\S]*ln -s -- "\$public_channels" "\$staging\/channels"/);
  assert.match(script, /if test -d "\$public_host"; then[\s\S]*ln -s -- "\$public_host" "\$staging\/host"/);
  assert.doesNotMatch(script, /mv -f -- "\$host_channel_next"/);
  assert.doesNotMatch(script, /systemctl|reload|restart/i);
});

test("Host activation protects immutable bytes before atomically publishing its preview manifest", () => {
  const { artifacts, channel } = persistentHostFixture();
  const options = {
    remoteRoot: "/opt/muxdock/website", releaseId: "0123456789ab",
    remoteArchive: "/tmp/muxdock-www-preview-0123456789ab.tar.gz", archiveSha256: "d".repeat(64),
    hostArtifacts: artifacts, hostChannel: channel,
  };
  const script = buildRemoteActivationScript(options);
  assert.match(script, /public_host="\$root\/public-host"/);
  assert.match(script, /test -f "\$staging\/install-host\.sh"/);
  assert.match(script, /if test -e "\$destination"; then[\s\S]*sha256sum "\$destination"[\s\S]*else\n  mv -- "\$source" "\$destination"/);
  assert.match(script, /wc -c < "\$source"/);
  assert.match(script, /cp -- "\$staging\/host\/channels\/preview\/latest\.json" "\$host_channel_next"/);
  const promote = script.indexOf('mv -f -- "$host_channel_next" "$public_host/channels/preview/latest.json"');
  assert.ok(promote > 0);
  assert.ok(script.lastIndexOf('sha256sum "$destination"') < promote);
  for (const artifact of artifacts) {
    assert.ok(script.indexOf(`source="$staging/host/${artifact.relativePath}"`) < promote);
  }
  assert.ok(promote < script.indexOf('mv -Tf -- "$next" "$root/current"'));
  assert.doesNotMatch(script, /public-channels\/stable\/latest|systemctl|reload|restart/i);
  assert.throws(() => buildRemoteActivationScript({ ...options, hostArtifacts: artifacts.slice(1) }), /requires two archives/);
  assert.throws(() => buildRemoteActivationScript({ ...options, hostChannel: { ...channel, sha256: "f".repeat(64) } }), /match the immutable manifest/);
  const unsafe = structuredClone(artifacts);
  unsafe[0].relativePath = "releases/../../desktop-stable/latest.json";
  assert.throws(() => buildRemoteActivationScript({ ...options, hostArtifacts: unsafe }), /Host artifact metadata/);
});

test("channel promotion copies on the destination filesystem before one atomic rename", () => {
  const script = buildRemoteChannelPromotionScript({
    remoteRoot: "/opt/muxdock/website",
    channel: "stable",
    remoteCandidate: "/tmp/muxdock-channel-stable-0123456789ab.json",
    candidateSha256: "f".repeat(64),
  });

  assert.match(script, /test -L "\$root\/current\/channels"/);
  assert.match(script, /cp -- "\$candidate" "\$next"/);
  assert.match(script, /mv -f -- "\$next" "\$channel_dir\/latest\.json"/);
  assert.match(script, /sha256sum/);
  assert.doesNotMatch(script, /systemctl|reload|restart/i);
});

test("local release artifacts are byte-verified and staged below their public URL", async () => {
  const temp = await mkdtemp(path.join(os.tmpdir(), "muxdock-www-artifact-test-"));
  try {
    const body = Buffer.from("unsigned Windows Preview fixture");
    const sha256 = createHash("sha256").update(body).digest("hex");
    const source = path.join(temp, "MuxDock.msi");
    const out = path.join(temp, "out");
    await writeFile(source, body);
    const release = validateDownloadManifest({
      version: "0.1.0",
      publishedAt: "2026-08-26T00:00:00Z",
      channel: "preview",
      artifacts: {
        "windows-x86_64": {
          url: "https://www.muxdock.com/releases/v0.1.0/MuxDock-0.1.0-x86_64-unsigned.msi",
          sha256,
          size: body.byteLength,
          signature: "unsigned",
          sourcePath: "MuxDock.msi",
        },
      },
    });

    const persistent = stageLocalArtifacts(out, release, temp, "https://www.muxdock.com");
    assert.deepEqual(persistent, [{
      relativePath: "v0.1.0/MuxDock-0.1.0-x86_64-unsigned.msi",
      sha256,
    }]);
    assert.deepEqual(
      await readFile(path.join(out, "releases", "v0.1.0", "MuxDock-0.1.0-x86_64-unsigned.msi")),
      body,
    );

    release.artifacts["windows-x86_64"].url = "https://downloads.example.com/MuxDock.msi";
    assert.throws(
      () => stageLocalArtifacts(out, release, temp, "https://www.muxdock.com"),
      /not hosted by/,
    );
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
});

test("updater artifacts and adjacent signatures are staged and immutable paths deduplicate", async () => {
  const temp = await mkdtemp(path.join(os.tmpdir(), "muxdock-www-update-test-"));
  try {
    const out = path.join(temp, "out");
    for (const platform of Object.values(validUpdateManifest.platforms)) {
      const artifactName = path.posix.basename(new URL(platform.url).pathname);
      await writeFile(path.join(temp, artifactName), `artifact:${artifactName}`);
      await writeFile(path.join(temp, `${artifactName}.sig`), `${platform.signature}\n`);
    }
    const update = validateUpdateManifest(validUpdateManifest, {
      baseUrl: "https://www.muxdock.com",
    });
    const staged = collectUpdateArtifacts(
      update,
      temp,
      "https://www.muxdock.com",
      out,
    );
    assert.equal(staged.persistentArtifacts.length, 6);
    assert.equal(staged.publicArtifacts.length, 6);
    assert.deepEqual(
      await readFile(path.join(
        out,
        "releases",
        "v0.1.0",
        "MuxDock-0.1.0-macos-aarch64.app.tar.gz.sig",
      ), "utf8"),
      "arm-updater-signature\n",
    );

    const first = staged.persistentArtifacts[0];
    assert.deepEqual(mergePersistentArtifacts([first], [first]), [first]);
    assert.throws(
      () => mergePersistentArtifacts([first], [{ ...first, sha256: "0".repeat(64) }]),
      /conflicting immutable artifact bytes/,
    );

    const artifactName = path.posix.basename(
      new URL(validUpdateManifest.platforms["windows-x86_64"].url).pathname,
    );
    await writeFile(path.join(temp, `${artifactName}.sig`), "wrong-signature");
    assert.throws(
      () => collectUpdateArtifacts(update, temp, "https://www.muxdock.com"),
      /does not match the manifest/,
    );
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
});

test("public verification hashes complete artifacts and compares exact HTML", async () => {
  const artifactBody = Buffer.from("signed installer fixture");
  const pageBody = Buffer.from("<!doctype html><main data-release-state=\"available\">MuxDock</main>");
  const server = createServer((request, response) => {
    if (request.url?.startsWith("/artifact")) {
      response.writeHead(200, { "content-type": "application/octet-stream" });
      response.end(artifactBody);
      return;
    }
    response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    response.end(pageBody);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");

  const temp = await mkdtemp(path.join(os.tmpdir(), "muxdock-www-release-test-"));
  try {
    const address = server.address();
    assert.ok(address && typeof address === "object");
    const base = `http://127.0.0.1:${address.port}`;
    const sha256 = createHash("sha256").update(artifactBody).digest("hex");
    await verifyPublishedArtifact({
      url: `${base}/artifact`,
      size: artifactBody.byteLength,
      sha256,
    });
    await assert.rejects(
      verifyPublishedArtifact({ url: `${base}/artifact`, size: artifactBody.byteLength, sha256: "f".repeat(64) }),
      /does not match the manifest/,
    );

    const page = path.join(temp, "index.html");
    await writeFile(page, pageBody);
    await probeExactPage(`${base}/download/`, page, "0123456789ab");
    await writeFile(page, "different release");
    await assert.rejects(
      probeExactPage(`${base}/download/`, page, "0123456789ab"),
      /does not match the activated local release/,
    );
  } finally {
    server.close();
    await once(server, "close");
    await rm(temp, { recursive: true, force: true });
  }
});
