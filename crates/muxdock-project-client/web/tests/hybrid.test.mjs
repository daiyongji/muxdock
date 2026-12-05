import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { CIPHERTEXT_BYTES, ENCAPSULATION_KEY_BYTES, encapsulate, sha3_256, sha3_512, shake128, shake256 } from "../mlkem.js";
import { SecureChannel, hybridNonce, offersHybrid, randomId } from "../crypto.js";

const fixture = JSON.parse(await readFile(new URL("../../../muxdock-project-proto/tests/hybrid-v1.json", import.meta.url), "utf8"));
const channel = fixture.channel;
const bytes = (text, encoding = "hex") => new Uint8Array(Buffer.from(text, encoding));
const hex = value => Buffer.from(value).toString("hex");

async function identity(secretHex, publicHex) {
  const raw = Buffer.from(publicHex, "hex");
  const privateKey = await crypto.subtle.importKey("jwk", { kty: "EC", crv: "P-256", ext: false, key_ops: ["deriveBits"],
    d: Buffer.from(secretHex, "hex").toString("base64url"), x: raw.subarray(1, 33).toString("base64url"), y: raw.subarray(33).toString("base64url") },
  { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  return { privateKey, publicHex };
}
const host = await identity(channel.host_secret, channel.host_public_key);
const peer = await identity(channel.peer_secret, channel.peer_public_key);
const peerEphemeral = await identity(channel.peer_ephemeral_secret, channel.peer_ephemeral_public_key);
const hostEphemeral = await identity(channel.host_ephemeral_secret, channel.offer.ephemeral_public_key);
const upgradedPeer = async () => {
  const peerChannel = await SecureChannel.create(peer, host.publicHex, channel.context);
  const answer = await peerChannel.acceptHybridOffer(channel.offer_frame, { ephemeral: peerEphemeral, message: bytes(channel.kem_message) });
  return { peerChannel, answer };
};

test("SHA-3 and SHAKE match node:crypto across block boundaries", () => {
  for (const length of [0, 1, 71, 72, 135, 136, 167, 168, 500]) {
    const input = new Uint8Array(length).map((_, index) => (index * 13 + length) & 0xff);
    assert.equal(hex(sha3_256(input)), createHash("sha3-256").update(input).digest("hex"));
    assert.equal(hex(sha3_512(input)), createHash("sha3-512").update(input).digest("hex"));
    assert.equal(hex(shake128(input, 700)), createHash("shake128", { outputLength: 700 }).update(input).digest("hex"));
    assert.equal(hex(shake256(input, 300)), createHash("shake256", { outputLength: 300 }).update(input).digest("hex"));
  }
});

test("ML-KEM-768 encapsulation reproduces every Rust vector byte for byte", () => {
  assert.equal(ENCAPSULATION_KEY_BYTES, 1184); assert.equal(CIPHERTEXT_BYTES, 1088);
  for (const vector of fixture.mlkem768) {
    const { ciphertext, sharedSecret } = encapsulate(bytes(vector.encapsulation_key, "base64"), bytes(vector.message));
    assert.equal(Buffer.from(ciphertext).toString("base64"), vector.ciphertext);
    assert.equal(hex(sharedSecret), vector.shared_secret);
  }
});

test("ML-KEM-768 rejects malformed keys and messages", () => {
  const key = bytes(fixture.mlkem768[0].encapsulation_key, "base64");
  const message = new Uint8Array(32);
  assert.throws(() => encapsulate(key.subarray(1), message));
  assert.throws(() => encapsulate(key, message.subarray(1)));
  const outOfRange = key.slice(); outOfRange[0] = 0xff; outOfRange[1] = 0xff; // first coefficient 4095 >= q
  assert.throws(() => encapsulate(outOfRange, message));
});

test("tagged nonces advertise the upgrade; random ones do not", () => {
  const nonce = hybridNonce();
  assert.ok(offersHybrid(nonce)); assert.notEqual(nonce, hybridNonce());
  assert.equal(nonce.slice(0, 32), channel.context.peer_nonce.slice(0, 32));
  assert.ok(!offersHybrid(randomId())); assert.ok(!offersHybrid("zz")); assert.ok(!offersHybrid(undefined));
});

test("browser upgrade answers the Rust offer exactly and opens the Rust hybrid frame", async () => {
  const { peerChannel, answer } = await upgradedPeer();
  const hostReader = await SecureChannel.create(host, peer.publicHex, channel.context, "host");
  assert.deepEqual(JSON.parse(await hostReader.open(answer)), channel.answer);
  assert.equal(peerChannel.hybrid, true); assert.equal(peerChannel.staticShared, null);
  assert.equal(hex(peerChannel.binding), channel.binding);
  assert.equal(await peerChannel.open(channel.host_frame), channel.plaintext);
  // The peer's first hybrid frame decrypts under the Rust peer-to-host key.
  const sealed = await peerChannel.seal(channel.plaintext);
  assert.equal(sealed.seq, 0);
  const key = await crypto.subtle.importKey("raw", bytes(channel.peer_to_host_key), "AES-GCM", false, ["decrypt"]);
  const aad = new Uint8Array([...bytes(channel.binding), 0, 0, 0, 0, 0, 0, 0, 0, 0]);
  const plaintext = await crypto.subtle.decrypt({ name: "AES-GCM", iv: bytes(sealed.nonce, "base64"), additionalData: aad, tagLength: 128 },
    key, bytes(sealed.ciphertext, "base64"));
  assert.equal(new TextDecoder().decode(plaintext), channel.plaintext);
});

test("the spec derivation reproduces the Rust hybrid keys", async () => {
  const deriveBits = async (privateKey, publicHex) => new Uint8Array(await crypto.subtle.deriveBits({ name: "ECDH",
    public: await crypto.subtle.importKey("raw", bytes(publicHex), { name: "ECDH", namedCurve: "P-256" }, false, []) }, privateKey, 256));
  const staticShared = await deriveBits(peer.privateKey, host.publicHex);
  const ephemeralShared = await deriveBits(hostEphemeral.privateKey, channel.peer_ephemeral_public_key);
  assert.deepEqual(ephemeralShared, await deriveBits(peerEphemeral.privateKey, channel.offer.ephemeral_public_key));
  const { sharedSecret } = encapsulate(bytes(channel.offer.encapsulation_key, "base64"), bytes(channel.kem_message));
  assert.equal(Buffer.from(encapsulate(bytes(channel.offer.encapsulation_key, "base64"), bytes(channel.kem_message)).ciphertext).toString("base64"), channel.answer.ciphertext);
  const v1 = await SecureChannel.create(peer, host.publicHex, channel.context);
  const transcript = Buffer.concat([Buffer.from("muxdock-project/hybrid/v1\0"), v1.binding, bytes(channel.offer.ephemeral_public_key),
    bytes(channel.offer.encapsulation_key, "base64"), bytes(channel.peer_ephemeral_public_key), bytes(channel.answer.ciphertext, "base64")]);
  const salt = createHash("sha256").update(transcript).digest();
  const material = await crypto.subtle.importKey("raw", Buffer.concat([staticShared, ephemeralShared, sharedSecret]), "HKDF", false, ["deriveBits"]);
  const derive = async info => hex(await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt, info: Buffer.from(info) }, material, 256));
  assert.equal(await derive("host-to-peer"), channel.host_to_peer_key);
  assert.equal(await derive("peer-to-host"), channel.peer_to_host_key);
  assert.equal(hex(Buffer.concat([Buffer.from("muxdock-project/hybrid/v1\0"), salt])), channel.binding);
});

test("the upgrade runs once, only on the peer, only on the first Host frame", async () => {
  const { peerChannel } = await upgradedPeer();
  await assert.rejects(peerChannel.acceptHybridOffer(channel.offer_frame));
  const hostChannel = await SecureChannel.create(host, peer.publicHex, channel.context, "host");
  await assert.rejects(hostChannel.acceptHybridOffer(channel.offer_frame));
  const fresh = await SecureChannel.create(peer, host.publicHex, channel.context);
  const writer = await SecureChannel.create(host, peer.publicHex, channel.context, "host");
  await assert.rejects(fresh.acceptHybridOffer(await writer.seal(JSON.stringify({ type: "event", event: {} }))));
  const stripped = { ...channel.context, host_nonce: "00".repeat(16) + channel.context.host_nonce.slice(32) };
  const downgraded = await SecureChannel.create(peer, host.publicHex, stripped);
  await assert.rejects(downgraded.open(channel.offer_frame));
});
