import { openProjectContext } from "/context.js";
import { agents, phases, text, revisions, revision, compatible, planCommand, defaultTaskProject, taskAgent, taskDefaults, taskOperation, runDeliveryLabel, collectionSummary, snapshotHtml, errors } from "/model.js";

const app = document.querySelector("#app");
const dialog = document.querySelector("#editor");
let contextDialogOwner = null;
dialog.addEventListener("cancel", () => { contextDialogOwner = null; });
const notice = document.querySelector("#notice");
const keyName = "muxdock-manager-key";
const pendingName = "muxdock-manager-pending";
let token = "";
let pending = null;
let data = { managers: [], projects: [], can_create: false };
let selected = "";
let view = "overview";
let overview = null;
let goals = [];
let tasks = [];
let messages = [];
let generation = 0;
let loadedAt = "";
let loadError = "";
let busy = false;
let arranging = false;
let search = "";
let projectFilter = "";

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (key === "class") node.className = value;
    else if (key.startsWith("on")) node.addEventListener(key.slice(2).toLowerCase(), value);
    else if (value != null && value !== false) node.setAttribute(key, value === true ? "" : String(value));
  }
  for (const child of children.flat(Infinity)) {
    if (child != null && child !== false) node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}
function button(label, action, style = "", disabled = false) {
  return el("button", { type: "button", class: style, disabled, onClick: () => action() }, label);
}
function explain(error) { return errors[error.message] ?? `操作未完成（${error.message}）。`; }
function toast(message) {
  notice.textContent = message;
  notice.classList.add("visible");
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => notice.classList.remove("visible"), 6500);
}
async function api(command) {
  let response;
  try {
    response = await fetch("/api", { method: "POST", headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify(command), cache: "no-store", signal: AbortSignal.timeout(12000) });
  } catch { throw new Error("network_error"); }
  let body;
  try { body = await response.json(); } catch { throw new Error("response_unavailable"); }
  if (!response.ok || !body.ok) throw new Error(body.error ?? "response_unavailable");
  return body.data;
}
function currentOrchestrator() { return data.managers.find(m => m.id === selected); }
function projectName(id) { return data.projects.find(p => p.id === id)?.name ?? id; }
function goalName(id) { return text(goals.find(g => g.id === id)?.objective) || "独立任务"; }
function savedQuery(query, managerId = selected) { return api({ action: "read", manager_id: managerId, query }); }

async function pageAll(kind, base, managerId) {
  let cursor = null;
  const records = [];
  for (let page = 0; page < 128; page++) {
    const query = { view: kind, page: { limit: 32, expected_ledger_revision: revision(base.ledger_revision), ...cursor } };
    if (kind === "messages") query.filter = "all";
    const result = compatible(base, await savedQuery(query, managerId));
    records.push(...result.data);
    if (!result.next_cursor) return records;
    cursor = result.next_cursor;
  }
  throw new Error("too_large");
}
async function refresh(managerId = selected) {
  const ticket = ++generation;
  busy = true; loadError = "";
  if (managerId !== selected) { selected = managerId; overview = null; goals = []; tasks = []; messages = []; search = ""; projectFilter = ""; }
  render();
  try {
    const boot = await api({ action: "bootstrap" });
    if (ticket !== generation) return;
    data = boot;
    if (managerId && !data.managers.some(m => m.id === managerId)) {
      overview = null; goals = []; tasks = []; messages = [];
      throw new Error("not_found");
    }
    selected = managerId || data.managers[0]?.id || "";
    if (selected) {
      const id = selected;
      const base = await savedQuery({ view: "overview" }, id);
      revisions(base);
      const lists = await Promise.all(["goals", "tasks", "messages"].map(kind => pageAll(kind, base, id)));
      if (ticket !== generation) return;
      overview = base; [goals, tasks, messages] = lists;
      loadedAt = new Date().toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
    } else { overview = null; goals = []; tasks = []; messages = []; }
  } catch (error) {
    if (ticket !== generation) return;
    loadError = explain(error);
  } finally {
    if (ticket === generation) { busy = false; render(); }
  }
}
function chooseView(next) { view = next; search = ""; projectFilter = ""; render(); }
function canWrite() { return !busy && !arranging && !pending && !!overview && !loadError; }
function navItem(name, label, symbol, count) {
  return button([el("span", { class: "symbol", "aria-hidden": "true" }, symbol), label, count > 0 && el("span", { class: "count" }, count)], () => chooseView(name), view === name ? "selected" : "");
}
function render() {
  const switcher = el("select", { "aria-label": "选择 Orchestrator", disabled: busy || arranging, onChange: e => refresh(e.target.value) },
    data.managers.length ? data.managers.map(m => el("option", { value: m.id, selected: m.id === selected }, m.name)) : el("option", {}, "尚无 Orchestrator"));
  const sidebar = el("aside", { class: "sidebar" },
    el("div", { class: "brand" }, el("span", { class: "brand-mark", "aria-hidden": "true" }, "m"), el("div", {}, "muxdock", el("small", {}, "ORCHESTRATOR WORKSPACE"))),
    el("div", { class: "manager-switch" }, el("div", { class: "tiny muted" }, "当前 Orchestrator"), switcher),
    data.can_create && button("＋ 新建 Orchestrator", createOrchestrator, "new-manager-side", busy || !!pending),
    el("div", {}, el("div", { class: "side-label" }, "WORKSPACE"),
      el("nav", { class: "nav", "aria-label": "Orchestrator 页面" },
        navItem("overview", "工作台", "▦"), navItem("goals", "目标", "◎"), navItem("tasks", "任务", "☷"),
        navItem("projects", "工程", "▱"), navItem("inbox", "消息", "▤", overview?.data.pending_inbox))),
    el("div", { class: "side-footer muted tiny" }, el("span", { class: "local-dot" }), "本机工作台", el("p", { class: "tiny" }, "管理资料保存在 Orchestrator 目录")));
  const content = el("div", { class: "content" });
  if (pending) content.append(el("div", { class: "pending" }, el("strong", {}, "有一笔保存结果尚未确认"),
    el("p", {}, "请先核对已保存的数据。重试会使用原请求，不会生成新的任务或消息。"),
    button("重试原请求", retryPending, "small", busy), " ", button("刷新核对", () => refresh(), "small", busy)));
  if (loadError) content.append(el("div", { class: "error-box", role: "alert" }, loadError,
    button("重新读取", () => refresh(), "small", busy)));
  if (!selected) content.append(welcome());
  else if (!overview) content.append(el("div", { class: "empty" }, busy ? "正在读取 Orchestrator…" : "Orchestrator 数据暂不可用"));
  else {
    const titles = { overview: ["工作台", "把多个工程的目标、任务与进展放在一起。"], goals: ["目标", "定义要达成的结果，再拆成各工程的具体任务。"],
      tasks: ["任务", "写下要做的事，再按需要补充细节。"], projects: ["工程", "一个 Orchestrator 管理多个工程，每个工程可使用多个 Agent。"], inbox: ["消息", "查看问题与回执，记录回答和后续安排。"] };
    content.append(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, titles[view][0]), el("p", {}, titles[view][1])),
      el("div", { class: "actions" }, view === "projects" ? button("＋ 关联工程", addProjects, "primary", !canWrite()) :
        view === "inbox" ? null : [button("＋ 新建目标", () => editGoal(), view === "goals" ? "primary" : "", !canWrite()),
          button("＋ 新建任务", () => editTask(), view !== "goals" ? "primary" : "", !canWrite() || !Object.keys(overview.data.project_memberships).length)])));
    if (view === "overview") content.append(dashboard());
    if (view === "goals") content.append(goalsView());
    if (view === "tasks") content.append(tasksView());
    if (view === "projects") content.append(projectsView());
    if (view === "inbox") content.append(inboxView());
  }
  const topbar = el("header", { class: "topbar" }, el("div", {}, "Orchestrator", "  /  ", el("strong", {}, currentOrchestrator()?.name ?? "开始使用")),
    el("div", { class: "actions" }, el("span", { class: "loaded" }, busy ? "正在读取…" : arranging ? "正在自动安排…" : loadedAt ? `已保存状态 · ${loadedAt}` : ""),
      button("刷新", () => refresh(), "small", busy), button("分享快照", share, "small", !overview || busy || !!loadError)));
  app.replaceChildren(el("div", { class: "layout" }, sidebar, el("main", { class: "main" }, topbar, content)));
}
function welcome() {
  return el("div", { class: "welcome" }, el("span", { class: "brand-mark", "aria-hidden": "true" }, "m"), el("h1", {}, "给多个工程，一个工作台"),
    el("p", {}, "创建一个 Orchestrator，关联你的工程。把目标拆成任务，在同一处查看问题和进度。"),
    button("创建第一个 Orchestrator", createOrchestrator, "primary", busy || !!pending || !data.can_create),
    el("div", { class: "note" }, "只需选择一个 Orchestrator 目录，资料与状态都保存在里面。"));
}
function empty(title, description, label, action) {
  return el("div", { class: "empty" }, el("h3", {}, title), el("p", {}, description), label && button(label, action, "", !canWrite()));
}
function panel(title, body, action) { return el("section", { class: "panel" }, el("div", { class: "panel-head" }, el("h2", {}, title), action), body); }
function dashboard() {
  const accepted = tasks.filter(t => t.phase === "accepted").length;
  const stats = [["关联工程", overview.data.linked_projects, "沿用工程原目录"], ["已保存目标", goals.length, "整体验收另行确认"],
    ["已验收任务", accepted, `${tasks.length} 项已保存任务`], ["待处理消息", overview.data.pending_inbox, "来自已收取的问题与回执"]];
  return el("div", {}, el("div", { class: "metrics" }, stats.map(([label, count, note]) => el("div", { class: "metric" },
    el("div", { class: "metric-label" }, label), el("div", { class: "metric-value" }, count), el("div", { class: "metric-note" }, note)))),
    el("div", { class: "grid-two" }, panel("当前目标", el("div", { class: "panel-body list" }, goals.length ? goals.slice(0, 3).map(goalCard) :
      empty("先定义一个目标", "例如：让产品支持团队登录。之后再拆分到后端、前端等工程。", "新建目标", editGoal)), button("查看全部 →", () => chooseView("goals"), "quiet small")),
      panel("关联工程", el("div", { class: "panel-body" }, projectCards()), button("管理 →", () => chooseView("projects"), "quiet small"))),
    el("div", { class: "section-gap" }, panel("任务进展", tasksTable(tasks.slice(0, 6)), button("全部任务 →", () => chooseView("tasks"), "quiet small"))),
    el("div", { class: "note" }, "新任务会通过本机原生 Agent 执行。启动、处理、结果分别记录；实际权限不足会显示原因。"));
}
function goalCard(goal) {
  const children = tasks.filter(t => t.goal_id === goal.id);
  const accepted = children.filter(t => t.phase === "accepted").length;
  const progress = el("progress", { class: "progress", value: accepted, max: Math.max(children.length, 1), "aria-label": `已验收 ${accepted} / ${children.length} 项任务` });
  return button([el("div", { class: "goal-top" }, el("span", { class: "goal-kicker" }, "GOAL / 目标"), el("span", { class: "badge" }, "已保存")),
    el("h3", {}, text(goal.objective)), el("p", {}, text(goal.acceptance)), progress,
    el("div", { class: "goal-bottom" }, el("span", {}, `${accepted} / ${children.length} 项任务已验收`), el("span", {}, "查看详情 →"))], () => goalDetail(goal.id), "goal-card");
}
function goalsView() { return goals.length ? el("div", { class: "list" }, goals.map(goalCard)) : panel("目标", empty("还没有目标", "Goal 描述整体结果，可以关联多个工程的 Task。", "新建目标", editGoal)); }
function tasksTable(items) {
  if (!items.length) return empty("还没有匹配的任务", "关联工程后，写一句要做的事就能创建任务。", null);
  return el("table", { class: "rows" }, el("thead", {}, el("tr", {}, ["任务", "工程 / 目标", "状态"].map(t => el("th", {}, t)))),
    el("tbody", {}, items.map(t => el("tr", {},
      el("td", {}, button(text(t.objective), () => taskDetail(t.id), "title-button"), el("div", { class: "row-sub" }, `修订 ${t.current_revision}`)),
      el("td", {}, projectName(t.project_id), el("div", { class: "row-sub" }, goalName(t.goal_id))),
      el("td", {}, el("span", { class: `badge ${t.phase}` }, phases[t.phase] ?? t.phase))))));
}
function tasksView() {
  const results = el("div", { class: "panel" });
  function update() { results.replaceChildren(tasksTable(tasks.filter(t => (!projectFilter || t.project_id === projectFilter) && text(t.objective).toLocaleLowerCase().includes(search.toLocaleLowerCase())))); }
  const filter = el("select", { "aria-label": "筛选工程", onChange: e => { projectFilter = e.target.value; update(); } },
    el("option", { value: "" }, "全部工程"), Object.keys(overview.data.project_memberships).map(id => el("option", { value: id, selected: id === projectFilter }, projectName(id))));
  update();
  return el("div", {}, el("div", { class: "filters" }, el("input", { type: "search", placeholder: "搜索任务…", "aria-label": "搜索任务", value: search, onInput: e => { search = e.target.value; update(); } }), filter), results);
}
function projectCards() {
  const ids = Object.keys(overview.data.project_memberships);
  if (!ids.length) return empty("关联第一个工程", "从 MuxDock Projects 中选择已有工程。工程的源文件和 Agent memory 留在原处。", "关联工程", addProjects);
  return ids.map(id => el("div", { class: "project-card" }, el("div", { class: "project-main" }, el("span", { class: "project-icon", "aria-hidden": "true" }, "▱"),
    el("div", {}, el("h3", {}, projectName(id)), el("p", {}, `${tasks.filter(t => t.project_id === id).length} 项任务 · ${agents[overview.data.project_memberships[id].agent] ?? "沿用工程 Agent 选择"}`))), el("div", { class: "actions" }, button("项目资料", () => projectContext(id), "small", busy), el("span", { class: "badge" }, "已关联"))));
}
function projectContext(projectId) {
  const owner = Symbol("project-context");
  contextDialogOwner = owner;
  openProjectContext({ el, button, toast, api, explain, save, projectName, canWrite, close: closeDialog,
    isCurrent: () => contextDialogOwner === owner,
    modal: (...args) => { if (contextDialogOwner === owner) { modal(...args); contextDialogOwner = owner; } },
    scope: () => ({ managerId: selected, generation, configurationRevision: overview?.config_revision, catalogTicket: data.catalog_ticket }) }, projectId);
}
function projectsView() {
  return el("div", {}, panel("工程列表", el("div", { class: "panel-body" }, projectCards())), data.catalog_error && el("div", { class: "note" }, errors[data.catalog_error]),
    el("div", { class: "note" }, "没有看到要添加的工程？先在 MuxDock 的 Projects 中登记，再回到这里刷新。"));
}
function inboxView() {
  if (!messages.length) return panel("消息", empty("暂时没有消息", "原 Run 的问题、报告和通知收取后会出现在这里。刷新页面不会自动启动 Agent 或收取外部文件。", null));
  return panel("消息记录", el("div", {}, [...messages].reverse().map(m => el("div", { class: "message-row" },
    el("div", { class: "goal-top" }, button(messageKind(m), () => messageDetail(m.id), "title-button"), el("span", { class: "badge" }, m.direction === "Inbox" ? m.processing.state === "pending" ? "待处理" : "已处理" : m.received ? "已接收" : "等待投递")),
    el("div", { class: "message-body" }, text(m.body)), el("div", { class: "row-sub" }, `任务 ${m.attribution.task_id}`)))));
}
function messageKind(m) { if (m.kind?.RunReceiptNotification) return m.kind.RunReceiptNotification.kind === "Started" ? "开工回执" : "结果回执"; const kind = typeof m.kind === "string" ? m.kind : Object.keys(m.kind)[0]; return ({ Question: "问题", Answer: "回答", FollowUp: "后续消息", CancelRequest: "取消请求", Started: "开工回执", Result: "结果回执", Report: "报告" })[kind] ?? kind; }
function closeDialog() { if (!busy) { contextDialogOwner = null; dialog.close(); } }
function modal(title, description, body, actions = []) {
  contextDialogOwner = null;
  dialog.replaceChildren(el("div", { class: "dialog-head" }, el("h2", { id: "dialog-title" }, title), button("×", closeDialog, "quiet")),
    el("p", { class: "description" }, description), body, el("div", { class: "dialog-actions" }, actions));
  if (!dialog.open) dialog.showModal();
}
function field(label, name, value = "", hint = "", kind = "input", { optional = false, placeholder = "", autofocus = false } = {}) {
  const input = el(kind, { name, required: !optional, placeholder, autofocus, ...(kind === "input" ? { type: "text", value } : {}), maxlength: "12000" });
  if (kind === "textarea") input.value = value;
  return el("label", { class: "field" }, label, input, hint && el("small", {}, hint));
}
function selectField(label, name, choices, value, optional = false) {
  return el("label", { class: "field" }, label, el("select", { name, required: !optional }, choices.map(([id, label]) => el("option", { value: id, selected: id === value }, label))));
}
function formModal(title, description, fields, submitLabel, onSubmit) {
  const form = el("form", {}, fields);
  const submit = el("button", { type: "submit", class: "primary", form: "manager-form" }, submitLabel);
  form.id = "manager-form";
  form.addEventListener("submit", async e => {
    e.preventDefault(); if (busy || pending || submit.disabled) return;
    const originalId = selected;
    submit.disabled = true;
    try { await onSubmit(new FormData(form), originalId); }
    catch (error) { toast(explain(error)); }
    finally { submit.disabled = false; }
  });
  modal(title, description, form, [button("取消", closeDialog), submit]);
}
function projectCheckboxes(onlyUnlinked = false) {
  const available = data.projects.filter(p => !onlyUnlinked || !overview?.data.project_memberships[p.id]);
  return el("div", {}, el("div", { class: "detail-label" }, "关联工程"), available.length ? el("div", { class: "checklist" }, available.map(p => el("label", {}, el("input", { type: "checkbox", name: "project_ids", value: p.id }), p.name))) :
    el("p", { class: "muted tiny" }, onlyUnlinked ? "没有待关联的工程。请先在 MuxDock Projects 中登记。" : "可以稍后关联。在 MuxDock Projects 中登记工程后，刷新即可选择。"));
}
function createOrchestrator() {
  formModal("新建 Orchestrator", "选择一个目录，保存这个 Orchestrator 自己的资料与状态。",
    [field("Orchestrator 名称", "name", "", "例如：产品研发"), field("Orchestrator 目录", "directory", "", "填写本机绝对路径，例如 D:\\git\\my-orchestrator；新目录会在保存时创建。"),
      selectField("默认管理 Agent", "agent", Object.entries(agents), "ClaudeCode"), projectCheckboxes()], "创建 Orchestrator", async form => {
      const prepared = await api({ action: "prepare_create", name: form.get("name"), directory: form.get("directory"), agent: form.get("agent"), project_ids: form.getAll("project_ids"), catalog_ticket: data.catalog_ticket });
      await save({ action: "create", ticket: prepared.ticket }, "Orchestrator 已创建");
    });
}
function addProjects() {
  if (!canWrite()) return;
  const config = revisions(overview).expected_configuration_revision;
  const catalogTicket = data.catalog_ticket;
  formModal("关联工程", "选择现有工程。每个工程可以使用一个或多个 Agent。", projectCheckboxes(true), "关联所选工程", async (form, id) => {
    if (!form.getAll("project_ids").length) throw new Error("invalid_request");
    await save({ action: "add_projects", manager_id: id, expected_configuration_revision: config, project_ids: form.getAll("project_ids"), catalog_ticket: catalogTicket }, "工程已关联");
  });
}
function editGoal() {
  if (!canWrite()) return;
  const base = overview;
  formModal("新建目标", "Goal 描述整体结果，可以包含多个工程的任务。",
    [field("想达成什么结果", "objective", "", "", "textarea"), field("如何判断整体完成", "acceptance", "", "", "textarea")], "保存目标", async (form, id) => {
      await save(planCommand(id, base, { kind: "create_goal", goal_id: crypto.randomUUID(), objective: form.get("objective"), acceptance: form.get("acceptance") }, crypto.randomUUID()), "目标已保存");
    });
}
function editTask(task, base = overview) {
  if (!canWrite()) return;
  const memberships = Object.keys(overview.data.project_memberships);
  if (!memberships.length) { addProjects(); return; }
  const projectId = task?.project_id ?? defaultTaskProject(memberships, projectFilter);
  const project = el("div", { class: "task-project" }, el("span", {}, "工程"),
    !task && memberships.length > 1
      ? el("select", { name: "project_id", "aria-label": "所属工程" }, memberships.map(id => el("option", { value: id, selected: id === projectId }, projectName(id))))
      : [el("strong", {}, projectName(projectId)), !task && el("input", { type: "hidden", name: "project_id", value: projectId })]);
  const settings = el("details", { class: "task-settings" }, el("summary", {}, "更多设置（可选）"),
    !task && goals.length > 0 && selectField("关联目标", "goal_id", [["", "独立任务"], ...goals.map(g => [g.id, text(g.objective)])], "", true),
    field("工作范围", "scope", task?.scope ?? "", "", "textarea", { optional: true, placeholder: taskDefaults.scope }),
    field("验收条件", "acceptance", task?.acceptance ?? "", "", "textarea", { optional: true, placeholder: taskDefaults.acceptance }));
  const fields = [field("任务描述", "objective", task?.objective ?? "", "", "textarea", { placeholder: "例如：修复登录页的报错", autofocus: true }), project,
    !task && selectField("执行 Agent", "agent", [["", "自动选择"], ...Object.entries(agents)], "", true), settings];
  formModal(task ? "修改任务" : "新建任务", task ? "已有的工作范围和验收要求会保留，可在更多设置中调整。" : "写一句要做的事，保存后自动安排 Agent。", fields, task ? "保存修改" : "创建任务", async (form, id) => {
    const values = Object.fromEntries(form);
    const operation = taskOperation(values, task?.id ?? crypto.randomUUID(), task);
    await save(planCommand(id, base, operation, crypto.randomUUID()), task ? "任务已保存" : "任务已保存，正在自动安排");
    if (!task) {
      const created = tasks.find(item => item.id === operation.task_id);
      if (created) await autoPrepareTask(created, taskAgent(values.agent));
    }
  });
}
async function autoPrepareTask(task, agent) {
  const id = selected;
  const ticket = generation;
  arranging = true;
  render();
  toast("任务已保存，正在自动安排 Agent…");
  try {
    const prepared = await api({ action: "execution_preview", manager_id: id, catalog_ticket: data.catalog_ticket,
      request: { ...revisions(overview), task_id: task.id, task_revision: revision(task.current_revision), agent, transport: "native_command" } });
    if (ticket !== generation || id !== selected) return;
    if (!prepared.can_prepare) {
      toast(`任务已保存；${agents[prepared.agent] ?? prepared.agent} 的自动执行尚未接入`);
      return;
    }
    await save({ action: "execution_run", manager_id: id, request_id: prepared.request_id, ticket: prepared.ticket }, "已请求 MuxDock 新建会话，等待 Agent 接收任务");
  } catch (error) {
    toast(`任务已保存；${explain(error)}`);
  } finally {
    arranging = false;
    render();
  }
}
function detailBlock(label, contents) { return el("div", {}, el("div", { class: "detail-label" }, label), el("p", { class: "full-text" }, contents)); }
async function detail(query, show) {
  const id = selected;
  const ticket = generation;
  try {
    const result = await savedQuery(query, id);
    if (ticket !== generation || id !== selected) return;
    compatible(overview, result); show(result);
  } catch (error) { toast(explain(error)); }
}
function goalDetail(id) {
  detail({ view: "goal", goal_id: id }, result => {
    const g = result.data;
    modal("目标详情", "任务验收与目标整体验收分别记录。", el("div", {}, detailBlock("目标", g.objective), detailBlock("整体验收条件", g.acceptance),
      el("div", { class: "section-gap" }, tasksTable(tasks.filter(t => t.goal_id === id)))), [button("关闭", closeDialog)]);
  });
}
function taskDetail(id) {
  detail({ view: "task", task_id: id }, result => {
    const t = result.data;
    modal("任务详情", `${projectName(t.project_id)} · ${phases[t.phase]} · 修订 ${t.current_revision}`, el("div", {},
      detailBlock("任务目标", t.objective), detailBlock("工作范围", t.scope), detailBlock("验收条件", t.acceptance),
      detailBlock("所属目标", goalName(t.goal_id)), el("p", { class: "detail-id" }, t.id),
      t.latest_run && button("查看执行记录", () => runDetail(t.latest_run), "small")),
      [button("记录后续消息", () => followUp(t, result), "", !canWrite()), button("修改任务", () => editTask(t, result), "", !canWrite() || !overview.data.project_memberships[t.project_id]),
        t.phase === "ready" && t.latest_run && button("重新安排 Agent", async () => { closeDialog(); await autoPrepareTask(t, null); }, "primary", !canWrite() || !overview.data.project_memberships[t.project_id])]);
  });
}
function followUp(task, base) {
  formModal("后续消息", "保存到这个任务的发件箱。投递和 Agent 接收状态会分别记录。", field("消息内容", "body", "", "", "textarea"), "保存消息", async (form, id) => {
    await save({ action: "request", manager_id: id, request: { request_id: crypto.randomUUID(), ...revisions(base), message: {
      kind: "follow_up", task_id: task.id, task_revision: revision(task.current_revision), run: null, previous: null, body: form.get("body"),
    } } }, "后续消息已保存，等待投递");
  });
}
function runDetail(runId) {
  detail({ view: "run", run_id: runId }, result => {
    const r = result.data;
    const id = selected;
    const run = { run_id: r.id, task_revision: revision(r.task_revision), launch_id: r.session.launch_id };
    const cancellable = ["OwnedFreshLocalClaude", "OwnedFreshLocalCommand"].includes(r.origin) && !r.retired_by && !r.stored.native_launch_attempted && !r.stored.input_phase
      && r.stored.delivery === "Pending" && !r.stored.cancellation_requested && !r.stored.claude_prompt_observation_recorded && !r.stored.claude_stop_observation_recorded
      && !r.stored.local_directory_recorded && !r.stored.started && !r.stored.report_recorded && !r.stored.stopped_evidence_recorded;
    modal("执行记录", "投递、开工和结果分别记录。结果回执不等于已经停止或通过验收。", el("div", {},
      detailBlock("状态", runDeliveryLabel(r)), r.command?.failure && detailBlock("执行问题", r.command.failure), detailBlock("Agent", agents[r.session.agent]),
      r.command?.pid && detailBlock("MuxDock 会话进程", String(r.command.pid)),
      detailBlock("工程目录", r.location.directory), detailBlock("报告", r.report == null ? "尚无报告" : text(r.report)),
      el("details", { class: "task-settings" }, el("summary", {}, "查看保存的任务包"), el("p", { class: "full-text" }, text(r.input)))),
      [button("关闭", closeDialog), r.command?.pid && button("运行日志", () => commandLog(r), "primary"), r.command?.exited && !r.stored.stopped_evidence_recorded && button("人工确认已停止", async () => {
        try { await save({ action: "execution_confirm_stopped", manager_id: id, request: { request_id: crypto.randomUUID(), ...revisions(result), run, evidence: "用户在 Orchestrator 中核实原生会话及相关后台活动已结束。" } }, "已解除本次执行占用，任务可以重新安排"); }
        catch (error) { toast(explain(error)); }
      }, "primary", !canWrite()), cancellable && button("取消准备", async () => {
        try { await save({ action: "execution_retire", manager_id: id, request: { request_id: crypto.randomUUID(), ...revisions(result), run } }, "未启动的执行准备已取消，任务可重新安排"); }
        catch (error) { toast(explain(error)); }
      }, "", !canWrite()), r.stored.native_launch_attempted && button("收取回执", async () => {
        try { await save({ action: "execution_collect", manager_id: id, run }, "已检查原执行回执"); }
        catch (error) { toast(explain(error)); }
      }, "primary", !canWrite())]);
  });
}
async function commandLog(run) {
  const id = selected;
  const owner = Symbol("command-log");
  modal("运行日志", "正在读取原生 Agent 输出…", el("p", {}, ""));
  contextDialogOwner = owner;
  try {
    const result = await api({ action: "execution_log", manager_id: id, run: { run_id: run.id, task_revision: revision(run.task_revision), launch_id: run.session.launch_id } });
    if (contextDialogOwner !== owner || id !== selected) return;
    modal("运行日志", result.truncated ? "显示最新的一部分输出。" : "这是原生进程的输出，任务验收仍需核对结果。", el("pre", { class: "full-text" }, result.text || "Agent 暂无输出…"),
      [button("返回执行记录", () => runDetail(run.id)), button("刷新日志", () => commandLog(run), "primary")]);
    contextDialogOwner = owner;
  } catch (error) { if (contextDialogOwner === owner) toast(explain(error)); }
}

function messageDetail(id) {
  detail({ view: "message", message_id: id }, result => {
    const m = result.data;
    const canResolve = m.direction === "Inbox" && m.processing.state === "pending" && canWrite();
    const isQuestion = m.kind === "Question";
    const body = el("div", {}, detailBlock("内容", m.body), el("p", { class: "detail-id" }, `消息 ${m.id} · 序号 ${m.sequence}`));
    const resolve = async answer => {
      revision(m.sequence);
      const reference = { id: m.id, sequence: m.sequence, attribution: m.attribution };
      await save({ action: "resolve", manager_id: selected, request: { ...revisions(result), processing_id: crypto.randomUUID(), messages: [reference],
        answers: answer == null ? [] : [{ question_id: m.id, reply_id: crypto.randomUUID(), body: answer }] } }, answer == null ? "消息已标记处理" : "答复已保存，等待投递");
    };
    if (canResolve && isQuestion) {
      formModal("回答问题", "处理问题并保存答复。保存成功不表示 Agent 已接收。", [body, field("你的答复", "body", "", "", "textarea")], "保存答复", form => resolve(form.get("body")));
    } else modal(messageKind(m), canResolve ? "标记处理不会验收任务或释放占用。" : "接收、处理和投递状态分别记录。", body,
      [button("关闭", closeDialog), canResolve && button("标记已处理", () => resolve().catch(e => toast(explain(e))), "primary")]);
  });
}
async function save(command, success) {
  // Persist the exact request before HTTP. Never manufacture a fresh ID after
  // timeout, reload, or a failed response. No automatic mutation replay.
  pending = { command, success, managerId: selected };
  try { sessionStorage.setItem(pendingName, JSON.stringify(pending)); }
  catch { pending = null; throw new Error("unavailable"); }
  return await performPending();
}
async function retryPending() {
  if (!pending || busy) return;
  try { await performPending(); } catch (error) { toast(explain(error)); }
}
async function performPending() {
  const frozen = pending;
  busy = true; render();
  try {
    const result = await api(frozen.command);
    sessionStorage.removeItem(pendingName);
    pending = null;
    dialog.close();
    const launchError = result.launch_error ? (errors[result.launch_error] ?? result.launch_error) : "";
    toast(launchError ? `任务未能启动：${launchError}` : frozen.command.action === "execution_run" && result.historical ? "已找回原执行记录，没有重复启动" : frozen.command.action === "execution_collect" ? collectionSummary(result) : frozen.success);
    busy = false;
    await refresh(result.manager_id ?? frozen.command.manager_id ?? frozen.managerId);
    return result;
  } catch (error) {
    // These are definitive pre-save rejections. Other failures keep the exact
    // frozen request visible for deliberate inspection/retry.
    if (["stale_revision", "stale_configuration", "stale_ledger", "invalid_request", "invalid_input", "missing_project", "catalog_changed", "directory_overlaps_storage", "workspace_in_use", "scope_changed", "conflict", "request_conflict", "too_large", "context_invalid_request", "context_not_linked", "context_stale_revision", "context_source_changed", "context_source_unavailable", "context_too_large", "context_local_only", "execution_ticket_expired", "execution_agent_unavailable", "execution_context_changed", "execution_already_pending", "execution_dependencies_pending", "execution_local_only", "execution_project_unavailable", "execution_not_stopped"].includes(error.message)) {
      sessionStorage.removeItem(pendingName); pending = null;
    }
    throw error;
  } finally { busy = false; render(); }
}
function share() {
  if (!overview || busy) return;
  const base = overview;
  const id = selected;
  modal("分享只读进度快照", "导出一个可直接用浏览器打开的 HTML 文件。它不会实时更新，也不能操作 Agent。",
    el("div", {}, detailBlock("包含内容", "Orchestrator 名称、工程 ID、目标及验收条件、任务范围及保存状态。请确认这些文字适合分享。"),
      el("p", { class: "note" }, "实时跨设备访问和多人编辑尚未接入。")),
    [button("取消", closeDialog), button("下载快照", async () => {
      try {
        const snapshot = await api({ action: "snapshot", manager_id: id, ...revisions(base) });
        const blob = new Blob([snapshotHtml(snapshot, new Date().toLocaleString("zh-CN"))], { type: "text/html;charset=utf-8" });
        const url = URL.createObjectURL(blob);
        const link = el("a", { href: url, download: "orchestrator-progress.html" });
        document.body.append(link); link.click(); link.remove();
        setTimeout(() => URL.revokeObjectURL(url), 60000); dialog.close(); toast("只读快照已导出");
      } catch (error) { toast(explain(error)); }
    }, "primary")]);
}

try {
  const fragment = new URLSearchParams(location.hash.slice(1));
  token = fragment.get("key") || sessionStorage.getItem(keyName) || "";
  if (fragment.has("key")) { sessionStorage.setItem(keyName, token); history.replaceState(null, "", location.pathname); }
  pending = JSON.parse(sessionStorage.getItem(pendingName) || "null");
  if (!token) throw new Error("unauthorized");
  await refresh();
} catch (error) {
  app.replaceChildren(el("div", { class: "welcome" }, el("h1", {}, "打开 Orchestrator 工作台"), el("p", {}, explain(error)),
    el("p", {}, "在本机运行 muxdock-orchestrator-web，用启动窗口里显示的完整地址打开。")));
}

setInterval(() => {
  if (!busy && !arranging && !pending && !dialog.open && tasks.some(task => task.phase === "dispatching" || task.phase === "executing")) refresh();
}, 2500);
