import test from "node:test";
import assert from "node:assert/strict";
import { BoundedFrameAssembler, CIPHERTEXT_CHUNK_MAX_BYTES, CIPHERTEXT_MAX_ENCODED_BYTES, FRAME_MAX_BYTES, SecureChannel, createDevice, randomId } from "../crypto.js";
import { ProjectConnection, UnknownResultError } from "../app.js";

function* split(frame) {
  for (let offset = 0; offset < frame.ciphertext.length; offset += CIPHERTEXT_CHUNK_MAX_BYTES) {
    yield { seq: frame.seq, nonce: frame.nonce, total_len: frame.ciphertext.length, offset,
      chunk: frame.ciphertext.slice(offset, offset + CIPHERTEXT_CHUNK_MAX_BYTES) };
  }
}
async function pair() {
  const [host, peer] = await Promise.all([createDevice(), createDevice()]);
  const context = { connection_id: randomId(), peer_nonce: randomId(), host_nonce: randomId() };
  return Promise.all([SecureChannel.create(host, peer.publicHex, context, "host"), SecureChannel.create(peer, host.publicHex, context)]);
}

test("large fragments reassemble once, authenticate only on completion, and reject replay", async () => {
  const [host, peer] = await pair();
  const plaintext = "终端输出".repeat(100000);
  const frame = await host.seal(plaintext);
  const assembler = new BoundedFrameAssembler();
  let completed;
  for (const chunk of split(frame)) {
    const result = assembler.push(chunk);
    assert.equal(Boolean(result), chunk.offset + chunk.chunk.length === frame.ciphertext.length);
    if (result) completed = result;
  }
  assert.equal(assembler.isPending, false);
  assert.deepEqual(completed, frame);
  assert.equal(await peer.open(completed), plaintext);
  for (const chunk of split(frame)) {
    const replayed = assembler.push(chunk);
    if (replayed) await assert.rejects(peer.open(replayed));
  }
});

test("fragment gaps, duplicates, nonce/sequence/total switches and invalid text fail closed", async () => {
  const [host] = await pair();
  const chunks = [...split(await host.seal("x".repeat(180000)))];
  const mutations = [value => ({ ...value, offset: 0 }), value => ({ ...value, offset: value.offset + 4 }),
    value => ({ ...value, seq: value.seq + 1 }), value => ({ ...value, nonce: Buffer.alloc(12, 1).toString("base64") }),
    value => ({ ...value, total_len: value.total_len + 4 }), value => ({ ...value, chunk: "!" + value.chunk.slice(1) }),
    () => null];
  for (const mutate of mutations) {
    const assembler = new BoundedFrameAssembler();
    assert.throws(() => assembler.push(chunks[1]));
    assert.equal(assembler.push(chunks[0]), null);
    assert.throws(() => assembler.push(mutate(chunks[1])));
    assert.equal(assembler.isPending, false);
  }
});

test("forged sizes cannot reserve an unbounded buffer and incomplete close frees pieces", async () => {
  const [host] = await pair();
  const chunks = [...split(await host.seal("x".repeat(180000)))];
  for (const bad of [{ total_len: 2 ** 32 - 1 }, { total_len: CIPHERTEXT_MAX_ENCODED_BYTES + 4 }, { total_len: 25 },
    { offset: -4 }, { seq: Number.MAX_SAFE_INTEGER }, { nonce: "A".repeat(1000000) },
    { chunk: "A".repeat(CIPHERTEXT_CHUNK_MAX_BYTES + 4) }]) {
    const assembler = new BoundedFrameAssembler();
    assert.throws(() => assembler.push({ ...chunks[0], ...bad }));
    assert.equal(assembler.isPending, false);
  }
  const assembler = new BoundedFrameAssembler();
  assembler.push(chunks[0]); assert.equal(assembler.isPending, true);
  assembler.clear(); assert.equal(assembler.isPending, false);
});

async function transport(onRequest) {
  const previous = globalThis.WebSocket;
  const [host, device] = await Promise.all([createDevice(), createDevice()]);
  const context = { connection_id: randomId(), host_nonce: randomId() };
  let hostChannel, socket, serverTail = Promise.resolve();
  const connection = new ProjectConnection();
  class FakeSocket {
    static OPEN = 1; static CLOSING = 2;
    constructor() { socket = this; this.readyState = 0; queueMicrotask(() => { this.readyState = 1; this.onopen(); }); }
    emit(value) {
      const data = JSON.stringify(value); assert.ok(Buffer.byteLength(data) <= FRAME_MAX_BYTES);
      this.onmessage({ data });
    }
    send(data) {
      const message = JSON.parse(data);
      serverTail = serverTail.then(async () => {
        if (message.type === "join") {
          context.peer_nonce = message.peer_nonce;
          hostChannel = await SecureChannel.create(host, message.device_public_key, context, "host");
          this.emit({ type: "peer_ready", connection_id: context.connection_id });
          this.emit({ type: "host_hello", host_nonce: context.host_nonce });
        } else if (message.type === "to_host") {
          const request = JSON.parse(await hostChannel.open(message.frame));
          await onRequest({ request, hostChannel, socket: this, connection });
        }
      });
    }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  globalThis.WebSocket = FakeSocket;
  await connection.connect({ broker_url: "ws://127.0.0.1/projects/v1/ws", host_public_key: host.publicHex }, device);
  return { connection, get socket() { return socket; }, get hostChannel() { return hostChannel; },
    finish: async () => { connection.close(); await serverTail; globalThis.WebSocket = previous; } };
}

test("ProjectConnection delivers a large chunked response and clears partial state on close", async () => {
  const value = { type: "sessions", sessions: Array.from({ length: 1024 }, (_, i) => ({ session_id: `s-${i}`, title: "task".repeat(256) })) };
  const fixture = await transport(async ({ request, hostChannel, socket, connection }) => {
    const frame = await hostChannel.seal(JSON.stringify({ type: "response", response: { id: request.id, result: { Ok: value } } }));
    assert.ok(frame.ciphertext.length > FRAME_MAX_BYTES);
    for (const chunk of split(frame)) {
      socket.emit({ type: "from_host_chunk", ...chunk });
      await connection.receiveTail; // Model separate network deliveries, not a synchronous fake flood.
    }
  });
  try {
    assert.deepEqual(await fixture.connection.request({ type: "list_sessions", project_id: "p" }), value);
    const partial = [...split(await fixture.hostChannel.seal("x".repeat(100000)))][0];
    fixture.socket.emit({ type: "from_host_chunk", ...partial });
    await fixture.connection.receiveTail;
    assert.equal(fixture.connection.assembler.isPending, true);
    fixture.connection.close();
    assert.equal(fixture.connection.assembler.isPending, false);
  } finally { await fixture.finish(); }
});

test("ProjectConnection rejects an unchunked frame interleaved into an incomplete ciphertext", async () => {
  const fixture = await transport(async ({ hostChannel, socket, connection }) => {
    const frame = await hostChannel.seal("x".repeat(100000));
    socket.emit({ type: "from_host_chunk", ...[...split(frame)][0] });
    await connection.receiveTail;
    socket.emit({ type: "from_host", frame: await hostChannel.seal("{}") });
  });
  try {
    await assert.rejects(fixture.connection.request({ type: "list_projects" }), UnknownResultError);
    assert.equal(fixture.connection.closed, true);
    assert.equal(fixture.connection.assembler.isPending, false);
  } finally { await fixture.finish(); }
});
