export async function openProjectContext(host, projectId) {
  const { el, button, modal, toast } = host;
  const scope = host.scope();
  let serial = 0;
  let latest = null;
  const current = () => host.isCurrent() && host.scope().generation === scope.generation && host.scope().managerId === scope.managerId;
  const query = async value => {
    const result = await host.api({ action: "read", manager_id: scope.managerId,
      query: { view: "project_context", project_id: projectId, query: value } });
    if (!current()) throw new Error("context_view_changed");
    if (result.config_revision !== scope.configurationRevision) throw new Error("stale_configuration");
    return result.data;
  };
  const report = error => { if (error.message !== "context_view_changed" && current()) toast(host.explain(error)); };
  const label = state => ({ imported: "已保存", missing: "源文件已移除", unavailable: "暂时无法读取", too_large: "文件过大", not_text: "不支持的文本格式" })[state] ?? state;
  const date = milliseconds => new Date(milliseconds).toLocaleString("zh-CN");
  const locations = result => result.roots?.slice(1).map(r => r.path) ?? [];
  const sourceDetails = (root, hash) => el("details", { class: "section-gap" }, el("summary", {}, "来源信息"),
    el("p", { class: "detail-id" }, root), hash && el("p", { class: "detail-id" }, `文件指纹：${hash}`));

  async function show(revision) {
    const request = ++serial;
    try {
      const result = await query({ kind: "sources", ...(revision ? { revision } : {}) });
      if (request !== serial) return;
      const historical = revision != null && result.context_revision !== result.latest_revision;
      if (!historical) latest = result;
      const body = el("div", {});
      if (historical) body.append(el("p", { class: "note" }, "正在查看较早保存的资料。当前资料不会因此改变。"));
      if (!result.context_revision) {
        body.append(el("p", { class: "muted" }, "添加工程现有的记忆、说明和约束，供后续任务规划参考。"));
      } else {
        const searchInput = el("input", { type: "search", placeholder: "搜索项目资料…", "aria-label": "搜索项目资料", maxlength: "256" });
        const results = el("div", { class: "list" });
        const searchForm = el("form", { class: "filters" }, searchInput, el("button", { type: "submit" }, "搜索"));
        searchForm.addEventListener("submit", async e => {
          e.preventDefault(); const searchRequest = ++serial;
          try {
            const response = await query({ kind: "search", revision: result.context_revision, query: searchInput.value, limit: 16 });
            if (searchRequest !== serial) return;
            results.replaceChildren(el("p", { class: "muted tiny" }, `${response.total_matches} 个匹配文件${response.truncated ? "，显示前 16 个" : ""}`),
              ...response.results.map(hit => button([el("strong", {}, hit.path), el("p", {}, hit.excerpt),
                el("span", { class: "tiny muted" }, `第 ${hit.line} 行`)], () => readSource(result, hit.source_id, historical), "goal-card")));
          } catch (error) { report(error); }
        });
        body.append(searchForm, results, el("div", { class: "list section-gap" }, result.sources.map(source => button([
          el("div", { class: "goal-top" }, el("strong", {}, source.path), el("span", { class: "badge" }, label(source.state))),
        ], () => readSource(result, source.id, historical), "goal-card"))));
        if (result.discovery_limited) body.append(el("p", { class: "note" }, "还有部分资料未列出，可在“资料来源”中缩小查找范围。"));
      }
      const description = result.context_revision ? `${result.sources.length} 份资料 · ${historical ? "保存于" : "更新于"} ${date(result.imported_at_ms)}` : "还没有项目资料";
      const actions = historical ? [button("返回当前资料", () => show(), "primary")] : [
        button("资料来源", configure, "quiet", !host.canWrite()),
        latest?.versions?.length > 1 && button("历史记录", history, "quiet"),
        button(result.context_revision ? "更新资料" : "添加资料", () => discover(locations(latest), latest?.include_project_sources !== false), "primary", !host.canWrite()),
      ];
      modal(`${host.projectName(projectId)} · ${historical ? "历史资料" : "项目资料"}`, description, body, actions);
    } catch (error) { report(error); }
  }
  function history() {
    ++serial;
    const records = [...(latest?.versions ?? [])].reverse();
    modal("历史记录", "需要找回之前的内容时再查看。", el("div", { class: "list" }, records.map((record, index) => button([
      el("strong", {}, date(record.imported_at_ms)), el("span", { class: "badge" }, index === 0 ? "当前资料" : index === 1 ? "上一次保存" : "较早保存"),
    ], () => show(index === 0 ? undefined : record.revision), "goal-card"))), [button("返回当前资料", () => show())]);
  }
  async function readSource(saved, sourceId, historical) {
    const request = ++serial;
    try {
      const source = await query({ kind: "source", revision: saved.context_revision, source_id: sourceId });
      if (request !== serial) return;
      modal(source.source.path, `${historical ? "历史资料 · " : ""}${label(source.source.state)} · ${date(saved.imported_at_ms)}`, el("div", {},
        el("pre", { class: "full-text" }, source.content ?? "暂时没有可读取的内容，可以在历史记录中查找之前保存的资料。"),
        sourceDetails(source.root, source.source.hash)),
        [button("返回文件列表", () => show(historical ? saved.context_revision : undefined))]);
    } catch (error) { report(error); }
  }
  async function discover(roots, includeProject) {
    const request = ++serial;
    modal("查找项目资料", "正在读取所选来源…", el("p", { class: "muted" }, "完成后可以检查这次要更新的文件。"),
      [button("返回当前资料", () => show())]);
    try {
      const response = await host.api({ action: "context_discover", manager_id: scope.managerId, project_id: projectId,
        expected_configuration_revision: scope.configurationRevision, catalog_ticket: scope.catalogTicket,
        additional_roots: roots, include_project_sources: includeProject });
      if (current() && request === serial) preview(response);
    } catch (error) {
      if (current() && request === serial) {
        report(error);
        await show();
      }
    }
  }
  function configure() {
    ++serial;
    const include = el("input", { type: "checkbox", checked: latest?.include_project_sources !== false });
    const extra = el("textarea", { rows: "3", placeholder: "可选：每行一个记忆或文档目录", "aria-label": "附加记忆目录" });
    extra.value = locations(latest).join("\n");
    const form = el("div", {}, el("label", { class: "checklist" }, include, " 查找工程中的常用记忆和文档"),
      el("label", { class: "field" }, "其他资料目录（可选）", extra),
      el("p", { class: "note" }, "原文件保持不变。资料较多时，可以只选择需要的目录。"));
    modal("资料来源", "通常保留默认选项即可。", form,
      [button("返回", () => show()), button("查找资料", () => discover(extra.value.split(/\r?\n/).map(s => s.trim()).filter(Boolean), include.checked), "primary")]);
  }
  function preview(discovery) {
    ++serial;
    const selected = new Set(discovery.sources.filter(s => s.state === "imported" || s.change !== "new").map(s => s.id));
    const body = el("div", {});
    const summary = el("p", { class: "muted tiny" });
    const submit = button("保存资料", async () => {
      submit.disabled = true;
      try {
        await host.save({ action: "context_import", manager_id: scope.managerId, project_id: projectId,
          request_id: crypto.randomUUID(), expected_context_revision: discovery.context_revision,
          ticket: discovery.ticket, source_ids: [...selected] }, "项目资料已更新");
      } catch (error) { report(error); }
      finally { update(); }
    }, "primary");
    function update() {
      const bytes = discovery.sources.filter(s => selected.has(s.id) && s.state === "imported").reduce((n,s) => n+s.bytes, 0);
      summary.textContent = `已选 ${selected.size} 份资料${bytes > discovery.max_import_bytes ? "，内容过多，请减少选择后保存" : ""}`;
      submit.disabled = !selected.size || bytes > discovery.max_import_bytes || !host.canWrite();
    }
    body.append(summary, el("div", { class: "list section-gap" }, discovery.sources.map(source => {
      const check = el("input", { type: "checkbox", checked: selected.has(source.id), onChange: e => { if(e.target.checked) selected.add(source.id); else selected.delete(source.id); update(); } });
      return el("div", { class: "panel panel-body" }, el("label", { class: "actions" }, check, el("strong", {}, source.path),
        el("span", { class: "badge" }, source.state === "imported" ? ({ new:"新增",changed:"有更新",unchanged:"未变化" })[source.change] : label(source.state))),
        el("p", { class: "message-body" }, source.preview), sourceDetails(discovery.roots[source.root]?.path));
    })));
    if (discovery.limited) body.append(el("p", { class: "pending" }, "还有部分资料未列出，可返回“资料来源”缩小查找范围。"));
    update(); modal(latest?.context_revision ? "更新项目资料" : "添加项目资料", "选中需要保存的内容，原文件保持不变。", body,
      [button("资料来源", configure, "quiet"), button("返回当前资料", () => show()), submit]);
  }
  await show();
}
