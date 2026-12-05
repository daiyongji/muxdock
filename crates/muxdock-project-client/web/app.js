import { DeviceStore, SecureChannel, BoundedFrameAssembler, FRAME_MAX_BYTES, hex, hostId, hybridNonce, inviteUrl, offersHybrid, parseInvite, randomId, unhex } from "./crypto.js";

const TOOL_NAMES = { claude: "Claude Code", codex: "Codex", open_code: "OpenCode" };
const STATUS_NAMES = { starting: "启动中", running: "运行中", exited: "已结束", interrupted: "中断 / 待确认", archived: "已归档" };
const ERROR_NAMES = { unauthorized: "身份已失效，请重新加入工程。", forbidden: "你没有执行此操作的权限。", not_found: "未找到对应记录。", conflict: "会话状态已变化，请刷新后重试。", invalid_request: "请检查填写的内容。", quota_exceeded: "工程或个人会话数量已达上限。", draining: "主机正在维护，暂时不能新建会话。", tool_unavailable: "该工具暂不可用，请联系管理员。", unavailable: "主机暂不可用，请稍后重新连接。", internal: "主机未能完成操作，请查看服务日志。" };
const RUNNING = new Set(["starting", "running"]);

export class UnknownResultError extends Error {
  constructor() { super("连接中断或响应超时，操作结果尚未确认。请先核对结果，避免重复新建会话。"); this.name = "UnknownResultError"; }
}

export class ApiFailure extends Error {
  constructor(error) { super(ERROR_NAMES[error.code] || "操作未完成，请稍后重试。"); this.code = error.code; }
}

// Lifecycle commands keep the same operation ID until their result is known.
export function operationRecord(command, actor, host, projectId) {
  return { kind: "operation", key: `operation:${host}:${actor}:${command.operation_id}`, actor,
    host, project_id: projectId, command: structuredClone(command), created_at: Date.now() };
}

export function sessionPermissions(session, participant, admin, connectionId = null) {
  const own = Boolean(participant && session.owner_id === participant.participant_id);
  const manage = own || admin;
  const active = RUNNING.has(session.status);
  return { manage, rename: manage && session.status !== "archived", stop: manage && active,
    resume: manage && ["exited", "interrupted", "archived"].includes(session.status) && Boolean(session.native_session_id),
    archive: manage && !active && session.status !== "archived",
    request: active && !manage && participant?.role === "engineer" && session.controller_id !== participant.participant_id,
    reclaim: manage && active && !(session.controller_id === participant?.participant_id && connectionId && session.controller_connection_id === connectionId) };
}

export class ProjectConnection {
  constructor({ onEvent = () => {}, onState = () => {} } = {}) {
    this.onEvent = onEvent; this.onState = onState; this.pending = new Map();
    this.sendTail = Promise.resolve(); this.receiveTail = Promise.resolve(); this.ready = false; this.connectionId = null; this.closed = false;
    this.assembler = new BoundedFrameAssembler(); this.queuedReceiveBytes = 0;
  }

  async connect(route, identity) {
    const routingId = await hostId(route.host_public_key);
    if (this.closed) throw new Error("连接已取消。");
    const peerNonce = hybridNonce();
    this.socket = new WebSocket(route.broker_url);
    this.onState("connecting");
    return new Promise((resolve, reject) => {
      let connectionId = null;
      let helloSeen = false;
      let awaitingOffer = false;
      let completed = false;
      const timeout = setTimeout(() => fail(new Error("主机连接超时，请确认服务器在线。")), 15000);
      const fail = error => {
        if (!completed) { completed = true; clearTimeout(timeout); reject(error); }
        this.close();
      };
      const finish = () => {
        this.ready = true; completed = true; clearTimeout(timeout);
        this.heartbeat = setInterval(() => {
          if (this.socket.readyState === WebSocket.OPEN) this.socket.send(JSON.stringify({ type: "ping" }));
        }, 20000);
        this.onState("authenticating"); resolve();
      };
      this.socket.onopen = () => this.socket.send(JSON.stringify({ type: "join", version: 1,
        host_id: routingId, device_public_key: identity.publicHex, peer_nonce: peerNonce }));
      this.socket.onmessage = message => {
        if (this.closed) return;
        if (typeof message.data !== "string" || message.data.length > FRAME_MAX_BYTES) { fail(new Error("收到异常大小的连接消息。")); return; }
        const bytes = new TextEncoder().encode(message.data).length;
        if (bytes > FRAME_MAX_BYTES || this.queuedReceiveBytes + bytes > FRAME_MAX_BYTES * 2) { fail(new Error("接收队列已满，请重新连接。")); return; }
        this.queuedReceiveBytes += bytes;
        this.receiveTail = this.receiveTail.then(async () => {
          if (this.closed) return;
          const envelope = JSON.parse(message.data);
          if (envelope.type === "peer_ready") {
            if (connectionId || helloSeen) throw new Error("连接握手顺序不正确。");
            unhex(envelope.connection_id, 32); connectionId = envelope.connection_id; this.connectionId = connectionId;
          } else if (envelope.type === "host_hello") {
            if (!connectionId || helloSeen) throw new Error("主机身份握手顺序不正确。");
            helloSeen = true;
            this.channel = await SecureChannel.create(identity, route.host_public_key,
              { connection_id: connectionId, peer_nonce: peerNonce, host_nonce: envelope.host_nonce });
            if (this.closed) throw new Error("连接已取消。");
            // A Host that tagged its nonce sends its hybrid offer next (ADR-0271).
            if (offersHybrid(envelope.host_nonce)) { awaitingOffer = true; return; }
            finish();
          } else if (awaitingOffer) {
            if (envelope.type !== "from_host") throw new Error("主机没有完成安全升级。");
            const answer = await this.channel.acceptHybridOffer(envelope.frame);
            if (this.closed) throw new Error("连接已取消。");
            this.socket.send(JSON.stringify({ type: "to_host", frame: answer }));
            awaitingOffer = false;
            finish();
          } else if (envelope.type === "from_host" || envelope.type === "from_host_chunk") {
            if (!this.ready || !this.channel) throw new Error("主机尚未完成安全连接。");
            if (envelope.type === "from_host" && this.assembler.isPending) throw new Error("消息分片被其他消息打断。");
            const frame = envelope.type === "from_host" ? envelope.frame : this.assembler.push(envelope);
            if (!frame) return;
            const payload = JSON.parse(await this.channel.open(frame));
            if (this.closed) return;
            if (payload.type === "response") this.receiveResponse(payload.response);
            else if (payload.type === "event") this.onEvent(payload.event);
            else throw new Error("主机返回了无法识别的消息。");
          } else if (envelope.type === "error") throw new Error("中继暂时无法连接到工程主机，请稍后重试。");
          else if (envelope.type !== "pong") throw new Error("收到异常的连接消息。");
        }).catch(() => fail(new Error("连接校验失败，请重新连接工程。"))).finally(() => { this.queuedReceiveBytes -= bytes; });
      };
      this.socket.onerror = () => fail(new Error("无法连接工程主机，请检查网络和邀请链接。"));
      this.socket.onclose = () => {
        this.ready = false; this.closed = true; clearInterval(this.heartbeat);
        this.assembler.clear();
        if (!completed) { completed = true; clearTimeout(timeout); reject(new Error("工程主机连接已断开。")); }
        this.rejectPending(); this.onState("offline");
      };
    });
  }

  receiveResponse(response) {
    const pending = this.pending.get(response?.id);
    if (!pending) return; // A late response never becomes a second mutation.
    clearTimeout(pending.timeout); this.pending.delete(response.id);
    if (response.result && Object.hasOwn(response.result, "Ok")) pending.resolve(response.result.Ok);
    else if (response.result?.Err) pending.reject(new ApiFailure(response.result.Err));
    else pending.reject(new Error("主机响应格式不正确。"));
  }

  request(command, timeoutMs = 20000) {
    if (!this.ready) return Promise.reject(new Error("请先连接工程。"));
    const id = randomId(16);
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => { this.pending.delete(id); reject(new UnknownResultError()); }, timeoutMs);
      this.pending.set(id, { resolve, reject, timeout });
      this.sendTail = this.sendTail.then(async () => {
        if (!this.ready || this.socket.readyState !== WebSocket.OPEN) throw new UnknownResultError();
        const frame = await this.channel.seal(JSON.stringify({ id, command }));
        const payload = JSON.stringify({ type: "to_host", frame });
        if (new TextEncoder().encode(payload).length > FRAME_MAX_BYTES) throw new Error("消息超过大小限制。");
        this.socket.send(payload);
      }).catch(() => this.close());
    });
  }

  rejectPending() {
    for (const pending of this.pending.values()) { clearTimeout(pending.timeout); pending.reject(new UnknownResultError()); }
    this.pending.clear();
  }

  close() {
    this.ready = false; this.closed = true; clearInterval(this.heartbeat); this.rejectPending();
    this.assembler.clear();
    if (this.socket && this.socket.readyState < WebSocket.CLOSING) this.socket.close();
  }
}

// All remote text is assigned through textContent. No remote HTML is evaluated.
export function element(tag, attributes = {}, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) {
    if (name === "text") node.textContent = String(value ?? "");
    else if (name.startsWith("on")) node.addEventListener(name.slice(2), value);
    else if (name === "className") node.className = value;
    else if (name in node && !name.startsWith("aria")) node[name] = value;
    else node.setAttribute(name, value);
  }
  node.append(...children.filter(child => child != null));
  return node;
}

const state = { store: null, identity: null, connection: null, route: null, host: null, adminSecret: null,
  participant: null, admin: false, authenticated: false, pendingInvite: null, projectId: null,
  projects: [], sessions: [], participants: [], invites: [], saved: [], operations: [], requests: new Map(),
  view: "sessions", filter: "all", refreshTimer: null, refreshBusy: false, refreshAgain: false, reconnectTimer: null,
  automatic: false, reconnectAttempt: 0, pendingMutations: new Set(), adminActor: null, authorizing: false, connectionAttempt: 0 };
const $ = id => document.getElementById(id);
const currentProject = () => state.projects.find(project => project.project_id === state.projectId);
const actor = () => state.admin ? state.adminActor : state.participant?.participant_id;
const active = () => state.authenticated && !state.authorizing && state.connection?.ready;
const memberName = id => id === "admin" || id?.startsWith("admin-") ? "管理员" : state.participants.find(member => member.participant_id === id)?.nickname || "成员";

function button(text, action, kind = "", disabled = false) {
  return element("button", { type: "button", className: `button ${kind}`, text, disabled, onclick: event => {
    const node = event.currentTarget; Promise.resolve().then(() => action(node)).catch(showError);
  } });
}
function notice(text, kind = "") { const node = $("notice"); node.textContent = text; node.className = `notice ${kind}`; node.hidden = !text; }
function showError(error) { notice(error instanceof Error ? error.message : "操作未完成，请重试。", "error"); }
function date(value) { return new Date(value).toLocaleString("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" }); }
function badge(text, type = "") { return element("span", { className: `badge ${type}`, text }); }
function titleBlock(title, subtitle) { return element("div", {}, element("div", { className: "session-title", text: title }), element("div", { className: "session-meta", text: subtitle })); }
function empty(title, description, action) { return element("div", { className: "empty" }, element("span", { className: "empty-icon", text: "◇", "aria-hidden": "true" }), element("h3", { text: title }), element("p", { text: description }), action); }

async function loadSaved(attempt = null) {
  const values = await state.store.all();
  if (attempt !== null && attempt !== state.connectionAttempt) return;
  state.saved = values.filter(value => value?.kind === "membership");
  state.operations = values.filter(value => value?.kind === "operation" && value.host === state.host && value.actor === actor());
}

function renderSidebar() {
  const nav = $("project-nav"); nav.replaceChildren();
  if (state.admin) {
    nav.append(element("button", { type: "button", className: `project-nav-item ${!state.projectId ? "active" : ""}`, onclick: () => selectProject(null) },
      element("span", { className: "project-icon", text: "▦" }), element("span", { text: "主机工作空间" })));
    for (const project of state.projects) nav.append(element("button", { type: "button", className: `project-nav-item ${project.project_id === state.projectId ? "active" : ""}`, onclick: () => selectProject(project.project_id) }, element("span", { className: "project-icon", text: "▣" }), element("span", { text: project.name })));
  }
  for (const saved of state.saved) {
    if (state.admin && saved.host === state.host) continue;
    nav.append(element("button", { type: "button", className: `project-nav-item ${saved.host === state.host && saved.project_id === state.projectId && !state.admin ? "active" : ""}`,
      onclick: () => connectMembership(saved).catch(showError) }, element("span", { className: "project-icon", text: "▣" }), element("span", { text: saved.name || "共享工程" })));
  }
}

function render() {
  renderSidebar(); renderOperations();
  $("welcome").hidden = state.authenticated;
  $("dashboard").hidden = !state.authenticated;
  if (!state.authenticated) return;
  const project = currentProject();
  if (state.projectId && !project) {
    $("breadcrumb-title").textContent = "共享工程"; $("project-title").textContent = "正在加载工程…";
    $("project-description").textContent = "正在获取当前工程的会话与成员。";
    $("heading-actions").replaceChildren(); $("summary").replaceChildren(); $("tabs").replaceChildren();
    $("content").replaceChildren(empty("正在加载", "连接恢复后会显示最新工程状态。")); return;
  }
  $("breadcrumb-title").textContent = project?.name || "主机工作空间";
  $("project-title").textContent = project?.name || "主机工作空间";
  $("project-kicker").textContent = state.admin ? "管理员 · 运行管理" : "团队共享工程";
  $("project-description").textContent = project ? "所有会话使用同一工程目录。修改文件和 Git 分支会影响队友。" : "管理工程、邀请成员，让团队在服务器上持续协作。";
  const heading = $("heading-actions"); heading.replaceChildren();
  if (state.admin) {
    heading.append(button("＋ 添加工程", () => addProjectDialog(), "", !active()));
    if (project) heading.append(button("邀请协作者", () => inviteDialog(), "primary", !active()));
  }
  if (project && (state.admin || state.participant?.role === "engineer")) heading.append(button("＋ 新建会话", () => createSessionDialog(), "primary", !active() || project.draining || state.hostStatus?.draining || state.pendingMutations.has(`create:${project.project_id}`) || state.operations.some(item => item.project_id === project.project_id && item.command.type === "create_session")));
  const summary = $("summary"); summary.replaceChildren();
  const summaryData = project ? [["使用中的会话额度", state.sessions.filter(session => RUNNING.has(session.status) || session.status === "interrupted").length, `上限 ${project.max_sessions}`],
    ["工程成员", state.participants.filter(member => !member.revoked).length, "共同协作"], ["我的会话", state.sessions.filter(session => session.owner_id === actor() && session.status !== "archived").length, state.admin ? "管理员视图" : `每人上限 ${project.max_sessions_per_participant}`]] :
    [["共享工程", state.projects.length, "集中管理"], ["工具可用", state.hostStatus?.tools.filter(tool => tool.installed).length ?? "—", "统一主机配置"], ["主机状态", state.hostStatus?.draining ? "维护中" : "运行中", state.hostStatus?.version || ""]];
  for (const [label, value, note] of summaryData) summary.append(element("div", { className: "summary-card" }, element("span", { className: "summary-label", text: label }), element("span", { className: "summary-value", text: value }), element("span", { className: "summary-note", text: note })));
  const tabs = $("tabs"); tabs.replaceChildren();
  const views = project ? [["sessions", "会话"], ["people", "成员"], ...(state.admin ? [["invites", "邀请"], ["service", "主机"]] : [])] : [["projects", "工程"], ["service", "主机"]];
  if (!views.some(([key]) => key === state.view)) state.view = views[0][0];
  for (const [key, name] of views) tabs.append(element("button", { type: "button", className: `tab ${state.view === key ? "active" : ""}`, role: "tab", "aria-selected": String(state.view === key), text: name, onclick: () => { state.view = key; render(); } }));
  const content = $("content"); content.replaceChildren();
  if (state.view === "sessions") renderSessions(content);
  if (state.view === "people") renderPeople(content);
  if (state.view === "invites") renderInvites(content);
  if (state.view === "projects") renderProjects(content);
  if (state.view === "service") renderService(content);
}

function renderProjects(content) {
  if (!state.projects.length) { content.append(empty("先添加一个工程", "选择主机上的工程目录，设置工具和会话上限，再邀请队友加入。", button("添加工程", () => addProjectDialog(), "primary", !active()))); return; }
  const grid = element("div", { className: "card-grid" });
  for (const project of state.projects) grid.append(element("div", { className: "panel project-card" }, element("h3", { text: project.name }),
    element("p", { className: "subtle path-text", text: project.path }), element("p", { className: "subtle", text: project.allowed_tools.map(tool => TOOL_NAMES[tool]).join(" · ") }),
    element("p", { className: "subtle", text: `最多 ${project.max_sessions} 个会话 · 每人 ${project.max_sessions_per_participant} 个` }),
    element("div", { className: "actions" }, button("打开工程 →", () => selectProject(project.project_id), "small"))));
  content.append(grid);
}

function renderSessions(content) {
  const project = currentProject();
  if (project.draining || state.hostStatus?.draining) content.append(element("div", { className: "notice warning", text: "主机已暂停新建会话。已有会话继续运行，仍可查看和管理。" }));
  for (const request of state.requests.values()) {
    const session = state.sessions.find(item => item.session_id === request.session_id && item.run_id === request.run_id);
    if (!session || !(state.admin || session.owner_id === state.participant?.participant_id)) continue;
    content.append(element("div", { className: "control-request" }, element("span", { text: `${memberName(request.participant_id)} 申请操作「${session.title || TOOL_NAMES[session.tool]}」` }),
      button("同意控制", async () => {
        const result = await mutate({ type: "grant_control", ...sessionRef(session), participant_id: request.participant_id, control_generation: session.control_generation });
        if (result) state.requests.delete(`${session.session_id}:${request.participant_id}`);
        else scheduleRefresh();
        render();
      }, "small", !active())));
  }
  const segments = element("div", { className: "segmented" });
  for (const [key, name] of [["all", "全部会话"], ["mine", "我的会话"], ["archived", "已归档"]]) segments.append(element("button", { type: "button", text: name, className: `segment ${state.filter === key ? "active" : ""}`, onclick: () => { state.filter = key; render(); } }));
  const rows = state.sessions.filter(session => state.filter === "archived" ? session.status === "archived" : session.status !== "archived" && (state.filter !== "mine" || session.owner_id === actor()));
  content.append(element("div", { className: "toolbar" }, segments, element("span", { className: "toolbar-count", text: `${rows.length} 个会话 · 网页负责管理，终端在 MuxDock 中打开` })));
  if (!rows.length) { content.append(empty("这里还没有会话", state.filter === "mine" ? "在工程中创建会话后，它会自动归属于你的设备身份。" : "队友新建的会话会出现在这里，所有工程成员都可以查看。")); return; }
  const table = makeTable(["会话 / 工具", "负责人", "状态", "当前操作者", "操作"]);
  for (const session of rows) {
    const access = sessionPermissions(session, state.admin ? { participant_id: actor(), role: "engineer" } : state.participant, state.admin, state.connection?.connectionId);
    const actions = element("div", { className: "row-actions" });
    const disabled = !active() || state.pendingMutations.has(session.session_id) || state.operations.some(item => item.command.session_id === session.session_id);
    if (access.rename) actions.append(button("重命名", () => renameDialog(session), "small quiet", disabled));
    if (access.stop) actions.append(button("停止", () => confirmAction("停止这个会话？", "Agent 将停止运行。已有文件修改会保留；能否续接取决于工具是否提供了明确的原生会话 ID。", "停止会话", () => lifecycle(session, "stop_session"), true), "small quiet", disabled));
    if (access.resume) actions.append(button("续接", () => lifecycle(session, "resume_session"), "small", disabled));
    if (access.archive) actions.append(button("归档", () => lifecycle(session, "archive_session"), "small quiet", disabled));
    if (access.request) actions.append(button("申请控制", () => mutate({ type: "request_control", ...sessionRef(session) }), "small quiet", disabled));
    if (access.reclaim) actions.append(button(state.admin && session.owner_id !== actor() ? "接管控制" : "收回控制", () => mutate({ type: "reclaim_control", ...sessionRef(session), control_generation: session.control_generation }), "small quiet", disabled));
    if (state.admin && session.status !== "archived") actions.append(button("转交", () => transferDialog(session), "small quiet", disabled));
    if (!actions.childNodes.length) actions.append(element("span", { className: "session-meta", text: "可在 MuxDock 中旁观" }));
    table.body.append(element("tr", {}, element("td", {}, titleBlock(session.title || TOOL_NAMES[session.tool], `${TOOL_NAMES[session.tool]} · ${date(session.created_at_ms)}`)),
      element("td", {}, element("div", { className: "owner" }, element("span", { className: "avatar", text: memberName(session.owner_id).slice(0, 1) }), element("span", { text: memberName(session.owner_id) }))),
      element("td", {}, badge(STATUS_NAMES[session.status] || "未知", session.status)), element("td", { text: session.controller_id === actor() ? (session.controller_connection_id === state.connection?.connectionId ? "你（当前连接）" : "你（另一连接）") : session.controller_id ? memberName(session.controller_id) : "无人操作" }), element("td", {}, actions)));
  }
  content.append(table.wrap);
  content.append(element("p", { className: "table-hint", text: "左右滑动列表，查看操作者和会话操作。" }));
  content.append(element("p", { className: "subtle", text: "关闭网页不会停止会话。会话续接仅在主机记录了准确的工具会话 ID 时可用。" }));
  content.append(element("p", { className: "subtle", text: "浏览器与桌面分别保存参与者身份，换客户端需申请控制或转交会话。" }));
}

function renderPeople(content) {
  const members = state.participants.filter(member => !member.revoked);
  content.append(element("div", { className: "toolbar" }, element("span", { className: "toolbar-count", text: `${members.length} 位成员 · 昵称仅用于展示，权限绑定设备身份` })));
  const table = makeTable(["成员", "身份", "会话", "操作"]);
  for (const member of members) {
    const mine = member.participant_id === state.participant?.participant_id;
    const count = state.sessions.filter(session => session.owner_id === member.participant_id && session.status !== "archived").length;
    table.body.append(element("tr", {}, element("td", {}, element("div", { className: "owner" }, element("span", { className: "avatar", text: member.nickname.slice(0, 1) }), element("span", { text: `${member.nickname}${mine ? "（你）" : ""}` }))),
      element("td", {}, badge(member.role === "observer" ? "观察者" : "工程师", member.role)), element("td", { text: `${count} 个` }), element("td", {}, state.admin ? button("撤销访问", () => confirmAction("撤销此成员的访问？", "此设备将无法访问工程。该工程所有仍有效的邀请也会同时失效，防止使用旧邀请重新加入。成员的会话不会自动删除，可由你停止或转交。", "撤销访问", () => mutate({ type: "revoke_participant", project_id: state.projectId, participant_id: member.participant_id }), true), "small danger", !active()) : element("span", { className: "session-meta", text: "—" }))));
  }
  content.append(members.length ? table.wrap : empty("还没有工程成员", "创建邀请，工程师就可以在自己的浏览器或 MuxDock 中加入。"));
}

function renderInvites(content) {
  content.append(element("div", { className: "toolbar" }, element("span", { className: "toolbar-count", text: "新邀请的完整链接仅在创建后显示一次，请及时复制。" }), button("＋ 创建邀请", () => inviteDialog(), "primary small", !active())));
  if (!state.invites.length) { content.append(empty("邀请队友一起开始", "可以允许成员自主创建会话，也可以只授予旁观权限。")); return; }
  const table = makeTable(["邀请权限", "有效期", "剩余使用次数", "状态", "操作"]);
  for (const invite of state.invites) {
    const expired = invite.expires_at_ms <= Date.now();
    const usable = !invite.revoked && !expired && invite.remaining_uses > 0;
    table.body.append(element("tr", {}, element("td", { text: invite.role === "observer" ? "观察者 · 仅旁观" : "工程师 · 可新建会话" }), element("td", { text: date(invite.expires_at_ms) }), element("td", { text: invite.remaining_uses }), element("td", {}, badge(invite.revoked ? "已撤销" : expired ? "已过期" : invite.remaining_uses ? "有效" : "已用完", usable ? "running" : "")),
      element("td", {}, usable ? button("撤销邀请", () => mutate({ type: "revoke_invite", project_id: state.projectId, invite_id: invite.invite_id }), "small quiet", !active()) : null)));
  }
  content.append(table.wrap);
}

function renderService(content) {
  const status = state.hostStatus;
  if (!status) { content.append(empty("主机信息尚未加载", "重新连接后即可查看工具和维护状态。")); return; }
  const service = element("div", { className: "panel settings-panel" }, element("h3", { text: "运行管理" }), element("p", { className: "subtle", text: "维护模式只暂停新建与续接，已有会话继续运行。" }));
  service.append(element("div", { className: "key-value" }, element("span", { text: "服务版本" }), element("span", { text: status.version })),
    element("div", { className: "key-value" }, element("span", { text: "接收新会话" }), button(status.draining ? "恢复新建" : "暂停新建", () => mutate({ type: "set_draining", draining: !status.draining }), "small", !active())));
  const tools = element("div", { className: "panel settings-panel" }, element("h3", { text: "主机工具" }), element("p", { className: "subtle", text: "会话使用主机统一配置的工具账号和 API 设置。" }));
  for (const tool of status.tools) tools.append(element("div", { className: "tool-status" }, element("div", {}, element("strong", { text: TOOL_NAMES[tool.tool] }), element("p", { text: tool.detail || (tool.installed ? "已配置" : "请在主机安装并完成认证") })), badge(tool.installed ? "可用" : "未就绪", tool.installed ? "running" : "interrupted")));
  content.append(service, tools);
}

function makeTable(headings) {
  const body = element("tbody");
  const table = element("table", {}, element("thead", {}, element("tr", {}, ...headings.map(text => element("th", { scope: "col", text })))), body);
  return { body, wrap: element("div", { className: "table-wrap" }, table) };
}

function sessionRef(session) { return { session_id: session.session_id, run_id: session.run_id }; }

async function selectProject(id) {
  state.projectId = id; state.view = id ? "sessions" : "projects";
  state.sessions = []; state.participants = []; state.invites = []; state.requests.clear();
  render(); await refresh().catch(showError);
}

async function refresh() {
  if (!active()) return;
  if (state.refreshBusy) { state.refreshAgain = true; return; }
  state.refreshBusy = true;
  const connection = state.connection;
  const projectId = state.projectId;
  try {
    const projects = await connection.request({ type: "list_projects" });
    if (connection !== state.connection || !state.authenticated) return;
    state.projects = projects.projects;
    const hostStatus = (await connection.request({ type: "get_host_status" })).status;
    if (connection !== state.connection || !state.authenticated) return;
    state.hostStatus = hostStatus;
    if (projectId) {
      const [sessions, participants, invites] = await Promise.all([
        connection.request({ type: "list_sessions", project_id: projectId }),
        connection.request({ type: "list_participants", project_id: projectId }),
        state.admin ? connection.request({ type: "list_invites", project_id: projectId }) : Promise.resolve({ invites: [] }),
      ]);
      if (connection !== state.connection || projectId !== state.projectId) return;
      state.sessions = sessions.sessions; state.participants = participants.participants; state.invites = invites.invites;
      const saved = state.saved.find(item => item.host === state.host && item.project_id === projectId);
      const project = currentProject();
      if (saved && project && saved.name !== project.name) { saved.name = project.name; await state.store.put(saved.key, saved); }
    }
    render();
  } finally {
    state.refreshBusy = false;
    if (state.refreshAgain) { state.refreshAgain = false; scheduleRefresh(); }
  }
}

function scheduleRefresh() {
  clearTimeout(state.refreshTimer);
  state.refreshTimer = setTimeout(() => refresh().catch(showError), 150);
}

function handleEvent(event) {
  if (!active()) return;
  if (event.type === "access_revoked" && event.project_id === state.projectId) {
    state.automatic = false; state.connection.close(); state.authenticated = false;
    const saved = state.saved.find(item => item.host === state.host && item.project_id === state.projectId);
    if (saved) state.store.remove(saved.key).then(loadSaved).then(render).catch(showError);
    notice("此设备的工程访问已被撤销。需要管理员提供新的邀请。", "error"); render(); return;
  }
  if (event.type === "control_requested") {
    state.requests.set(`${event.session_id}:${event.participant_id}`, event); render();
  } else if (["catalog_changed", "session_changed", "session_exited"].includes(event.type)) scheduleRefresh();
}

function connectionState(value) {
  const labels = { connecting: "连接中", authenticating: "验证身份", online: "已安全连接", offline: "连接已断开" };
  $("connection").textContent = labels[value] || "尚未连接";
  $("connection").className = `connection ${value === "online" ? "online" : value === "offline" ? "error" : "busy"}`;
  $("reconnect").hidden = value !== "offline" || !state.route;
  if (value === "offline") {
    if (state.authenticated) notice("连接暂时中断。主机上的会话仍继续运行；恢复连接后会重新加载会话。", "warning");
    render();
    if (state.automatic) {
      clearTimeout(state.reconnectTimer);
      const delay = Math.min(30000, 2000 * 2 ** Math.min(state.reconnectAttempt++, 4));
      state.reconnectTimer = setTimeout(() => restoreConnection().catch(showError), delay);
    }
  }
}

async function establish(route, authenticate) {
  const attempt = ++state.connectionAttempt;
  const pinnedRoute = Object.freeze({ version: 1, broker_url: route.broker_url, host_public_key: route.host_public_key, project_id: route.project_id });
  clearTimeout(state.reconnectTimer);
  state.authorizing = true;
  const previous = state.connection;
  state.connection = null; previous?.close();
  const pinnedHost = await hostId(pinnedRoute.host_public_key);
  if (attempt !== state.connectionAttempt) return false;
  if (pinnedHost !== state.host || pinnedRoute.project_id !== state.route?.project_id) {
    state.projects = []; state.sessions = []; state.participants = []; state.invites = []; state.hostStatus = null; state.requests.clear();
  }
  state.route = pinnedRoute; state.host = pinnedHost;
  const connection = new ProjectConnection({
    onEvent: event => { if (attempt === state.connectionAttempt && state.connection === connection) handleEvent(event); },
    onState: value => { if (attempt === state.connectionAttempt && state.connection === connection) connectionState(value); },
  });
  state.connection = connection;
  try {
    await connection.connect(pinnedRoute, state.identity);
    if (attempt !== state.connectionAttempt || connection !== state.connection) { connection.close(); return false; }
    const result = await connection.request(authenticate);
    if (attempt !== state.connectionAttempt || connection !== state.connection) { connection.close(); return false; }
    if (result.type === "authenticated") {
      const key = `membership:${pinnedHost}:${result.participant.project_id}`;
      const saved = { kind: "membership", key, host: pinnedHost, project_id: result.participant.project_id,
        route: pinnedRoute, participant: result.participant, participant_secret: result.participant_secret };
      await state.store.put(key, saved);
      if (attempt !== state.connectionAttempt || connection !== state.connection) { connection.close(); return false; }
      state.participant = result.participant; state.admin = false; state.adminSecret = null;
      state.projectId = result.participant.project_id;
    } else if (result.type === "admin_authenticated") {
      state.admin = true; state.participant = null;
      if (state.projectId === "admin") state.projectId = null;
    } else throw new Error("主机没有确认当前身份。");
    state.authenticated = true; state.authorizing = false; state.automatic = true; state.reconnectAttempt = 0; state.pendingInvite = null;
    await loadSaved(attempt);
    if (attempt !== state.connectionAttempt || connection !== state.connection) { connection.close(); return false; }
    connectionState("online"); notice(""); render(); await refresh();
    return true;
  } catch (error) {
    if (attempt !== state.connectionAttempt || connection !== state.connection) { connection.close(); return false; }
    if (error instanceof ApiFailure && ["unauthorized", "forbidden"].includes(error.code)) {
      state.automatic = false; state.authenticated = false; connection.close();
    }
    throw error;
  }
}

async function connectMembership(saved) {
  state.automatic = false; state.authenticated = false; state.admin = false; state.adminSecret = null;
  state.projectId = saved.project_id; state.view = "sessions"; state.participant = saved.participant;
  return establish(saved.route, { type: "reconnect", project_id: saved.project_id, participant_secret: saved.participant_secret });
}

async function restoreConnection() {
  if (!state.route) return;
  if (state.adminSecret) return establish(state.route, { type: "admin_auth", admin_secret: state.adminSecret });
  const saved = state.saved.find(item => item.host === state.host && item.project_id === state.route.project_id);
  if (saved) return establish(saved.route, { type: "reconnect", project_id: saved.project_id, participant_secret: saved.participant_secret });
  throw new Error("尚未保存工程身份，请重新打开邀请。");
}

async function acceptInvite(invite) {
  let attempt = ++state.connectionAttempt;
  clearTimeout(state.reconnectTimer);
  state.authenticated = false; state.automatic = false; state.admin = false; state.adminSecret = null;
  const previous = state.connection; state.connection = null; previous?.close();
  state.pendingInvite = invite;
  if (invite.project_id === "admin") {
    state.adminSecret = invite.invite_secret; state.projectId = null; state.authenticated = false; state.automatic = false;
    await establish(invite, { type: "admin_auth", admin_secret: state.adminSecret }); return;
  }
  const host = await hostId(invite.host_public_key);
  if (attempt !== state.connectionAttempt) return;
  const saved = state.saved.find(item => item.host === host && item.project_id === invite.project_id);
  if (saved) {
    try { await connectMembership(saved); return; }
    catch (error) {
      if (!(error instanceof ApiFailure) || error.code !== "unauthorized") throw error;
      attempt = state.connectionAttempt;
      await state.store.remove(saved.key); await loadSaved(attempt);
      if (attempt !== state.connectionAttempt) return;
      notice("原设备凭据已失效。请用这份新邀请确认昵称后重新加入。", "warning");
    }
  }
  state.authenticated = false; state.automatic = false; state.admin = false; state.adminSecret = null;
  const stale = state.connection; state.connection = null; stale?.close();
  $("invite-form").hidden = true; $("nickname-form").hidden = false;
  render(); $("nickname").focus();
}

async function mutate(command) {
  if (!active()) { showError(new Error("连接恢复后才能执行操作。")); return null; }
  const key = command.session_id || (command.type === "create_session" ? `create:${command.project_id}` : command.type);
  if (state.pendingMutations.has(key)) return null;
  state.pendingMutations.add(key);
  const connection = state.connection;
  const pinnedHost = state.host;
  let record = null;
  try {
    if (command.operation_id) {
      record = operationRecord(command, actor(), pinnedHost, command.project_id || state.projectId);
      await state.store.put(record.key, record); await loadSaved();
    }
    render();
    if (connection !== state.connection || !active()) throw new UnknownResultError();
    const result = await connection.request(command);
    try { if (record) await state.store.remove(record.key); await loadSaved(); notice("操作已完成。", "success"); }
    catch { notice("操作已完成，但本地记录未能更新。请先核对操作结果。", "warning"); }
    await refresh().catch(() => notice("操作已完成，会话列表暂未刷新。连接恢复后会重新加载。", "warning"));
    return result;
  } catch (error) {
    if (record && !(error instanceof UnknownResultError)) { await state.store.remove(record.key); await loadSaved(); }
    showError(error); return null;
  } finally { state.pendingMutations.delete(key); render(); }
}

async function lifecycle(session, type, extra = {}) {
  if (state.operations.some(item => item.command.session_id === session.session_id)) throw new Error("此会话还有未确认操作，请先核对结果。");
  return mutate({ type, ...sessionRef(session), operation_id: randomId(16), ...extra });
}

function renderOperations() {
  const container = $("uncertain"); container.replaceChildren();
  const pending = state.operations.filter(item => !state.pendingMutations.has(item.command.session_id || `create:${item.command.project_id}`));
  container.hidden = !pending.length;
  for (const operation of pending) container.append(element("div", { className: "notice warning" }, element("strong", { text: "有一项操作尚未确认结果" }),
    element("div", { text: `${date(operation.created_at)} · ${operation.command.type === "create_session" ? "新建会话" : "会话管理"}。系统不会自动重复执行。` }),
    element("div", { className: "actions" }, button("核对操作结果", node => checkOperation(operation, node), "small", !active()),
      button("移除此提示", () => confirmAction("移除未确认提示？", "这不会取消主机已经收到的操作。请先核对会话列表，避免重复新建。", "移除提示", async () => { await state.store.remove(operation.key); await loadSaved(); render(); }), "small quiet"))));
}

async function checkOperation(operation, node) {
  node.disabled = true;
  try {
    await state.connection.request({ type: "get_operation", operation_id: operation.command.operation_id });
    await state.store.remove(operation.key); await loadSaved(); notice("主机已确认原操作结果，列表已更新。", "success"); await refresh();
  } catch (error) {
    if (error instanceof ApiFailure && error.code === "not_found") notice("主机尚未记录此操作结果。它可能仍在处理中；请稍后再次核对，不要重复新建。", "warning");
    else showError(error);
  } finally { node.disabled = false; render(); }
}

function dialogForm(title, description, fields, submitText, submit, danger = false) {
  const dialog = $("dialog"); dialog.replaceChildren();
  const form = element("form");
  const error = element("div", { className: "inline-error", role: "alert" });
  const submitButton = element("button", { type: "submit", className: `button ${danger ? "danger" : "primary"}`, text: submitText });
  form.append(element("div", { className: "dialog-heading" }, element("h2", { id: "dialog-title", text: title }), button("×", () => dialog.close(), "quiet small")),
    element("p", { className: "dialog-copy", text: description }), ...fields,
    error, element("div", { className: "dialog-actions" }, button("取消", () => dialog.close()), submitButton));
  form.addEventListener("submit", async event => {
    event.preventDefault(); if (submitButton.disabled) return;
    submitButton.disabled = true; error.textContent = "";
    try {
      const close = await submit(form);
      if (close !== false && dialog.open) dialog.close();
      else if (close === false && form.isConnected) error.textContent = $("notice").textContent || "操作未完成，请检查内容后重试。";
    }
    catch (failure) { error.textContent = failure instanceof Error ? failure.message : "操作未完成。"; }
    finally { submitButton.disabled = false; }
  });
  dialog.append(form); if (!dialog.open) dialog.showModal();
}

function field(label, name, attributes = {}) {
  const control = element(attributes.options ? "select" : "input", { name, id: `field-${name}`, ...Object.fromEntries(Object.entries(attributes).filter(([key]) => key !== "options")) });
  if (attributes.options) for (const [value, text] of attributes.options) control.append(element("option", { value, text }));
  return element("div", { className: "field" }, element("label", { htmlFor: `field-${name}`, text: label }), control);
}

function confirmAction(title, description, label, action, danger = false) {
  dialogForm(title, description, [], label, async () => { await action(); }, danger);
}

function createSessionDialog() {
  const project = currentProject();
  dialogForm("新建会话", "会话运行在工程主机上，使用主机统一配置的工具账号。所有会话共同修改同一工程目录。", [
    field("工具", "tool", { options: project.allowed_tools.map(tool => [tool, TOOL_NAMES[tool]]) }),
    field("任务名称（可选）", "title", { maxLength: 80, placeholder: "例如：修复登录页样式" }),
  ], "创建会话", async form => {
    if (state.operations.some(item => item.project_id === project.project_id && item.command.type === "create_session")) throw new Error("新建结果尚未确认，请先核对操作结果。");
    const data = new FormData(form); const result = await mutate({ type: "create_session", project_id: project.project_id, operation_id: randomId(16), tool: data.get("tool"), title: data.get("title").trim(), cols: 120, rows: 36 }); return Boolean(result);
  });
}

function renameDialog(session) {
  dialogForm("重命名会话", "清晰的任务名称可以帮助队友了解当前工作。", [field("会话名称", "title", { value: session.title, required: true, maxLength: 80 })], "保存", async form => Boolean(await lifecycle(session, "rename_session", { title: new FormData(form).get("title").trim() })));
}

function addProjectDialog() {
  const configuredTools = state.hostStatus?.tools || Object.keys(TOOL_NAMES).map(tool => ({ tool, installed: true }));
  const tools = element("div", { className: "field" }, element("label", { text: "允许的工具" }), element("div", { className: "check-group" }, ...configuredTools.map(tool => element("label", {}, element("input", { type: "checkbox", name: "tools", value: tool.tool, checked: tool.installed }), element("span", { text: `${TOOL_NAMES[tool.tool]}${tool.installed ? "" : "（未就绪）"}` })))));
  dialogForm("添加共享工程", "选择这台 Linux 主机上的现有工程目录。成员加入后，将共同使用此目录。", [
    field("工程名称", "name", { required: true, maxLength: 80, placeholder: "例如：产品网站" }),
    field("主机工程目录", "path", { required: true, placeholder: "/srv/projects/my-project", spellcheck: false }), tools,
    element("div", { className: "form-grid" }, field("工程会话上限", "total", { type: "number", min: 1, max: 1024, value: "12", required: true }), field("每人会话上限", "per", { type: "number", min: 1, max: 1024, value: "3", required: true })),
  ], "添加工程", async form => {
    const data = new FormData(form); const allowed_tools = data.getAll("tools");
    if (!allowed_tools.length) throw new Error("请至少选择一种工具。");
    const total = Number(data.get("total")); const per = Number(data.get("per"));
    if (per > total) throw new Error("每人会话上限不能大于工程会话上限。");
    const result = await mutate({ type: "add_project", name: data.get("name").trim(), path: data.get("path").trim(), allowed_tools, max_sessions: total, max_sessions_per_participant: per });
    if (result?.project) await selectProject(result.project.project_id);
    return Boolean(result);
  });
}

function inviteDialog() {
  const projectId = state.projectId;
  dialogForm("邀请协作者", "工程师可以管理自己的会话；观察者只能查看。邀请次数用完或过期后不能再加入。", [
    field("加入权限", "role", { options: [["engineer", "工程师 · 可创建自己的会话"], ["observer", "观察者 · 仅旁观"]] }),
    element("div", { className: "form-grid" }, field("有效期", "hours", { options: [["24", "24 小时"], ["1", "1 小时"], ["168", "7 天"], ["720", "30 天"]] }), field("可使用次数", "uses", { type: "number", min: 1, max: 1000000, value: "10", required: true })),
  ], "创建邀请", async form => {
    const data = new FormData(form);
    const result = await mutate({ type: "create_invite", project_id: projectId, role: data.get("role"), expires_at_ms: Date.now() + Number(data.get("hours")) * 3600000, uses: Number(data.get("uses")) });
    if (!result) return false;
    const link = inviteUrl({ version: 1, broker_url: state.route.broker_url, host_public_key: state.route.host_public_key, project_id: projectId, invite_secret: result.invite_secret }, `${location.origin}/projects`);
    showInvite(link); return false;
  });
}

function showInvite(link) {
  const dialog = $("dialog");
  const output = element("textarea", { rows: 4, value: link, readOnly: true, "aria-label": "工程邀请链接", spellcheck: false });
  const status = element("p", { className: "subtle", role: "status" });
  dialog.replaceChildren(element("h2", { id: "dialog-title", text: "邀请已创建" }), element("p", { className: "dialog-copy", text: "把链接发给队友，也可以复制到 MuxDock 的共享工程入口。完整链接只在这里显示一次。浏览器与桌面分别保存参与者身份，换客户端需申请控制或转交会话。" }), output, status,
    element("div", { className: "dialog-actions" }, button("完成", () => { output.value = ""; dialog.close(); dialog.replaceChildren(); }), button("复制邀请链接", async () => {
      try { await navigator.clipboard.writeText(link); status.textContent = "链接已复制。"; }
      catch { output.select(); status.textContent = "请按 Ctrl/Cmd+C 复制选中的链接。"; }
    }, "primary")));
}

function transferDialog(session) {
  const members = state.participants.filter(member => !member.revoked && member.role === "engineer" && member.participant_id !== session.owner_id);
  if (!members.length) { notice("没有其他可接收会话的工程师，请先邀请成员加入。", "warning"); return; }
  dialogForm("转交会话", "新的负责人可以管理和继续操作此会话。", [field("新的负责人", "participant", { options: members.map(member => [member.participant_id, member.nickname]) })], "转交会话", async form => Boolean(await mutate({ type: "transfer_session", ...sessionRef(session), participant_id: new FormData(form).get("participant") })));
}

async function initialize() {
  // Remove the fragment synchronously before database, network or UI work.
  const initialInvite = location.hash ? location.href : null;
  if (location.hash) history.replaceState(null, "", `${location.pathname}${location.search}`);
  $("invite-form").addEventListener("submit", async event => {
    event.preventDefault(); const submit = event.currentTarget.querySelector("button"); submit.disabled = true;
    try { const invite = await parseInvite($("invite-input").value.trim()); $("invite-input").value = ""; notice(""); await acceptInvite(invite); }
    catch (error) { showError(error); } finally { submit.disabled = false; }
  });
  $("nickname-form").addEventListener("submit", async event => {
    event.preventDefault(); const submit = event.currentTarget.querySelector("button"); submit.disabled = true;
    try {
      if (!state.pendingInvite) throw new Error("请重新打开工程邀请。");
      const nickname = $("nickname").value.trim();
      if (!nickname || new TextEncoder().encode(nickname).length > 96 || /[\u0000-\u001f\u007f]/.test(nickname)) throw new Error("请填写不超过 32 个字的昵称。");
      await establish(state.pendingInvite, { type: "join_project", project_id: state.pendingInvite.project_id, nickname, invite_secret: state.pendingInvite.invite_secret });
    } catch (error) { showError(error); } finally { submit.disabled = false; }
  });
  $("join-another").addEventListener("click", () => {
    state.connectionAttempt += 1;
    state.automatic = false; clearTimeout(state.reconnectTimer); state.authenticated = false; state.admin = false;
    state.adminSecret = null; state.pendingInvite = null; state.route = null; state.projectId = null;
    const previous = state.connection; state.connection = null; previous?.close();
    $("invite-form").hidden = false; $("nickname-form").hidden = true; notice(""); render(); $("invite-input").focus();
  });
  $("reconnect").addEventListener("click", () => restoreConnection().catch(showError));
  $("dialog").addEventListener("close", () => $("dialog").replaceChildren());
  if (!globalThis.crypto?.subtle || !globalThis.isSecureContext) throw new Error("请通过 HTTPS 或本机 localhost 打开工程管理台。");
  state.store = await DeviceStore.open(); state.identity = await state.store.device();
  $("device-status").textContent = "设备身份已保存在此浏览器";
  state.adminActor = `admin-${hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(state.identity.publicHex))).slice(0, 16)}`;
  await loadSaved(); renderSidebar();
  if (initialInvite) await acceptInvite(await parseInvite(initialInvite));
  setInterval(() => { if (active() && document.visibilityState === "visible") refresh().catch(showError); }, 15000);
}

if (typeof document !== "undefined") initialize().catch(showError);
