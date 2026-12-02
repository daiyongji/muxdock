export const phases = {
  ready: "待执行", dispatching: "待投递", executing: "执行中",
  awaiting_acceptance: "待验收", accepted: "已验收",
};
export const agents = { ClaudeCode: "Claude Code", Codex: "Codex", OpenCode: "OpenCode" };
export function text(value) {
  return typeof value === "string" ? value : value?.text ?? "";
}
export function revision(value) {
  if (!Number.isSafeInteger(value) || value < 0) throw new Error("unsupported_revision");
  return value;
}
export function revisions(view) {
  return { expected_configuration_revision: revision(view.config_revision), expected_ledger_revision: revision(view.ledger_revision) };
}
export function compatible(base, next) {
  if (base.config_revision !== next.config_revision || base.ledger_revision !== next.ledger_revision) throw new Error("stale_revision");
  revisions(next);
  return next;
}
export function planCommand(managerId, view, operation, id) {
  return { action: "plan", manager_id: managerId, request: {
    planning_id: id, ...revisions(view), operations: [operation], messages: [], answers: [],
  } };
}
export const taskDefaults = {
  scope: "仅限任务描述所需的工作；范围不明确时先澄清。",
  acceptance: "提供任务结果及必要的验证说明，等待人工验收。",
};
export function defaultTaskProject(projectIds, preferred = "") {
  if (!projectIds.length) throw new Error("missing_project");
  return projectIds.includes(preferred) ? preferred : projectIds[0];
}
export function taskAgent(value) {
  if (!value || value === "auto") return null;
  if (!Object.prototype.hasOwnProperty.call(agents, value)) throw new Error("invalid_request");
  return value;
}
export function taskOperation(values, taskId, previous = null) {
  const objective = values.objective;
  if (typeof objective !== "string" || !objective.trim()) throw new Error("task_description_required");
  const spec = { objective };
  for (const name of ["scope", "acceptance"]) {
    const value = values[name] ?? previous?.[name] ?? "";
    if (typeof value !== "string") throw new Error("invalid_request");
    spec[name] = value.trim() ? value : taskDefaults[name];
  }
  if (previous) return { kind: "revise_task", task_id: taskId, expected_task_revision: revision(previous.current_revision), spec };
  if (typeof values.project_id !== "string" || !values.project_id) throw new Error("missing_project");
  return { kind: "create_task", task_id: taskId, goal_id: values.goal_id || null, project_id: values.project_id, spec };
}
export function runDeliveryLabel(run) {
  if (run.retired_by) return "准备已取消";
  const state = run.stored;
  if (run.command?.failure) return run.command.failure.includes("sandbox") ? "Agent 权限环境拒绝了操作" : "执行遇到问题，需核对";
  if (state.report_recorded) return "已收到结果回执";
  if (state.started) return "已收到开工回执";
  if (run.command) {
    if (run.command.exited) return "MuxDock 会话已退出，结果待核对";
    if (run.command.phase === "uncertain") return "请求写入结果待核对";
    if (run.command.phase === "written") return "请求已写入，等待 Agent 响应";
    if (run.command.pid) return "MuxDock 会话已启动，正在发送任务";
    return state.native_launch_attempted ? "启动未完成，需核对" : "尚未启动";
  }
  if (state.input_phase) return ({
    writing: "写入结果待核对", written: "已写入，尚未确认消费", consumed: "已确认消费，尚未提交",
    submitting: "提交结果待核对", submitted: "已提交，等待开工回执", uncertain: "投递结果待核对",
  })[String(state.input_phase).toLowerCase()] ?? "投递状态待核对";
  if (state.delivery === "Sending") return "写入结果待核对";
  if (state.delivery === "Sent") return "有写入记录，消费与提交状态待核对";
  return state.native_launch_attempted ? "已尝试启动，尚未投递" : "已准备，尚未投递";
}
export function collectionSummary(result) {
  const lanes = [["receipts", "回执"], ["messages", "消息"], ["notifications", "通知"]];
  return ["原生观察：不可用", ...lanes.map(([id, name]) => {
    const lane = result[id];
    return `${name}：${lane.committed == null ? "已提交数量待核对" : `新增 ${lane.committed}`}${lane.available ? "" : "，收取未完成"}`;
  })].join("；");
}
export function escapeHtml(value) {
  return String(value ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
}
export function snapshotHtml(snapshot, exportedAt) {
  const e = escapeHtml;
  const goalNames = new Map(snapshot.goals.map(g => [g.id, g.objective]));
  const goals = snapshot.goals.map(g => `<article><h3>${e(g.objective)}</h3><p>整体验收：${e(g.acceptance)}</p></article>`).join("");
  const tasks = snapshot.tasks.map(t => `<article><span>${e(phases[t.phase] ?? t.phase)}</span><h3>${e(t.objective)}</h3><p>工程：${e(t.project_id)} · 目标：${e(goalNames.get(t.goal_id) ?? "独立任务")}</p><p>工作范围：${e(t.scope)}</p><p>验收条件：${e(t.acceptance)}</p></article>`).join("");
  return `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><title>${e(snapshot.name)} · 进度快照</title><style>body{max-width:960px;margin:48px auto;padding:0 24px;font:16px/1.7 system-ui,sans-serif;color:#242938;background:#f6f7fb}article{background:white;border:1px solid #e1e4ed;border-radius:12px;padding:20px;margin:12px 0}h1,h2,h3{line-height:1.4}h3{margin:4px 0}p{white-space:pre-wrap;overflow-wrap:anywhere}small,span{color:#60697e}footer{margin:32px 0;color:#60697e}</style></head><body><small>MUXDOCK / ORCHESTRATOR</small><h1>${e(snapshot.name)}</h1><p>只读进度快照 · ${e(exportedAt)}</p><p>这是导出时已保存的状态，不会实时更新。执行状态未经本页面实时核实。</p><h2>工程 · ${snapshot.projects.length}</h2><p>${snapshot.projects.map(e).join(" · ") || "尚未关联工程"}</p><h2>目标 · ${snapshot.goals.length}</h2>${goals || "<p>尚无目标</p>"}<h2>任务 · ${snapshot.tasks.length}</h2>${tasks || "<p>尚无任务</p>"}<footer>配置版本 ${e(snapshot.configuration_revision)} · 账本版本 ${e(snapshot.ledger_revision)} · MuxDock Orchestrator</footer></body></html>`;
}
export const errors = {
  session_host_unavailable: "桌面 MuxDock 未运行，任务已保存但尚未创建会话。请先打开 MuxDock。",
  session_host_timeout: "桌面 MuxDock 会话宿主响应超时，任务未重复启动。",
  muxdock_session_capacity: "MuxDock 当前执行会话已达上限，任务已保存。",
  muxdock_session_create_failed: "MuxDock 未能创建任务会话，任务已保存。",
  execution_ticket_expired: "执行准备预览已过期，请重新打开任务准备。",
  execution_agent_unavailable: "所选 Agent 的执行准备尚未接入。",
  execution_context_changed: "项目资料已经更新，请重新查看执行准备。",
  execution_already_pending: "这项任务已有执行记录，请先查看当前记录。",
  execution_dependencies_pending: "这项任务依赖的工作尚未验收。",
  execution_local_only: "目前执行准备仅支持本机工程。",
  execution_project_unavailable: "工程目录不可用或已变化，请核对工程位置。",
  execution_not_stopped: "请先确认原生会话和相关后台活动都已结束。",
  task_description_required: "写一句要做的事，就能保存任务。",
  context_invalid_request: "请检查所选来源和搜索条件。",
  context_unavailable: "项目资料记录不可用；存在登记时不会自动重建空记录。",
  context_not_found: "没有找到这个来源或导入版本。",
  context_not_linked: "这个工程已解除关联，无法访问它的资料。",
  context_local_only: "本轮资料导入仅支持 Local 工程。",
  context_stale_revision: "项目资料已有新版本，请重新预览。",
  context_source_unavailable: "来源目录不存在、不可读取或包含重定向，请检查范围。",
  context_source_changed: "来源在预览后发生变化，请重新预览再导入。",
  context_too_large: "所选资料或历史超过大小限制，请缩小范围；没有截断保存。",
  context_ticket_expired: "预览已过期。若之前已保存，可用原请求核对；新导入需要重新预览。",

  unauthorized: "访问凭据已失效，请用启动窗口里的完整地址重新打开。",
  origin_rejected: "请使用启动窗口提供的本机地址打开。",
  stale_revision: "数据已在另一处更新。请刷新后重新检查你的修改。",
  stale_configuration: "工程关联已更新。请刷新后重新提交。",
  stale_ledger: "目标或任务已在另一处更新。请刷新后重新检查修改。",
  invalid_request: "内容或引用无效，请检查表单。", invalid_input: "请检查名称和绝对目录路径。",
  unavailable: "读取或保存失败。若刚提交过保存，请核对结果或重试原请求。",
  response_unavailable: "暂时无法确认保存结果。请核对结果或重试原请求。",
  busy: "Orchestrator 正由另一个操作使用。可以稍后重试原请求。",
  scope_changed: "原 Orchestrator 目录或身份已变化，请重新打开正确的 Orchestrator。",
  workspace_in_use: "这个目录已属于一个 Orchestrator，请从已有 Orchestrator 中打开。",
  directory_overlaps_storage: "这个目录与应用内部索引目录重叠，请选一个独立的 Orchestrator 目录。",
  creation_ticket_expired: "创建请求已不在本次服务中。先查看原目录和 Orchestrator 列表，不能自动重建。",
  catalog_unavailable: "工程目录表不可读。可先创建空 Orchestrator，在 MuxDock Projects 登记工程后刷新。",
  catalog_not_v2: "工程目录表版本不支持，请先在 MuxDock Projects 保存工程。",
  catalog_changed: "工程目录表已变化，请重新载入后选择。", missing_project: "所选工程已不在目录表中。",
  request_conflict: "这个创建请求与已保存的登记冲突，请核对原 Orchestrator。",
  conflict: "修改与已保存的任务或消息冲突，请刷新并核对。",
  not_found: "没有找到对应记录，请刷新。", too_large: "内容超过当前大小限制，没有截断保存。",
  too_many_creations: "本次网页服务的创建请求数量已达上限。",
  unsupported_revision: "记录版本超出浏览器可精确表示的范围，已停止操作。",
  network_error: "连接中断或等待超时。提交过的保存可能已成功，请核对或重试原请求。",
};
