// Browser-native shared-project v1 crypto. No keys or capabilities are logged.
import { CIPHERTEXT_BYTES, ENCAPSULATION_KEY_BYTES, encapsulate } from "./mlkem.js";

export const FRAME_MAX_BYTES = 512 * 1024;
export const PLAINTEXT_MAX_BYTES = 12 * 1024 * 1024 - 4096;
export const CIPHERTEXT_CHUNK_MAX_BYTES = 64 * 1024;
export const CIPHERTEXT_MAX_ENCODED_BYTES = Math.ceil((PLAINTEXT_MAX_BYTES + 16) / 3) * 4;
const MAX_FRAMES = 2 ** 32;
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });
const subtle = () => globalThis.crypto.subtle;
// Hybrid post-quantum upgrade (ADR-0271). A tagged nonce says "I upgrade";
// nonces are bound into the channel keys, so a stripped tag fails closed.
const HYBRID_DOMAIN = encoder.encode("muxdock-project/hybrid/v1\0");
const HYBRID_NONCE_TAG = encoder.encode("mxpq-mlkem768-v1");

export function hex(bytes) {
  return Array.from(new Uint8Array(bytes), byte => byte.toString(16).padStart(2, "0")).join("");
}

export function unhex(text, length) {
  if (typeof text !== "string" || text.length !== length * 2 || !/^[\da-f]+$/i.test(text)) {
    throw new Error("连接信息格式不正确。");
  }
  return Uint8Array.from(text.match(/../g), pair => Number.parseInt(pair, 16));
}

export function randomId(bytes = 32) {
  return hex(globalThis.crypto.getRandomValues(new Uint8Array(bytes)));
}

/** A fresh endpoint nonce that advertises the hybrid upgrade. */
export function hybridNonce() {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(32));
  bytes.set(HYBRID_NONCE_TAG);
  return hex(bytes);
}

export function offersHybrid(nonce) {
  try {
    const bytes = unhex(nonce, 32);
    return HYBRID_NONCE_TAG.every((byte, index) => bytes[index] === byte);
  } catch { return false; }
}

function concat(...arrays) {
  const result = new Uint8Array(arrays.reduce((length, array) => length + array.length, 0));
  let offset = 0;
  for (const array of arrays) { result.set(array, offset); offset += array.length; }
  return result;
}

function toBase64(bytes) {
  let text = "";
  for (let offset = 0; offset < bytes.length; offset += 8192) {
    text += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  }
  return btoa(text);
}

function fromBase64(text, maximum) {
  if (typeof text !== "string" || text.length > Math.ceil(maximum / 3) * 4 ||
      text.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(text)) {
    throw new Error("加密消息格式或大小不正确。");
  }
  const raw = atob(text);
  if (raw.length > maximum) throw new Error("消息超过大小限制。");
  if (btoa(raw) !== text) throw new Error("加密消息编码不正确。");
  return Uint8Array.from(raw, char => char.charCodeAt(0));
}

// Only one bounded ciphertext may be incomplete. Authentication still occurs
// once, on the completed original frame, through SecureChannel.open().
export class BoundedFrameAssembler {
  constructor() { this.clear(); }
  get isPending() { return this.partial !== null; }
  clear() { this.partial = null; }

  push(fragment) {
    try {
      const { seq, nonce, total_len: total, offset, chunk } = fragment;
      if (!Number.isSafeInteger(seq) || seq < 0 || seq >= MAX_FRAMES ||
          !Number.isSafeInteger(total) || total < 24 || total > CIPHERTEXT_MAX_ENCODED_BYTES || total % 4 ||
          !Number.isSafeInteger(offset) || offset < 0 || offset % 4 ||
          typeof nonce !== "string" || nonce.length !== 16 || fromBase64(nonce, 12).length !== 12 ||
          typeof chunk !== "string" || !chunk.length || chunk.length > CIPHERTEXT_CHUNK_MAX_BYTES || chunk.length % 4 ||
          offset + chunk.length > total) throw new Error();
      const final = offset + chunk.length === total;
      if (!(final ? /^[A-Za-z0-9+/]*={0,2}$/ : /^[A-Za-z0-9+/]+$/).test(chunk)) throw new Error();
      if (!this.partial) {
        if (offset !== 0) throw new Error();
        // Do not reserve the claimed total: grow only as actual pieces arrive.
        this.partial = { seq, nonce, total, offset: 0, chunks: [] };
      }
      const current = this.partial;
      if (current.seq !== seq || current.nonce !== nonce || current.total !== total || current.offset !== offset) throw new Error();
      current.chunks.push(chunk); current.offset += chunk.length;
      if (!final) return null;
      const frame = { seq, nonce, ciphertext: current.chunks.join("") };
      this.clear();
      return frame;
    } catch {
      this.clear();
      throw new Error("加密消息分片顺序或大小不正确。");
    }
  }
}

async function publicKey(raw) {
  if (raw.length !== 65 || raw[0] !== 4) throw new Error("主机身份不正确。");
  return subtle().importKey("raw", raw, { name: "ECDH", namedCurve: "P-256" }, false, []);
}

export async function hostId(publicHex) {
  const raw = unhex(publicHex, 65);
  await publicKey(raw); // Reject off-curve and compressed points before routing.
  return hex(await subtle().digest("SHA-256", raw));
}

export async function createDevice() {
  const pair = await subtle().generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  return { privateKey: pair.privateKey, publicHex: hex(await subtle().exportKey("raw", pair.publicKey)) };
}

async function directionalKeys(material, salt) {
  const derive = info => subtle().deriveKey({ name: "HKDF", hash: "SHA-256", salt, info: encoder.encode(info) },
    material, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
  const [hostKey, peerKey] = await Promise.all([derive("host-to-peer"), derive("peer-to-host")]);
  return { hostKey, peerKey };
}

export class SecureChannel {
  constructor(sendKey, receiveKey, binding, side, staticShared = null) {
    this.sendKey = sendKey;
    this.receiveKey = receiveKey;
    this.binding = binding;
    this.side = side;
    this.sendSequence = 0;
    this.receiveSequence = 0;
    // The static ECDH secret is kept only until a hybrid upgrade mixes it in.
    this.staticShared = staticShared;
    this.hybrid = false;
  }

  static async create(identity, remotePublic, context, side = "peer") {
    if (side !== "peer" && side !== "host") throw new Error("连接方向不正确。");
    const localRaw = unhex(identity.publicHex, 65);
    const remoteRaw = unhex(remotePublic, 65);
    const hostRaw = side === "peer" ? remoteRaw : localRaw;
    const deviceRaw = side === "peer" ? localRaw : remoteRaw;
    const remote = await publicKey(remoteRaw);
    const binding = concat(encoder.encode("muxdock-project/data/v1\0"),
      new Uint8Array(await subtle().digest("SHA-256", hostRaw)), hostRaw, deviceRaw,
      unhex(context.connection_id, 32), unhex(context.peer_nonce, 32), unhex(context.host_nonce, 32));
    const shared = new Uint8Array(await subtle().deriveBits({ name: "ECDH", public: remote }, identity.privateKey, 256));
    const material = await subtle().importKey("raw", shared, "HKDF", false, ["deriveKey"]);
    const { hostKey, peerKey } = await directionalKeys(material, await subtle().digest("SHA-256", binding));
    return new SecureChannel(side === "peer" ? peerKey : hostKey,
      side === "peer" ? hostKey : peerKey, binding, side, shared);
  }

  /**
   * Peer: open the Host's first frame as its hybrid offer, seal the answer as
   * the first peer frame and switch both directions to keys derived from the
   * static ECDH, ephemeral ECDH and ML-KEM-768 secrets. Send the returned
   * frame before any request. `testInputs` ({ ephemeral, message }) is for
   * the deterministic fixture test only.
   */
  async acceptHybridOffer(frame, testInputs = null) {
    if (this.side !== "peer" || this.hybrid || this.sendSequence !== 0 || this.receiveSequence !== 0 || !this.staticShared) {
      throw new Error("安全升级顺序不正确。");
    }
    const offer = JSON.parse(await this.open(frame));
    if (!offer || offer.type !== "hybrid_offer" || Object.keys(offer).length !== 3) throw new Error("主机的安全升级消息不正确。");
    const hostEphemeralRaw = unhex(offer.ephemeral_public_key, 65);
    const hostEphemeral = await publicKey(hostEphemeralRaw);
    const encapsulationKey = fromBase64(offer.encapsulation_key, ENCAPSULATION_KEY_BYTES);
    if (encapsulationKey.length !== ENCAPSULATION_KEY_BYTES) throw new Error("主机的安全升级消息不正确。");
    let ephemeral = testInputs?.ephemeral;
    if (!ephemeral) {
      const pair = await subtle().generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
      ephemeral = { privateKey: pair.privateKey, publicHex: hex(await subtle().exportKey("raw", pair.publicKey)) };
    }
    const message = testInputs?.message ?? globalThis.crypto.getRandomValues(new Uint8Array(32));
    const { ciphertext, sharedSecret } = encapsulate(encapsulationKey, message);
    message.fill(0);
    const ephemeralShared = new Uint8Array(await subtle().deriveBits({ name: "ECDH", public: hostEphemeral }, ephemeral.privateKey, 256));
    const answer = await this.seal(JSON.stringify({ type: "hybrid_answer", ephemeral_public_key: ephemeral.publicHex, ciphertext: toBase64(ciphertext) }));
    const transcript = concat(HYBRID_DOMAIN, this.binding, hostEphemeralRaw, encapsulationKey,
      unhex(ephemeral.publicHex, 65), ciphertext);
    const ikm = concat(this.staticShared, ephemeralShared, sharedSecret);
    this.staticShared.fill(0); this.staticShared = null; ephemeralShared.fill(0); sharedSecret.fill(0);
    const material = await subtle().importKey("raw", ikm, "HKDF", false, ["deriveKey"]);
    ikm.fill(0);
    const salt = new Uint8Array(await subtle().digest("SHA-256", transcript));
    const { hostKey, peerKey } = await directionalKeys(material, salt);
    this.sendKey = peerKey; this.receiveKey = hostKey;
    this.binding = concat(HYBRID_DOMAIN, salt);
    this.sendSequence = 0; this.receiveSequence = 0; this.hybrid = true;
    return answer;
  }

  aad(sending, sequence) {
    const sequenceBytes = new Uint8Array(8);
    new DataView(sequenceBytes.buffer).setBigUint64(0, BigInt(sequence), false);
    return concat(this.binding, new Uint8Array([(this.side === "host") === sending ? 1 : 0]), sequenceBytes);
  }

  async seal(value) {
    const plaintext = typeof value === "string" ? encoder.encode(value) : value;
    if (!(plaintext instanceof Uint8Array) || plaintext.length > PLAINTEXT_MAX_BYTES) throw new Error("消息超过大小限制。");
    if (this.sendSequence >= MAX_FRAMES) throw new Error("连接需要重新建立。");
    const seq = this.sendSequence;
    const nonce = globalThis.crypto.getRandomValues(new Uint8Array(12));
    const ciphertext = await subtle().encrypt({ name: "AES-GCM", iv: nonce, additionalData: this.aad(true, seq), tagLength: 128 }, this.sendKey, plaintext);
    // Callers serialize seal/send; advancing only on success preserves ordering.
    this.sendSequence += 1;
    return { seq, nonce: toBase64(nonce), ciphertext: toBase64(new Uint8Array(ciphertext)) };
  }

  async open(frame) {
    if (!frame || !Number.isSafeInteger(frame.seq) || frame.seq !== this.receiveSequence || frame.seq >= MAX_FRAMES) {
      throw new Error("连接消息顺序校验失败。");
    }
    const nonce = fromBase64(frame.nonce, 12);
    if (nonce.length !== 12) throw new Error("加密消息格式不正确。");
    const ciphertext = fromBase64(frame.ciphertext, PLAINTEXT_MAX_BYTES + 16);
    if (ciphertext.length < 16) throw new Error("加密消息不完整。");
    const plaintext = await subtle().decrypt({ name: "AES-GCM", iv: nonce, additionalData: this.aad(false, frame.seq), tagLength: 128 }, this.receiveKey, ciphertext);
    this.receiveSequence += 1;
    return decoder.decode(plaintext);
  }
}

function safeEndpoint(value, secure, local) {
  const url = new URL(value);
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (!(url.protocol === `${secure}:` || (url.protocol === `${local}:` && loopback)) ||
      !url.hostname || url.username || url.password || url.search || url.hash) throw new Error("邀请地址不安全或不完整。");
  return url;
}

export async function parseInvite(value) {
  try {
    if (typeof value !== "string" || value.length > 8192) throw new Error();
    const url = new URL(value);
    if (!url.hash.startsWith("#invite=")) throw new Error();
    const encoded = url.hash.slice(8);
    if (!/^[A-Za-z0-9_-]+$/.test(encoded)) throw new Error();
    url.hash = "";
    safeEndpoint(url.href, "https", "http");
    const raw = fromBase64(encoded.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(encoded.length / 4) * 4, "="), 8192);
    const invite = JSON.parse(decoder.decode(raw));
    const fields = ["version", "broker_url", "host_public_key", "project_id", "invite_secret"];
    if (!invite || Object.keys(invite).length !== fields.length || fields.some(key => !(key in invite)) ||
        invite.version !== 1 || !/^[A-Za-z0-9_-]{1,128}$/.test(invite.project_id) ||
        typeof invite.broker_url !== "string" || invite.broker_url.length > 2048) throw new Error();
    safeEndpoint(invite.broker_url, "wss", "ws");
    unhex(invite.invite_secret, 32);
    await hostId(invite.host_public_key);
    return invite;
  } catch { throw new Error("邀请链接无效。请粘贴完整的工程邀请链接。"); }
}

export function inviteUrl(invite, entry) {
  const url = safeEndpoint(entry, "https", "http");
  const encoded = toBase64(encoder.encode(JSON.stringify(invite))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  url.hash = `invite=${encoded}`;
  if (url.href.length > 8192) throw new Error("邀请链接超过大小限制。");
  return url.href;
}

export class DeviceStore {
  constructor(database) { this.database = database; }

  static async open() {
    if (!globalThis.indexedDB) throw new Error("当前浏览器无法保存设备身份，请使用普通浏览窗口。");
    const database = await new Promise((resolve, reject) => {
      const request = indexedDB.open("muxdock-shared-projects-v1", 1);
      request.onupgradeneeded = () => request.result.createObjectStore("state");
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(new Error("无法打开设备存储，请检查浏览器隐私设置。"));
      request.onblocked = () => reject(new Error("请关闭其他旧版工程页面后重试。"));
    });
    return new DeviceStore(database);
  }

  async transact(mode, action) {
    return new Promise((resolve, reject) => {
      const transaction = this.database.transaction("state", mode);
      let request;
      try { request = action(transaction.objectStore("state")); } catch (error) { reject(error); return; }
      transaction.oncomplete = () => resolve(request?.result);
      transaction.onerror = () => reject(new Error("设备身份无法保存，请检查可用存储空间。"));
      transaction.onabort = transaction.onerror;
    });
  }

  get(key) { return this.transact("readonly", store => store.get(key)); }
  put(key, value) { return this.transact("readwrite", store => store.put(value, key)); }
  remove(key) { return this.transact("readwrite", store => store.delete(key)); }
  all() { return this.transact("readonly", store => store.getAll()); }

  async device() {
    const existing = await this.get("device");
    if (existing?.privateKey && existing.privateKey.extractable === false) return existing;
    // Generate outside the transaction, then use a single read/write transaction
    // to avoid two tabs persisting different identities at first startup.
    const generated = await createDevice();
    return new Promise((resolve, reject) => {
      const transaction = this.database.transaction("state", "readwrite");
      const store = transaction.objectStore("state");
      const read = store.get("device");
      let result;
      read.onsuccess = () => {
        if (read.result?.privateKey && read.result.privateKey.extractable === false) result = read.result;
        else { result = generated; store.put(result, "device"); }
      };
      transaction.oncomplete = () => resolve(result);
      transaction.onerror = () => reject(new Error("无法保存设备密钥。"));
      transaction.onabort = transaction.onerror;
    });
  }
}
