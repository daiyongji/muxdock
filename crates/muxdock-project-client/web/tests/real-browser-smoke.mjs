// Runs only against tools/shared-project-linux-fixture.py and its inert echo Agent.
// The credential export is read locally and never printed or embedded in screenshots.
import assert from "node:assert/strict";
import { readFile, mkdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { createHash } from "node:crypto";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { ProjectConnection } from "../app.js";
import { createDevice, inviteUrl, parseInvite } from "../crypto.js";

const exported = process.argv[2];
if (!exported) throw new Error("Supply the private disposable-fixture connection.json path.");
const fixture = JSON.parse(await readFile(exported, "utf8"));
assert.match(fixture.project_path, /^\/tmp\/muxdock-project-fixture-[^/]+\/project$/);
assert.equal(fixture.systemd, true, "Real service acceptance requires the disposable systemd fixture.");
const origin = new URL(fixture.origin);
assert.equal(origin.protocol, "http:"); assert.equal(origin.hostname, "127.0.0.1");
assert.ok(origin.port && !origin.username && !origin.password && !origin.search && !origin.hash);
const route = await parseInvite(fixture.admin_url);
assert.equal(new URL(route.broker_url).host, origin.host);
assert.equal(route.project_id, "admin");

const artifacts = process.env.ARTIFACT_DIR || join(dirname(exported), "browser");
const clients = []; const runtimeErrors = [];
let browser, admin, ownSession, project, engineerPage;
let step = "asset preflight";
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const redact = value => String(value).replace(/#invite=[^\s"']+/g, "#invite=<redacted>");
async function eventually(work, label, limit = 20000) {
  const until = Date.now() + limit;
  while (Date.now() < until) { const result = await work(); if (result) return result; await wait(150); }
  throw new Error(`Timed out: ${label}`);
}
async function connect(auth) {
  const client = new ProjectConnection(); clients.push(client);
  await client.connect(route, await createDevice());
  return { client, result: await client.request(auth) };
}
async function session() {
  const result = await admin.request({ type: "list_sessions", project_id: project.project_id });
  return result.sessions.find(item => item.session_id === ownSession.session_id);
}
async function pageIn(context) {
  const page = await context.newPage();
  page.on("pageerror", error => runtimeErrors.push(redact(error.message)));
  page.on("console", message => {
    if (/Refused to|violates the following Content Security Policy/.test(message.text())) runtimeErrors.push("CSP rejected a client action");
  });
  return page;
}

try {
  for (const name of ["index.html", "app.js", "crypto.js", "mlkem.js", "style.css"]) {
    const response = await fetch(`${origin.origin}/projects${name === "index.html" ? "" : `/${name}`}`, { cache: "no-store" });
    if (!response.ok) throw new Error(`Fixture Broker did not serve ${name}.`);
    const expected = await readFile(new URL(`../${name}`, import.meta.url));
    const actual = new Uint8Array(await response.arrayBuffer());
    if (createHash("sha256").update(actual).digest("hex") !== createHash("sha256").update(expected).digest("hex")) throw new Error(`Fixture Broker serves an older ${name}; rebuild/restart it before final browser acceptance.`);
    if (name === "index.html") assert.match(response.headers.get("content-security-policy"), /script-src 'self'/);
  }
  ({ client: admin } = await connect({ type: "admin_auth", admin_secret: route.invite_secret }));
  const status = (await admin.request({ type: "get_host_status" })).status;
  assert.equal(status.tools.find(tool => tool.tool === "claude")?.executable, fixture.project_path.replace(/\/project$/, "/fixture-agent"));
  const unique = crypto.randomUUID().slice(0, 8);
  const browserProjectPath = `${fixture.project_path}/browser-${unique}`;
  if (process.platform === "win32") await promisify(execFile)("wsl", ["-d", "Ubuntu", "--", "mkdir", "-m", "700", "--", browserProjectPath], { windowsHide: true });
  else await mkdir(browserProjectPath, { mode: 0o700 });
  project = (await admin.request({ type: "add_project", name: `浏览器验收 ${unique}`, path: browserProjectPath, allowed_tools: ["claude"], max_sessions: 3, max_sessions_per_participant: 1 })).project;

  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  browser = await chromium.launch({ headless: true, executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE });
  const adminContext = await browser.newContext({ viewport: { width: 1440, height: 1000 }, locale: "zh-CN" });
  const adminPage = await pageIn(adminContext);
  step = "browser AdminAuth and engineer invitation";
  await adminPage.goto(fixture.admin_url);
  await adminPage.getByText("已安全连接", { exact: true }).waitFor();
  assert.equal(new URL(adminPage.url()).hash, "");
  await adminPage.locator("#project-nav").getByRole("button", { name: project.name, exact: false }).click();
  await adminPage.getByRole("button", { name: "邀请协作者", exact: true }).waitFor();
  await adminPage.getByRole("button", { name: "邀请协作者", exact: true }).click();
  await adminPage.getByRole("dialog").getByRole("button", { name: "创建邀请", exact: true }).click();
  await adminPage.getByRole("heading", { name: "邀请已创建", exact: true }).waitFor();
  const engineerLink = await adminPage.getByRole("dialog").getByLabel("工程邀请链接").inputValue();
  const engineerInvite = await parseInvite(engineerLink);
  await adminPage.getByRole("button", { name: "完成", exact: true }).click();

  const engineerContext = await browser.newContext({ viewport: { width: 1440, height: 1050 }, locale: "zh-CN" });
  engineerPage = await pageIn(engineerContext);
  const title = `browser-fixture-${unique}`;
  step = "browser engineer admission and new session";
  await engineerPage.goto(engineerLink);
  await engineerPage.getByLabel("你的昵称").fill(`网页工程师-${unique}`);
  await engineerPage.getByRole("button", { name: "加入工程", exact: true }).click();
  await engineerPage.getByRole("button", { name: "＋ 新建会话", exact: true }).waitFor();
  await engineerPage.getByRole("button", { name: "＋ 新建会话", exact: true }).click();
  await engineerPage.getByLabel("任务名称（可选）").fill(title);
  await engineerPage.getByRole("button", { name: "创建会话", exact: true }).click();
  ownSession = await eventually(async () => {
    const sessions = (await admin.request({ type: "list_sessions", project_id: project.project_id })).sessions;
    return sessions.find(item => item.title === title);
  }, "browser-owned session created");
  await eventually(async () => (await session()).status === "running", "real independent runner running", 30000);
  let row = engineerPage.locator("tbody tr").filter({ hasText: title });
  await row.getByText("你（当前连接）", { exact: true }).waitFor();

  const otherTab = await pageIn(engineerContext);
  step = "same-device tab reconnect and control transfer";
  await otherTab.goto(`${origin.origin}/projects`);
  await otherTab.locator("#project-nav").getByRole("button", { name: project.name, exact: false }).click();
  const secondRow = otherTab.locator("tbody tr").filter({ hasText: title });
  await secondRow.getByText("你（另一连接）", { exact: true }).waitFor();
  step = "second tab explicitly reclaims control";
  await secondRow.getByRole("button", { name: "收回控制", exact: true }).click();
  await secondRow.getByText("你（当前连接）", { exact: true }).waitFor();
  await row.getByText("你（另一连接）", { exact: true }).waitFor();
  step = "closed controlling tab revokes its lease and refreshes the original page";
  await otherTab.close();
  await eventually(async () => (await session()).controller_id === null, "closed tab control revoked");
  await row.getByText("无人操作", { exact: true }).waitFor();
  step = "original page explicitly reclaims after observing the new generation";
  await row.getByRole("button", { name: "收回控制", exact: true }).click();
  await row.getByText("你（当前连接）", { exact: true }).waitFor();

  const helper = await connect({ type: "join_project", project_id: project.project_id, nickname: `协助设备-${unique}`, invite_secret: engineerInvite.invite_secret });
  step = "browser grants helper control";
  let current = await session();
  await helper.client.request({ type: "request_control", session_id: current.session_id, run_id: current.run_id });
  await engineerPage.getByRole("button", { name: "同意控制", exact: true }).click();
  await eventually(async () => (await session()).controller_id === helper.result.participant.participant_id, "browser approved exact helper control");
  helper.client.close();
  await eventually(async () => (await session()).controller_id === null, "closed helper lease revoked");

  const observerInvite = await admin.request({ type: "create_invite", project_id: project.project_id, role: "observer", expires_at_ms: Date.now() + 600000, uses: 1 });
  step = "browser observer admission and permissions";
  const observerContext = await browser.newContext({ viewport: { width: 1440, height: 1000 }, locale: "zh-CN" });
  const observerPage = await pageIn(observerContext);
  await observerPage.goto(inviteUrl({ ...route, project_id: project.project_id, invite_secret: observerInvite.invite_secret }, `${origin.origin}/projects`));
  await observerPage.getByLabel("你的昵称").fill(`网页观察者-${unique}`);
  await observerPage.getByRole("button", { name: "加入工程", exact: true }).click();
  await observerPage.getByText(title, { exact: true }).waitFor();
  assert.equal(await observerPage.getByRole("button", { name: "＋ 新建会话", exact: true }).count(), 0);
  assert.equal(await observerPage.getByRole("button", { name: "申请控制", exact: true }).count(), 0);

  await row.getByRole("button", { name: "重命名", exact: true }).click();
  step = "browser rename and screenshots";
  const renamed = `已验证浏览器管理-${unique}`;
  await engineerPage.getByLabel("会话名称").fill(renamed);
  await engineerPage.getByRole("dialog").getByRole("button", { name: "保存", exact: true }).click();
  row = engineerPage.locator("tbody tr").filter({ hasText: renamed });
  await row.waitFor();
  await mkdir(artifacts, { recursive: true });
  await engineerPage.screenshot({ path: join(artifacts, "real-engineer.png"), fullPage: true });
  await adminPage.screenshot({ path: join(artifacts, "real-admin.png"), fullPage: true });
  await observerPage.screenshot({ path: join(artifacts, "real-observer.png"), fullPage: true });
  await engineerPage.setViewportSize({ width: 390, height: 844 });
  await engineerPage.screenshot({ path: join(artifacts, "real-mobile.png"), fullPage: true });
  await engineerPage.setViewportSize({ width: 1440, height: 1050 });
  step = "browser stops its own runner";
  await row.getByRole("button", { name: "停止", exact: true }).click();
  await engineerPage.getByRole("dialog").getByRole("button", { name: "停止会话", exact: true }).click();
  await eventually(async () => (await session()).status === "exited", "browser stop recorded actual runner exit", 30000);
  step = "browser archives its own ended session";
  await row.getByRole("button", { name: "归档", exact: true }).click();
  await eventually(async () => (await session()).status === "archived", "browser archive");
  assert.deepEqual(runtimeErrors, []);
  process.stdout.write("Real Linux Broker/Host/systemd runner browser acceptance passed: admin invitation, engineer session, same-device connection control, grant, observer, rename, stop, archive and strict CSP.\n");
} catch (error) {
  process.stderr.write(`Real browser fixture failed during ${step}: ${redact(error?.message || error)}\n`);
  const notice = await engineerPage?.locator("#notice").textContent().catch(() => null);
  const current = ownSession && admin?.ready ? await session().catch(() => null) : null;
  await mkdir(artifacts, { recursive: true });
  await writeFile(join(artifacts, "failure.json"), JSON.stringify({ step, notice, session: current }, null, 2));
  process.exitCode = 1;
} finally {
  if (ownSession && admin?.ready) {
    const current = await session().catch(() => null);
    if (current && ["starting", "running", "interrupted"].includes(current.status)) {
      await admin.request({ type: "stop_session", session_id: current.session_id, run_id: current.run_id, operation_id: crypto.randomUUID() }).catch(() => {});
    }
  }
  await browser?.close();
  for (const client of clients) client.close();
}
