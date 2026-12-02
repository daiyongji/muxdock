import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const appPath = process.env.MUXDOCK_TEST_WEB_APP
  ?? new URL("../web/app.js", import.meta.url);
const source = await readFile(appPath, "utf8");
// Exercise the production connection/message handlers with a controllable
// WebSocket. DOM rendering and the WASM decoder have their own coverage.
const handlers = ["handleMessage", "connect"].map((name) => {
  const match = source.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^}`, "m"));
  assert.ok(match, `missing production handler: ${name}`);
  return match[0];
}).join("\n");

function connectionHarness() {
  const decoded = [];
  const failures = [];
  const sockets = [];
  const pendingReads = [];
  class Socket {
    static OPEN = 1;
    readyState = Socket.OPEN;
    binaryType = "blob";
    constructor() { sockets.push(this); }
    send() {}
    close() { this.readyState = 3; }
    receiveBinary(sequence) {
      const buffer = Uint8Array.of(sequence).buffer;
      const data = this.binaryType === "arraybuffer" ? buffer : {
        // Blob reads are independent async work, and can complete in an order
        // different from the order in which WebSocket dispatched messages.
        arrayBuffer: () => new Promise((resolve) => {
          pendingReads.push(() => resolve(buffer));
        }),
      };
      this.onmessage({ data });
    }
    receiveControl() { this.onmessage({ data: "ping" }); }
  }
  class Joiner {
    highest = 0;
    brokerUrl() { return "ws://127.0.0.1/fixture"; }
    joinControl() { return "join"; }
    handleControl() {
      decoded.push("control");
      return JSON.stringify({ kind: "pong" });
    }
    handleBinary(bytes) {
      const sequence = bytes[0];
      if (sequence <= this.highest) throw new Error("sealed route sequence is stale or invalid");
      this.highest = sequence;
      decoded.push(sequence);
      return JSON.stringify({ kind: "render" });
    }
  }
  const noop = () => {};
  const context = vm.createContext({
    Uint8Array, WebSocket: Socket, WebJoiner: Joiner,
    socket: null, joiner: null, reconnectTimer: null,
    terminalInput: {}, inviteFromFragment: () => "fixture",
    terminalHistoryBefore: { style: {} }, terminalHistoryAfter: { style: {} },
    clearTimeout: noop, stopHeartbeat: noop, startHeartbeat: noop,
    updateAttachmentControls: noop, resetAttachmentUploads: noop, interruptComposerSubmission: noop,
    setStatus: noop, flushOutbound: noop, applyAction: noop,
    scheduleReconnect: noop, fail: (error) => failures.push(String(error)),
  });
  vm.runInContext(handlers, context, { filename: String(appPath) });
  context.connect();
  return {
    decoded, failures, sockets, context,
    async finishReadsInReverse() {
      for (const finish of pendingReads.splice(0).reverse()) {
        finish();
        await new Promise(setImmediate);
      }
    },
  };
}

test("input echo frames and control messages reach WASM in wire order", async () => {
  const h = connectionHarness();
  h.sockets[0].receiveBinary(1);
  h.sockets[0].receiveBinary(2);
  h.sockets[0].receiveControl();
  await h.finishReadsInReverse();
  assert.deepEqual(h.failures, []);
  assert.deepEqual(h.decoded, [1, 2, "control"]);
});

test("a reconnect cannot deliver old socket work to the new WASM joiner", async () => {
  const h = connectionHarness();
  const oldSocket = h.sockets[0];
  const oldCallback = oldSocket.onmessage;
  oldSocket.receiveBinary(9);
  h.context.connect();
  h.sockets[1].receiveBinary(1);
  await h.finishReadsInReverse();
  oldCallback({ data: Uint8Array.of(10).buffer });
  assert.deepEqual(h.failures, []);
  assert.deepEqual(h.decoded, [9, 1]);
});

test("decoder validation errors still reach the existing failure handler", async () => {
  const h = connectionHarness();
  h.sockets[0].receiveBinary(1);
  await h.finishReadsInReverse();
  h.sockets[0].receiveBinary(1);
  await h.finishReadsInReverse();
  assert.deepEqual(h.decoded, [1]);
  assert.deepEqual(h.failures, ["Error: sealed route sequence is stale or invalid"]);
});
