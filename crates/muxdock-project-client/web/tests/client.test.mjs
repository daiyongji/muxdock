import test from "node:test";
import assert from "node:assert/strict";
import { element, operationRecord, sessionPermissions, ProjectConnection, UnknownResultError } from "../app.js";
import { SecureChannel, createDevice, randomId } from "../crypto.js";

test("session actions respect observer, owner, exact resume-id and admin boundaries", () => {
  const session = { owner_id: "a", status: "running", controller_id: "a", native_session_id: null };
  assert.equal(sessionPermissions(session, { participant_id: "b", role: "observer" }, false).request, false);
  assert.equal(sessionPermissions(session, { participant_id: "b", role: "engineer" }, false).stop, false);
  assert.equal(sessionPermissions(session, { participant_id: "b", role: "engineer" }, false).request, true);
  assert.equal(sessionPermissions(session, { participant_id: "a", role: "engineer" }, false).stop, true);
  assert.equal(sessionPermissions({ ...session, status: "exited" }, null, true).resume, false);
  assert.equal(sessionPermissions({ ...session, status: "exited", native_session_id: "exact-id" }, null, true).resume, true);
  const controlled = { ...session, controller_connection_id: "first-tab" };
  const owner = { participant_id: "a", role: "engineer" };
  assert.equal(sessionPermissions(controlled, owner, false, "first-tab").reclaim, false);
  assert.equal(sessionPermissions(controlled, owner, false, "second-tab").reclaim, true);
});

test("operation journal preserves the original operation id without copying invite secrets", () => {
  const command = { type: "create_session", operation_id: "stable-id", project_id: "p", tool: "codex", title: "work" };
  const record = operationRecord(command, "actor", "host", "p"); command.operation_id = "new-id";
  assert.equal(record.command.operation_id, "stable-id"); assert.equal(record.key, "operation:host:actor:stable-id");
  assert.equal(Object.hasOwn(record, "participant_secret"), false);
});

test("remote display strings are text nodes and never assigned as markup", () => {
  const oldDocument = globalThis.document;
  globalThis.document = { createElement: tag => ({ tag, attributes: {}, children: [], textContent: "", addEventListener() {}, append(...children) { this.children.push(...children); }, setAttribute(name, value) { this.attributes[name] = value; }, set innerHTML(_) { throw new Error("HTML injection"); } }) };
  try {
    const node = element("span", { text: "<img src=x onerror=alert(1)>" });
    assert.equal(node.textContent, "<img src=x onerror=alert(1)>"); assert.deepEqual(node.children, []);
  } finally { globalThis.document = oldDocument; }
});

test("connection serializes encrypted requests and a timeout never retransmits a mutation", async () => {
  const previous = globalThis.WebSocket;
  const host = await createDevice(); const device = await createDevice();
  const received = []; const context = { connection_id: randomId(), host_nonce: randomId() };
  let hostChannel; let serverTail = Promise.resolve();
  class FakeSocket {
    static OPEN = 1; static CLOSING = 2;
    constructor() { this.readyState = 0; queueMicrotask(() => { this.readyState = 1; this.onopen(); }); }
    emit(value) { this.onmessage({ data: JSON.stringify(value) }); }
    send(text) {
      const frame = JSON.parse(text);
      serverTail = serverTail.then(async () => {
        if (frame.type === "join") {
          context.peer_nonce = frame.peer_nonce;
          hostChannel = await SecureChannel.create(host, frame.device_public_key, context, "host");
          this.emit({ type: "peer_ready", connection_id: context.connection_id });
          this.emit({ type: "host_hello", host_nonce: context.host_nonce });
        } else if (frame.type === "to_host") {
          const request = JSON.parse(await hostChannel.open(frame.frame)); received.push(request.command);
          if (request.command.type !== "create_session") this.emit({ type: "from_host", frame: await hostChannel.seal(JSON.stringify({ type: "response", response: { id: request.id, result: { Ok: { type: "ok" } } } })) });
        }
      });
    }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  globalThis.WebSocket = FakeSocket;
  const connection = new ProjectConnection();
  try {
    await connection.connect({ broker_url: "ws://127.0.0.1/projects/v1/ws", host_public_key: host.publicHex }, device);
    const results = await Promise.all([connection.request({ type: "list_projects" }), connection.request({ type: "get_host_status" })]);
    assert.deepEqual(results, [{ type: "ok" }, { type: "ok" }]);
    await assert.rejects(connection.request({ type: "create_session", operation_id: "one" }, 25), UnknownResultError);
    await serverTail;
    assert.equal(received.filter(command => command.type === "create_session").length, 1);
  } finally { connection.close(); globalThis.WebSocket = previous; }
});
