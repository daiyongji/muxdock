// Browser UI acceptance against an encrypted, in-process fixture Host.
// Set PLAYWRIGHT_MODULE to an installed Playwright module URL when not local.
// This never launches a real Agent or connects to a production relay.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { readFile, mkdir } from "node:fs/promises";
import { join } from "node:path";
import { createDevice, SecureChannel, randomId, inviteUrl, parseInvite } from "../crypto.js";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const assets = new URL("../", import.meta.url);
const server = createServer(async (request, response) => {
  const names = { "/projects": ["index.html", "text/html"], "/projects/style.css": ["style.css", "text/css"], "/projects/app.js": ["app.js", "text/javascript"], "/projects/crypto.js": ["crypto.js", "text/javascript"], "/projects/mlkem.js": ["mlkem.js", "text/javascript"] };
  const asset = names[request.url];
  if (!asset) { response.writeHead(404).end(); return; }
  response.writeHead(200, { "content-type": `${asset[1]}; charset=utf-8`,
    "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self' wss: ws://127.0.0.1:* ws://localhost:*; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'" }); response.end(await readFile(new URL(asset[0], assets)));
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const origin = `http://127.0.0.1:${server.address().port}`;
const host = await createDevice();
const adminSecret = "aa".repeat(32), inviteSecret = "bb".repeat(32), memberSecret = "cc".repeat(32);
const route = { version: 1, broker_url: origin.replace("http:", "ws:") + "/projects/v1/ws", host_public_key: host.publicHex, project_id: "p1", invite_secret: inviteSecret };
const projects = [{ project_id: "p1", name: "MuxDock 工作空间", path: "/srv/projects/muxdock", allowed_tools: ["claude", "codex", "open_code"], max_sessions: 12, max_sessions_per_participant: 4, draining: false }];
const members = [{ participant_id: "lin", project_id: "p1", nickname: "小林", role: "engineer", revoked: false }, { participant_id: "zhou", project_id: "p1", nickname: "小周", role: "engineer", revoked: false }];
const sessions = [
  { session_id: "s1", title: "完善共享工程的会话管理", tool: "claude", owner_id: "lin", status: "running", native_session_id: "native-1" },
  { session_id: "s2", title: "修复侧边栏布局与窄窗口交互", tool: "codex", owner_id: "zhou", status: "running", native_session_id: "native-2" },
  { session_id: "s3", title: "整理服务部署文档", tool: "open_code", owner_id: "lin", status: "exited", native_session_id: "native-3" },
].map((session, index) => ({ ...session, project_id: "p1", run_id: `run-${index}`, controller_id: session.owner_id, controller_connection_id: `other-connection-${index}`, control_generation: 1, cols: 120, rows: 36, created_at_ms: Date.now() - (index + 1) * 900000 }));
const invites = []; const operations = new Map(); const seen = [];
let dropNextCreate = false, admittedDevice = null;
const status = { host_id: "fixture", version: "0.1.14", draining: false, tools: Object.keys({ claude: 1, codex: 1, open_code: 1 }).map(tool => ({ tool, installed: true, executable: null, detail: "已配置，可新建会话" })) };
const browser = await chromium.launch({ headless: true, executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE });
const errors = [];

async function browserContext() {
  const context = await browser.newContext({ viewport: { width: 1440, height: 1050 }, locale: "zh-CN" });
  await context.routeWebSocket(`${origin.replace("http:", "ws:")}/projects/v1/ws`, socket => {
    let channel; let mode = ""; let peerPublic; let tail = Promise.resolve();
    socket.onMessage(text => {
      tail = tail.then(async () => {
        const envelope = JSON.parse(text);
        if (envelope.type === "join") {
          peerPublic = envelope.device_public_key;
          const binding = { connection_id: randomId(), peer_nonce: envelope.peer_nonce, host_nonce: randomId() };
          channel = await SecureChannel.create(host, peerPublic, binding, "host");
          socket.send(JSON.stringify({ type: "peer_ready", connection_id: binding.connection_id }));
          socket.send(JSON.stringify({ type: "host_hello", host_nonce: binding.host_nonce })); return;
        }
        if (envelope.type === "ping") { socket.send(JSON.stringify({ type: "pong" })); return; }
        const request = JSON.parse(await channel.open(envelope.frame)); const command = request.command;
        seen.push(command.type);
        let result = { type: "ok" }, error = null;
        if (command.type === "admin_auth") { assert.equal(command.admin_secret, adminSecret); mode = "admin"; result = { type: "admin_authenticated" }; }
        else if (command.type === "join_project" || command.type === "reconnect") {
          mode = "member";
          if (command.type === "join_project") admittedDevice = peerPublic;
          else { assert.equal(peerPublic, admittedDevice, "reconnect must use the persisted device key"); assert.equal(command.participant_secret, memberSecret); }
          let member = members.find(item => item.participant_id === "guest");
          if (!member) { member = { participant_id: "guest", project_id: "p1", nickname: command.nickname, role: "engineer", revoked: false }; members.push(member); }
          result = { type: "authenticated", participant: member, participant_secret: memberSecret };
        } else {
          assert.ok(mode, "no command before auth");
          if (command.type === "list_projects") result = { type: "projects", projects };
          if (command.type === "get_host_status") result = { type: "host_status", status };
          if (command.type === "list_sessions") result = { type: "sessions", sessions: sessions.filter(session => session.project_id === command.project_id) };
          if (command.type === "list_participants") result = { type: "participants", participants: members };
          if (command.type === "list_invites") result = { type: "invites", invites };
          if (command.type === "create_invite") {
            const invite = { invite_id: randomId(16), project_id: command.project_id, role: command.role, expires_at_ms: command.expires_at_ms, remaining_uses: command.uses, revoked: false };
            invites.push(invite); result = { type: "invite_created", invite, invite_secret: inviteSecret };
          }
          if (command.type === "create_session") {
            if (operations.has(command.operation_id)) result = operations.get(command.operation_id);
            else {
              const session = { ...sessions[0], session_id: randomId(16), run_id: randomId(16), title: command.title, tool: command.tool, owner_id: mode === "admin" ? "admin-fixture" : "guest", created_at_ms: Date.now() };
              sessions.push(session); result = { type: "session", session }; operations.set(command.operation_id, result);
            }
            if (dropNextCreate) { dropNextCreate = false; socket.close({ code: 1011, reason: "fixture disconnect after commit" }); return; }
          }
          if (command.type === "get_operation") { if (operations.has(command.operation_id)) result = operations.get(command.operation_id); else error = { code: "not_found", message: "not recorded" }; }
          if (command.type === "set_draining") status.draining = command.draining;
          if (command.type === "rename_session") { const session = sessions.find(item => item.session_id === command.session_id); session.title = command.title; result = { type: "session", session }; operations.set(command.operation_id, result); }
        }
        socket.send(JSON.stringify({ type: "from_host", frame: await channel.seal(JSON.stringify({ type: "response", response: { id: request.id, result: error ? { Err: error } : { Ok: result } } })) }));
      }).catch(error => errors.push(error));
    });
  });
  const page = await context.newPage(); page.on("pageerror", error => errors.push(error));
  page.on("console", message => { if (/Refused to|violates the following Content Security Policy/.test(message.text())) errors.push(new Error("Browser CSP blocked a client operation")); });
  return { context, page };
}

try {
  const admin = await browserContext();
  await admin.page.goto(inviteUrl({ ...route, project_id: "admin", invite_secret: adminSecret }, `${origin}/projects`));
  await admin.page.getByText("已安全连接", { exact: true }).waitFor();
  assert.equal(new URL(admin.page.url()).hash, "");
  const persistedAdmin = await admin.page.evaluate(async secret => {
    const database = await new Promise(resolve => { const request = indexedDB.open("muxdock-shared-projects-v1", 1); request.onsuccess = () => resolve(request.result); });
    const values = await new Promise(resolve => { const request = database.transaction("state").objectStore("state").getAll(); request.onsuccess = () => resolve(request.result); });
    database.close();
    return { secretFound: JSON.stringify(values).includes(secret), extractable: values.find(value => value.privateKey)?.privateKey.extractable };
  }, adminSecret);
  assert.equal(persistedAdmin.secretFound, false); assert.equal(persistedAdmin.extractable, false);
  await admin.page.locator("#project-nav").getByRole("button", { name: "MuxDock 工作空间" }).click();
  await admin.page.getByText("完善共享工程的会话管理", { exact: true }).waitFor();
  if (process.env.ARTIFACT_DIR) { await mkdir(process.env.ARTIFACT_DIR, { recursive: true }); await admin.page.screenshot({ path: join(process.env.ARTIFACT_DIR, "admin-sessions.png"), fullPage: true }); }
  await admin.page.getByRole("button", { name: "邀请协作者", exact: true }).click();
  await admin.page.getByRole("dialog").getByRole("button", { name: "创建邀请", exact: true }).click();
  await admin.page.getByRole("heading", { name: "邀请已创建" }).waitFor();
  const generatedInvite = await admin.page.getByRole("dialog").getByLabel("工程邀请链接").inputValue();
  assert.equal((await parseInvite(generatedInvite)).project_id, "p1");
  await admin.page.getByRole("button", { name: "完成", exact: true }).click();
  await admin.page.getByRole("tab", { name: "主机", exact: true }).click();
  await admin.page.getByRole("button", { name: "暂停新建", exact: true }).click();
  await admin.page.getByRole("button", { name: "恢复新建", exact: true }).waitFor();
  await admin.page.getByRole("button", { name: "恢复新建", exact: true }).click();

  const guest = await browserContext();
  await guest.page.goto(generatedInvite);
  await guest.page.getByLabel("你的昵称").fill("远程工程师");
  await guest.page.getByRole("button", { name: "加入工程", exact: true }).click();
  await guest.page.getByText("已安全连接", { exact: true }).waitFor();
  await guest.page.getByRole("button", { name: "＋ 新建会话", exact: true }).click();
  await guest.page.getByLabel("任务名称（可选）").fill("新增设备重连测试");
  await guest.page.getByRole("button", { name: "创建会话", exact: true }).click();
  await guest.page.getByText("新增设备重连测试", { exact: true }).waitFor();
  const joinCount = seen.filter(type => type === "join_project").length;
  await guest.page.reload();
  await guest.page.locator("#project-nav").getByRole("button", { name: "MuxDock 工作空间" }).click();
  await guest.page.getByText("新增设备重连测试", { exact: true }).waitFor();
  assert.equal(seen.filter(type => type === "join_project").length, joinCount);
  assert.ok(seen.includes("reconnect"));
  const countBefore = seen.filter(type => type === "create_session").length;
  dropNextCreate = true;
  await guest.page.getByRole("button", { name: "＋ 新建会话", exact: true }).click();
  await guest.page.getByLabel("任务名称（可选）").fill("断线时只创建一次");
  await guest.page.getByRole("button", { name: "创建会话", exact: true }).click();
  await guest.page.getByText("有一项操作尚未确认结果", { exact: true }).waitFor();
  await guest.page.getByRole("dialog").getByRole("alert").filter({ hasText: "结果尚未确认" }).waitFor();
  await guest.page.getByRole("dialog").getByRole("button", { name: "取消", exact: true }).click();
  await guest.page.getByText("已安全连接", { exact: true }).waitFor();
  await guest.page.getByRole("button", { name: "核对操作结果", exact: true }).click();
  await guest.page.getByText("主机已确认原操作结果，列表已更新。", { exact: true }).waitFor();
  assert.equal(seen.filter(type => type === "create_session").length, countBefore + 1);
  if (process.env.ARTIFACT_DIR) { await guest.page.screenshot({ path: join(process.env.ARTIFACT_DIR, "engineer-sessions.png"), fullPage: true }); await guest.page.setViewportSize({ width: 390, height: 844 }); await guest.page.screenshot({ path: join(process.env.ARTIFACT_DIR, "mobile.png"), fullPage: true }); }
  assert.deepEqual(errors, []);
  process.stdout.write("Browser encrypted admin/member flows, invitation, maintenance, reconnect and ambiguous-operation recovery passed.\n");
} finally { await browser.close(); await new Promise(resolve => server.close(resolve)); }
