// Cross-runtime protocol fixture. Deterministic keys/nonces are TEST DATA ONLY.
// Run `node tests/verify-webcrypto.mjs` to verify browser-compatible Web Crypto.
// Run with --write to deliberately regenerate the checked-in fixture.
import assert from "node:assert/strict";
import { createECDH, webcrypto } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
const { subtle } = webcrypto;
const hex = (value) => Buffer.from(value).toString("hex");
const digest = async (value) => Buffer.from(await subtle.digest("SHA-256", value));

async function identity(n) {
  const secret = Buffer.alloc(32); secret[31] = n;
  const curve = createECDH("prime256v1"); curve.setPrivateKey(secret);
  const raw = curve.getPublicKey(undefined, "uncompressed");
  const privateKey = await subtle.importKey("jwk", {
    kty: "EC", crv: "P-256", ext: true, key_ops: ["deriveBits"],
    d: secret.toString("base64url"), x: raw.subarray(1, 33).toString("base64url"), y: raw.subarray(33).toString("base64url"),
  }, { name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  const publicKey = await subtle.importKey("raw", raw, { name: "ECDH", namedCurve: "P-256" }, true, []);
  return { secret, raw, privateKey, publicKey };
}
async function shared(a, b) {
  return Buffer.from(await subtle.deriveBits({ name: "ECDH", public: b.publicKey }, a.privateKey, 256));
}
async function derive(ikm, binding, info) {
  const key = await subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
  return Buffer.from(await subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: await digest(binding), info: Buffer.from(info) }, key, 256));
}
async function encrypt(keyBytes, aad, plaintext) {
  const key = await subtle.importKey("raw", keyBytes, "AES-GCM", false, ["encrypt"]);
  return Buffer.from(await subtle.encrypt({ name: "AES-GCM", iv: Buffer.alloc(12), additionalData: aad, tagLength: 128 }, key, plaintext));
}

const host = await identity(1), peer = await identity(2), ephemeral = await identity(3);
const context = { connection_id: "11".repeat(32), peer_nonce: "22".repeat(32), host_nonce: "33".repeat(32) };
const binding = Buffer.concat([
  Buffer.from("muxdock-project/data/v1\0"), await digest(host.raw), host.raw, peer.raw,
  ...Object.values(context).map((v) => Buffer.from(v, "hex")),
]);
assert.deepEqual(await shared(host, peer), await shared(peer, host));
const hostKey = await derive(await shared(host, peer), binding, "host-to-peer");
const peerKey = await derive(await shared(host, peer), binding, "peer-to-host");
const proofDomain = Buffer.from("muxdock-project/host-proof/v1\0");
const challenge = "44".repeat(32);
const proofBinding = Buffer.concat([proofDomain, host.raw, ephemeral.raw, Buffer.from(challenge, "hex")]);
const proofKey = await derive(await shared(host, ephemeral), proofBinding, proofDomain);
const macKey = await subtle.importKey("raw", proofKey, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
const proof = Buffer.from(await subtle.sign("HMAC", macKey, proofBinding)).toString("base64");
const plaintext = Buffer.from("MuxDock shared project 测试");
const fixture = {
  host_secret: hex(host.secret), peer_secret: hex(peer.secret), ephemeral_secret: hex(ephemeral.secret),
  host_public_key: hex(host.raw), peer_public_key: hex(peer.raw), ephemeral_public_key: hex(ephemeral.raw),
  host_id: hex(await digest(host.raw)), context, challenge, proof,
  host_to_peer_key: hex(hostKey), peer_to_host_key: hex(peerKey),
  plaintext: plaintext.toString("utf8"),
  host_frame: { seq: 0, nonce: Buffer.alloc(12).toString("base64"), ciphertext: (await encrypt(hostKey, Buffer.concat([binding, Buffer.from([1]), Buffer.alloc(8)]), plaintext)).toString("base64") },
  peer_frame: { seq: 0, nonce: Buffer.alloc(12).toString("base64"), ciphertext: (await encrypt(peerKey, Buffer.concat([binding, Buffer.from([0]), Buffer.alloc(8)]), plaintext)).toString("base64") },
};
const path = new URL("./webcrypto-v1.json", import.meta.url);
if (process.argv.includes("--write")) writeFileSync(path, JSON.stringify(fixture, null, 2) + "\n");
else assert.deepEqual(fixture, JSON.parse(readFileSync(path, "utf8")));
process.stdout.write("Web Crypto P-256/HKDF/AES-GCM/HMAC v1 fixture verified\n");
