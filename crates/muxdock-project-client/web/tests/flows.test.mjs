import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { DeviceStore, SecureChannel, createDevice, hostId, randomId } from "../crypto.js";

// Exercise the shipped functions and event handlers, not a duplicate state machine.
// Only the relative import and test exports change; no production statements do.
// An optional source override allows temporary pre-fix/mutation copies to prove red.
const appUrl = process.env.MUXDOCK_WEB_FLOW_APP
  ? pathToFileURL(process.env.MUXDOCK_WEB_FLOW_APP) : new URL("../app.js", import.meta.url);
const source = await readFile(appUrl, "utf8");
const cryptoUrl = new URL("../crypto.js", import.meta.url).href;
let moduleNumber = 0;
const [hostA, hostB, device] = await Promise.all([createDevice(), createDevice(), createDevice()]);
const routeA = { version: 1, broker_url: "wss://a.invalid/projects/v1/ws", host_public_key: hostA.publicHex, project_id: "admin" };
const routeB = { version: 1, broker_url: "wss://b.invalid/projects/v1/ws", host_public_key: hostB.publicHex, project_id: "project-b" };
const project = { project_id: "project-b", name: "Fixture project", path: "/fixture", allowed_tools: ["codex"], max_sessions: 12, max_sessions_per_participant: 3, draining: false };
const owner = { participant_id: "owner", project_id: project.project_id, nickname: "Owner", role: "engineer", revoked: false };
const guest = { ...owner, participant_id: "guest", nickname: "Guest" };
const hostStatus = { version: "fixture", draining: false, tools: [] };
const flush = () => new Promise(resolve => setImmediate(resolve));

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

class NodeFixture {
  constructor(tag = "div") {
    this.tag = tag; this.childNodes = []; this.listeners = new Map();
    this.textContent = ""; this.hidden = false; this.disabled = false; this.value = "";
    this.className = ""; this.isConnected = true; this.focused = false;
  }
  append(...children) { this.childNodes.push(...children); }
  replaceChildren(...children) { this.childNodes = children; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(name, callback) { this.listeners.set(name, callback); }
  focus() { this.focused = true; }
  querySelector(tag) { return descendants(this).find(node => node.tag === tag); }
  async dispatch(name) {
    await this.listeners.get(name)?.({ currentTarget: this, preventDefault() {} });
    // The production button wrapper starts its action in a promise microtask.
    await flush();
  }
}

function descendants(node) {
  return node.childNodes.flatMap(child => child instanceof NodeFixture ? [child, ...descendants(child)] : []);
}

function replaceGlobal(t, name, value) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  t.after(() => previous ? Object.defineProperty(globalThis, name, previous) : delete globalThis[name]);
}

async function fixture(t) {
  assert.equal(typeof document, "undefined", "import must not auto-start the page");
  const instrumented = source.replace('"./crypto.js"', JSON.stringify(cryptoUrl)) +
    `\nexport { state, establish, acceptInvite, initialize, render, mutate };\n// fixture ${++moduleNumber}\n`;
  const app = await import(`data:text/javascript;base64,${Buffer.from(instrumented).toString("base64")}`);
  const nodes = new Map();
  const documentFixture = {
    visibilityState: "visible",
    createElement: tag => new NodeFixture(tag),
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, new NodeFixture());
      return nodes.get(id);
    },
  };
  replaceGlobal(t, "document", documentFixture);
  // A missing mock must fail locally, never contact a real relay or Host.
  replaceGlobal(t, "WebSocket", class { constructor() { throw new Error("Unexpected network access in flow test"); } });
  const values = new Map();
  const store = {
    async device() { return device; },
    async get(key) { return values.get(key); },
    async put(key, value) { values.set(key, structuredClone(value)); },
    async remove(key) { values.delete(key); },
    async all() { return [...values.values()]; },
  };
  app.state.store = store; app.state.identity = device; app.state.adminActor = "admin-fixture";
  t.after(() => {
    clearTimeout(app.state.refreshTimer); clearTimeout(app.state.reconnectTimer);
    app.state.automatic = false; app.state.connection?.close();
  });
  return { app, store, values, node: id => documentFixture.getElementById(id) };
}

function mockTransport(t, app, request, connect = async () => {}) {
  const connections = [];
  t.mock.method(app.ProjectConnection.prototype, "connect", async function(route) {
    this.fixtureRoute = route; connections.push(this);
    await connect.call(this, route); this.ready = true;
  });
  t.mock.method(app.ProjectConnection.prototype, "request", function(command) {
    return request.call(this, command);
  });
  return connections;
}

function readResult(command, sessions = []) {
  if (command.type === "list_projects") return { type: "projects", projects: [project] };
  if (command.type === "get_host_status") return { type: "host_status", status: hostStatus };
  if (command.type === "list_sessions") return { type: "sessions", sessions };
  if (command.type === "list_participants") return { type: "participants", participants: [owner, guest] };
  if (command.type === "list_invites") return { type: "invites", invites: [] };
  throw new Error(`Unexpected fixture request: ${command.type}`);
}

test("overlapping Host hashes never send an old admin credential to the newly selected Host", { timeout: 5000 }, async t => {
  const { app } = await fixture(t);
  const enteredA = deferred(), enteredB = deferred(), releaseA = deferred(), releaseB = deferred();
  const digest = crypto.subtle.digest.bind(crypto.subtle);
  t.mock.method(crypto.subtle, "digest", async (algorithm, bytes) => {
    const key = Buffer.from(bytes).toString("hex");
    if (key === hostA.publicHex) { enteredA.resolve(); await releaseA.promise; }
    if (key === hostB.publicHex) { enteredB.resolve(); await releaseB.promise; }
    return digest(algorithm, bytes);
  });
  const sent = [];
  const probeFinished = new Error("Fixture request captured");
  mockTransport(t, app, async function(command) {
    sent.push({ broker: this.fixtureRoute.broker_url, command }); throw probeFinished;
  });
  const first = app.establish(routeA, { type: "admin_auth", admin_secret: "SYNTHETIC-ADMIN-A" }).catch(error => error);
  await enteredA.promise;
  const second = app.establish(routeB, { type: "reconnect", project_id: routeB.project_id, participant_secret: "SYNTHETIC-MEMBER-B" }).catch(error => error);
  await enteredB.promise;
  releaseA.resolve(); await first;
  releaseB.resolve(); await second;
  assert.deepEqual(sent, [{ broker: routeB.broker_url, command: { type: "reconnect", project_id: routeB.project_id, participant_secret: "SYNTHETIC-MEMBER-B" } }]);
});

test("a superseded handshake cannot authenticate and a late old auth response cannot replace the current identity", { timeout: 5000 }, async t => {
  for (const delayedStage of ["connect", "authentication"]) {
    await t.test(delayedStage, async t => {
      const { app } = await fixture(t);
      const entered = deferred(), release = deferred();
      const sent = [];
      const connections = mockTransport(t, app, async function(command) {
        sent.push({ broker: this.fixtureRoute.broker_url, command });
        if (command.type === "admin_auth") { entered.resolve(); await release.promise; return { type: "admin_authenticated" }; }
        if (command.type === "reconnect") return { type: "authenticated", participant: owner, participant_secret: "SYNTHETIC-MEMBER-B" };
        return readResult(command);
      }, async function(route) {
        if (route.broker_url === routeA.broker_url && delayedStage === "connect") { entered.resolve(); await release.promise; }
      });
      const first = app.establish(routeA, { type: "admin_auth", admin_secret: "SYNTHETIC-ADMIN-A" });
      await entered.promise;
      await app.establish(routeB, { type: "reconnect", project_id: routeB.project_id, participant_secret: "SYNTHETIC-MEMBER-B" });
      release.resolve(); await first;
      assert.equal(app.state.admin, false); assert.equal(app.state.participant.participant_id, owner.participant_id);
      assert.equal(app.state.route.broker_url, routeB.broker_url); assert.equal(connections[0].closed, true);
      assert.equal(sent.filter(item => item.command.type === "admin_auth").length, delayedStage === "connect" ? 0 : 1);
      // An already-decrypting event from the previous connection is also stale.
      connections[0].onEvent({ type: "access_revoked", project_id: project.project_id });
      assert.equal(app.state.authenticated, true); assert.equal(app.state.connection.closed, false);
    });
  }
});

async function expiredMembershipFixture(t) {
  const result = await fixture(t);
  const { app, store, node } = result;
  const host = await hostId(hostB.publicHex);
  const membership = { kind: "membership", key: `membership:${host}:${project.project_id}`, host,
    project_id: project.project_id, route: routeB, participant: owner, participant_secret: "SYNTHETIC-EXPIRED" };
  await store.put(membership.key, membership);
  replaceGlobal(t, "location", { hash: "", href: "https://fixture.invalid/projects", origin: "https://fixture.invalid", pathname: "/projects", search: "" });
  replaceGlobal(t, "isSecureContext", true);
  t.mock.method(DeviceStore, "open", async () => store);
  t.mock.method(globalThis, "setInterval", () => 0);
  node("nickname-form").hidden = true;
  node("nickname-form").append(new NodeFixture("button"));
  await app.initialize();
  return { ...result, membership, invite: { ...routeB, invite_secret: "SYNTHETIC-NEW-INVITE" } };
}

test("a new invite replaces explicitly expired credentials only after the user's nickname submission", { timeout: 5000 }, async t => {
  const { app, values, node, membership, invite } = await expiredMembershipFixture(t);
  const sent = [];
  mockTransport(t, app, async command => {
    sent.push(command);
    if (command.type === "reconnect") throw new app.ApiFailure({ code: "unauthorized" });
    if (command.type === "join_project") return { type: "authenticated", participant: owner, participant_secret: "SYNTHETIC-RENEWED" };
    return readResult(command);
  });
  await app.acceptInvite(invite);
  assert.equal(values.has(membership.key), false);
  assert.equal(node("nickname-form").hidden, false); assert.equal(node("nickname").focused, true);
  assert.equal(app.state.pendingInvite, invite);
  assert.deepEqual(sent.map(command => command.type), ["reconnect"], "an invalid reconnect must not silently spend the new invite");
  node("nickname").value = "Renewed owner";
  await node("nickname-form").dispatch("submit");
  assert.deepEqual(sent.find(command => command.type === "join_project"), {
    type: "join_project", project_id: project.project_id, nickname: "Renewed owner", invite_secret: invite.invite_secret,
  });
  assert.equal(values.get(membership.key).participant_secret, "SYNTHETIC-RENEWED");
  assert.equal(app.state.authenticated, true);
});

test("a timeout or forbidden reconnect preserves membership and never redeems the new invite", { timeout: 5000 }, async t => {
  for (const failure of ["unknown", "forbidden"]) {
    await t.test(failure, async t => {
      const { app, values, node, membership, invite } = await expiredMembershipFixture(t);
      const error = failure === "unknown" ? new app.UnknownResultError() : new app.ApiFailure({ code: "forbidden" });
      const sent = [];
      mockTransport(t, app, async command => { sent.push(command); throw error; });
      await assert.rejects(app.acceptInvite(invite), candidate => candidate === error);
      assert.equal(values.get(membership.key).participant_secret, membership.participant_secret);
      assert.equal(node("nickname-form").hidden, true);
      assert.deepEqual(sent.map(command => command.type), ["reconnect"]);
    });
  }
});

test("the rendered Grant action preserves a failed request and removes it only after successful approval", { timeout: 5000 }, async t => {
  const { app, node } = await fixture(t);
  const session = { session_id: "session", project_id: project.project_id, run_id: "run", owner_id: owner.participant_id,
    controller_id: owner.participant_id, controller_connection_id: "another-connection", control_generation: 7,
    status: "running", title: "Fixture session", tool: "codex", created_at_ms: 0, native_session_id: null };
  const requestKey = `${session.session_id}:${guest.participant_id}`;
  const grants = []; let failure = true;
  mockTransport(t, app, async command => {
    if (command.type === "grant_control") {
      grants.push(command);
      if (failure) throw new app.ApiFailure({ code: "conflict" });
      return { type: "ok" };
    }
    return readResult(command, [session]);
  });
  const connection = new app.ProjectConnection(); connection.ready = true;
  Object.assign(app.state, { connection, authenticated: true, participant: owner, projectId: project.project_id,
    projects: [project], sessions: [session], participants: [owner, guest], hostStatus });
  app.state.requests.set(requestKey, { session_id: session.session_id, run_id: session.run_id, participant_id: guest.participant_id });
  const grantButton = () => descendants(node("content")).find(item => item.tag === "button" && item.textContent === "同意控制");
  app.render(); await grantButton().dispatch("click");
  assert.equal(app.state.requests.has(requestKey), true);
  assert.ok(grantButton(), "the owner can retry after refreshing the control generation");
  clearTimeout(app.state.refreshTimer);
  failure = false; session.control_generation = 8;
  app.render(); await grantButton().dispatch("click");
  assert.equal(app.state.requests.has(requestKey), false);
  assert.deepEqual(grants.map(command => command.control_generation), [7, 8]);
});

test("a mutation waiting for its journal write never moves to a replacement connection", { timeout: 5000 }, async t => {
  const { app, store, values } = await fixture(t);
  const entered = deferred(), release = deferred();
  const put = store.put.bind(store);
  t.mock.method(store, "put", async (key, value) => { await put(key, value); entered.resolve(); await release.promise; });
  const sent = [];
  const connection = new app.ProjectConnection(); connection.ready = true;
  const replacement = new app.ProjectConnection(); replacement.ready = true;
  t.mock.method(app.ProjectConnection.prototype, "request", async function(command) {
    if (command.type !== "create_session") return readResult(command);
    sent.push({ connection: this, command }); return { type: "ok" };
  });
  Object.assign(app.state, { connection, authenticated: true, participant: owner, host: "host-a", projectId: project.project_id, projects: [project], hostStatus });
  const command = { type: "create_session", operation_id: "original-operation", project_id: project.project_id, tool: "codex", title: "Fixture", cols: 120, rows: 36 };
  const mutation = app.mutate(command);
  await entered.promise; app.state.connection = replacement; app.state.host = "host-b";
  release.resolve(); await mutation;
  assert.deepEqual(sent, []);
  assert.equal(values.size, 1, "retain the uncertain journal instead of inviting a blind duplicate");
  assert.equal([...values.values()][0].host, "host-a");
});

test("a remote close during key derivation cannot resurrect the channel or start a heartbeat", { timeout: 5000 }, async t => {
  const { app } = await fixture(t);
  const entered = deferred(), release = deferred();
  let socket, heartbeats = 0;
  class SocketFixture {
    static OPEN = 1; static CLOSING = 2;
    constructor() { socket = this; this.readyState = 0; queueMicrotask(() => { this.readyState = 1; this.onopen(); }); }
    send(text) {
      if (JSON.parse(text).type !== "join") return;
      this.onmessage({ data: JSON.stringify({ type: "peer_ready", connection_id: randomId() }) });
      this.onmessage({ data: JSON.stringify({ type: "host_hello", host_nonce: randomId() }) });
    }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  replaceGlobal(t, "WebSocket", SocketFixture);
  t.mock.method(SecureChannel, "create", async () => { entered.resolve(); await release.promise; return {}; });
  t.mock.method(globalThis, "setInterval", () => { heartbeats++; return 0; });
  const connection = new app.ProjectConnection();
  t.after(() => connection.close());
  const result = connection.connect(routeB, device).catch(error => error);
  await entered.promise; socket.close(); await result;
  release.resolve(); await connection.receiveTail;
  assert.equal(connection.ready, false); assert.equal(heartbeats, 0);
});
