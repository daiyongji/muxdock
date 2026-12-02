import test from "node:test";
import assert from "node:assert/strict";
import { snapshotHtml, compatible, revisions, planCommand, text, taskOperation, taskDefaults, defaultTaskProject, taskAgent, runDeliveryLabel, collectionSummary } from "../web/model.js";

test("exported arbitrary text cannot become HTML, script or a network URL", () => {
  const attack = '</style><script>globalThis.pwned=true</script><img src="https://foreign.invalid"><a href="file:///secret">';
  const html = snapshotHtml({ name: attack, projects: [attack], goals: [{ id: "g", objective: attack, acceptance: "完整\n验收" }],
    tasks: [{ id: "t", goal_id: "g", project_id: attack, objective: attack, scope: attack, acceptance: attack, phase: "ready" }], configuration_revision: 0, ledger_revision: 1 }, "2026-09-11");
  assert.ok(html.includes("&lt;script&gt;"));
  assert.ok(!html.includes("<script>"));
  assert.ok(!html.includes('<img src='));
  assert.ok(!html.includes('<a href='));
  assert.ok(html.includes("default-src 'none'"));
  assert.ok(html.includes("不会实时更新"));
  assert.ok(html.includes("完整\n验收"));
});
test("mixed snapshot revisions and imprecise numbers refuse edits", () => {
  const base = { config_revision: 1, ledger_revision: 2 };
  assert.throws(() => compatible(base, { config_revision: 2, ledger_revision: 2 }), /stale_revision/);
  assert.throws(() => compatible(base, { config_revision: 1, ledger_revision: 3 }), /stale_revision/);
  assert.throws(() => revisions({ config_revision: 1, ledger_revision: 2 ** 53 }), /unsupported_revision/);
});
test("frozen plan has stable identity and preserves exact multiline text", () => {
  const operation = { kind: "create_goal", goal_id: "goal", objective: "中文\n目标\n", acceptance: "完整" };
  const command = planCommand("manager", { config_revision: 3, ledger_revision: 6 }, operation, "stable-plan");
  const saved = JSON.stringify(command);
  const retry = JSON.parse(saved);
  assert.equal(retry.request.planning_id, "stable-plan");
  assert.equal(retry.request.operations[0].objective, "中文\n目标\n");
  assert.equal(retry.request.expected_configuration_revision, 3);
  assert.equal(retry.request.expected_ledger_revision, 6);
});
test("preview text is distinct from the full string", () => {
  assert.equal(text({ text: "preview", truncated: true, total_bytes: 800 }), "preview");
  assert.equal(text("full\n"), "full\n");
});

test("description-only tasks produce a complete independent plan with conservative defaults", () => {
  const objective = "修复登录页\n保留中文与末尾换行\n";
  const operation = taskOperation({ objective, project_id: "alpha" }, "task-one");
  const command = planCommand("manager", { config_revision: 2, ledger_revision: 7 }, operation, "one-save");
  const retry = JSON.parse(JSON.stringify(command));
  assert.deepEqual(retry.request.operations, [{ kind: "create_task", task_id: "task-one", goal_id: null, project_id: "alpha", spec: { objective, ...taskDefaults } }]);
  assert.equal(retry.request.planning_id, "one-save");
  assert.deepEqual(retry.request.messages, []);
  assert.deepEqual(retry.request.answers, []);
});
test("task defaults use the current linked project and reject absent membership", () => {
  assert.equal(defaultTaskProject(["alpha", "beta"], "beta"), "beta");
  assert.equal(defaultTaskProject(["alpha"], "unlinked"), "alpha");
  assert.equal(defaultTaskProject(["alpha", "beta"]), "alpha");
  assert.throws(() => defaultTaskProject([], "alpha"), /missing_project/);
});
test("optional task details preserve exact text and only empty fields use defaults", () => {
  const values = { objective: "  原任务\n", scope: "只改登录页\r\n保留样式\n", acceptance: " 手动验证成功与失败分支\n", project_id: "beta", goal_id: "goal" };
  const operation = taskOperation(values, "task-two");
  assert.deepEqual(operation.spec, { objective: values.objective, scope: values.scope, acceptance: values.acceptance });
  assert.equal(operation.goal_id, "goal");
  assert.deepEqual(taskOperation({ ...values, scope: " \n", acceptance: "" }, "blank-details").spec, { objective: values.objective, ...taskDefaults });
  for (const objective of ["", " \n\r\t", null]) {
    assert.throws(() => taskOperation({ ...values, objective }, "empty"), /task_description_required/);
  }
  assert.throws(() => taskOperation({ objective: "有描述但没有工程" }, "missing"), /missing_project/);
});
test("editing only the description retains saved details and the expected task revision", () => {
  const previous = { current_revision: 3, scope: "原范围\r\n", acceptance: "原验收\n" };
  assert.deepEqual(taskOperation({ objective: "补充说明\n" }, "original", previous), {
    kind: "revise_task", task_id: "original", expected_task_revision: 3,
    spec: { objective: "补充说明\n", scope: previous.scope, acceptance: previous.acceptance },
  });
  const edited = taskOperation({ objective: "补充说明", scope: "新范围\n", acceptance: "" }, "original", previous);
  assert.equal(edited.spec.scope, "新范围\n");
  assert.equal(edited.spec.acceptance, taskDefaults.acceptance);
  assert.throws(() => taskOperation({ objective: "修订" }, "original", { ...previous, current_revision: 2 ** 53 }), /unsupported_revision/);
});

test("task creation chooses an Agent or leaves it to the saved project preference", () => {
  assert.equal(taskAgent(""), null);
  assert.equal(taskAgent("auto"), null);
  assert.equal(taskAgent("ClaudeCode"), "ClaudeCode");
  assert.equal(taskAgent("Codex"), "Codex");
  assert.throws(() => taskAgent("shell"), /invalid_request/);
});
test("saved execution labels never infer consumption, start or stop from weaker facts", () => {
  const run = { retired_by: null, stored: { input_phase: null, native_launch_attempted: false, started: false, report_recorded: false } };
  assert.equal(runDeliveryLabel(run), "已准备，尚未投递");
  run.stored.native_launch_attempted = true;
  assert.equal(runDeliveryLabel(run), "已尝试启动，尚未投递");
  for (const [phase, expected] of [["Writing", "写入结果待核对"], ["Written", "已写入，尚未确认消费"], ["Consumed", "已确认消费，尚未提交"], ["Submitting", "提交结果待核对"], ["Submitted", "已提交，等待开工回执"], ["Uncertain", "投递结果待核对"]]) {
    run.stored.input_phase = phase;
    assert.equal(runDeliveryLabel(run), expected);
  }
  run.stored.input_phase = null;
  run.stored.delivery = "Sending";
  assert.equal(runDeliveryLabel(run), "写入结果待核对");
  run.stored.delivery = "Sent";
  assert.equal(runDeliveryLabel(run), "有写入记录，消费与提交状态待核对");
  run.stored.report_recorded = true;
  assert.equal(runDeliveryLabel(run), "已收到结果回执");
  run.retired_by = "unused-preparation-cancelled";
  assert.equal(runDeliveryLabel(run), "准备已取消");
});
test("receipt feedback retains partial progress and independent notification outcomes", () => {
  const summary = collectionSummary({ receipts: { available: false, committed: null }, messages: { available: false, committed: 2 }, notifications: { available: true, committed: 1 } });
  assert.match(summary, /原生观察：不可用/);
  assert.match(summary, /回执：已提交数量待核对，收取未完成/);
  assert.match(summary, /消息：新增 2，收取未完成/);
  assert.match(summary, /通知：新增 1/);
});
