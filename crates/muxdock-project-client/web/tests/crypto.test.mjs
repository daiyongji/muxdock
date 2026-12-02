import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { SecureChannel, createDevice, hostId, inviteUrl, parseInvite, PLAINTEXT_MAX_BYTES } from "../crypto.js";

const fixture = JSON.parse(await readFile(new URL("../../../muxdock-project-proto/tests/webcrypto-v1.json", import.meta.url), "utf8"));
async function identity(prefix) {
  const raw = Buffer.from(fixture[`${prefix}_public_key`], "hex");
  const privateKey = await crypto.subtle.importKey("jwk", { kty: "EC", crv: "P-256", ext: false, key_ops: ["deriveBits"],
    d: Buffer.from(fixture[`${prefix}_secret`], "hex").toString("base64url"), x: raw.subarray(1, 33).toString("base64url"), y: raw.subarray(33).toString("base64url") }, { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  return { privateKey, publicHex: raw.toString("hex") };
}
const [host, peer] = await Promise.all([identity("host"), identity("peer")]);
const pair = () => Promise.all([SecureChannel.create(host, peer.publicHex, fixture.context, "host"), SecureChannel.create(peer, host.publicHex, fixture.context)]);

test("browser module decrypts both independently generated Rust/WebCrypto v1 fixtures", async () => {
  const [hostChannel, peerChannel] = await pair();
  assert.equal(await hostId(host.publicHex), fixture.host_id);
  assert.equal(await peerChannel.open(fixture.host_frame), fixture.plaintext);
  assert.equal(await hostChannel.open(fixture.peer_frame), fixture.plaintext);
});

test("tampering and replay never advance the expected receive sequence", async () => {
  const [hostChannel, peerChannel] = await pair();
  const frame = await peerChannel.seal("session mutation");
  const damaged = structuredClone(frame);
  const bytes = Buffer.from(damaged.ciphertext, "base64"); bytes[0] ^= 1;
  damaged.ciphertext = bytes.toString("base64");
  await assert.rejects(hostChannel.open(damaged));
  await assert.rejects(hostChannel.open({ ...frame, seq: 1 }));
  assert.equal(await hostChannel.open(frame), "session mutation");
  await assert.rejects(hostChannel.open(frame));
  await assert.rejects(peerChannel.open(frame));
});

test("fresh endpoint nonces reject old frames even if relay repeats connection id", async () => {
  for (const name of ["peer_nonce", "host_nonce", "connection_id"]) {
    const context = { ...fixture.context, [name]: "ff".repeat(32) };
    const channel = await SecureChannel.create(peer, host.publicHex, context);
    await assert.rejects(channel.open(fixture.host_frame));
  }
});

test("device private keys are not extractable; malformed and oversized frames fail", async () => {
  const device = await createDevice();
  assert.equal(device.privateKey.extractable, false);
  await assert.rejects(crypto.subtle.exportKey("jwk", device.privateKey));
  const [hostChannel, peerChannel] = await pair();
  await assert.rejects(peerChannel.seal(new Uint8Array(PLAINTEXT_MAX_BYTES + 1)));
  await assert.rejects(hostChannel.open({ ...fixture.peer_frame, nonce: "A".repeat(20) }));
  await assert.rejects(hostChannel.open({ ...fixture.peer_frame, seq: Number.MAX_SAFE_INTEGER }));
  await assert.rejects(hostId("04" + "00".repeat(64)));
});

test("invites preserve fragment-only secrets and reject insecure remote endpoints", async () => {
  const invite = { version: 1, broker_url: "wss://relay.example/projects/v1/ws", host_public_key: host.publicHex, project_id: "project-1", invite_secret: "ab".repeat(32) };
  const url = inviteUrl(invite, "https://relay.example/projects");
  assert.equal(new URL(url).search, ""); assert.ok(!url.split("#")[0].includes(invite.invite_secret));
  assert.deepEqual(await parseInvite(url), invite);
  for (const bad of [{ ...invite, broker_url: "ws://remote.example/projects/v1/ws" }, { ...invite, version: 2 }, { ...invite, extra: true }, { ...invite, project_id: "../x" }]) {
    const text = `https://relay.example/projects#invite=${Buffer.from(JSON.stringify(bad)).toString("base64url")}`;
    await assert.rejects(parseInvite(text));
  }
  await assert.rejects(parseInvite(url.replace("https:", "http:")));
  await assert.rejects(parseInvite(url.replace("/projects#", "/projects?token=x#")));
  const local = { ...invite, broker_url: "ws://127.0.0.1:9000/projects/v1/ws" };
  assert.deepEqual(await parseInvite(inviteUrl(local, "http://localhost:9000/projects")), local);
});
