"""Bounded real-socket test on disposable Manager data; never starts an Agent."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import threading
import urllib.error
import urllib.request


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", required=True)
    parser.add_argument("--output-root", required=True)
    args = parser.parse_args()
    root = Path(args.output_root).resolve()
    root.mkdir(parents=True, exist_ok=False)
    (root / "temp").mkdir()
    catalog = root / "projects.toml"
    alpha = root / "alpha"
    beta = root / "beta"
    alpha.mkdir()
    beta.mkdir()
    alpha_text = "alpha_only_context original_decision\n中文完整资料\n"
    beta_text = "beta_only_context separate_decision\n"
    (alpha / "MEMORY.md").write_text(alpha_text, encoding="utf-8")
    (beta / "MEMORY.md").write_text(beta_text, encoding="utf-8")
    alpha_original_bytes = (alpha / "MEMORY.md").read_bytes()
    beta_original_bytes = (beta / "MEMORY.md").read_bytes()
    catalog.write_text("version=2\n[[project]]\nid='smoke-project'\nname='网页验证工程'\ntarget='local'\npath=" + json.dumps(str(alpha)) + "\n[[project]]\nid='second-project'\nname='第二工程'\ntarget='local'\npath=" + json.dumps(str(beta)) + "\n", encoding="utf-8")
    env = dict(os.environ, TEMP=str(root / "temp"), TMP=str(root / "temp"), TMPDIR=str(root / "temp"))
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    checks = []
    web_root = Path(__file__).resolve().parents[1] / "web"

    def task_agent(value):
        script = """const { taskAgent } = await import(process.argv[1]);
let input = "";
for await (const chunk of process.stdin) input += chunk;
process.stdout.write(JSON.stringify(taskAgent(JSON.parse(input))));"""
        result = subprocess.run(["node", "--input-type=module", "-e", script, (web_root / "model.js").as_uri()],
            input=json.dumps(value), text=True, encoding="utf-8", capture_output=True,
            check=True, timeout=10, env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        return json.loads(result.stdout)

    def task_operation(values, task_id, previous=None):
        # Exercise the same adapter as the browser; do not duplicate its defaults.
        script = """const { taskOperation } = await import(process.argv[1]);
let input = "";
for await (const chunk of process.stdin) input += chunk;
process.stdout.write(JSON.stringify(taskOperation(...JSON.parse(input))));"""
        result = subprocess.run(["node", "--input-type=module", "-e", script, (web_root / "model.js").as_uri()],
            input=json.dumps([values, task_id, previous]), text=True, encoding="utf-8", capture_output=True,
            check=True, timeout=10, env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        return json.loads(result.stdout)

    def launch(extra):
        process = subprocess.Popen([args.executable, *extra, "--projects-file", str(catalog)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL,
            env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        lines = queue.Queue()
        def reader():
            for line in iter(process.stdout.readline, b""):
                lines.put(line.decode("utf-8").strip())
        threading.Thread(target=reader, daemon=True).start()
        try:
            line = lines.get(timeout=30)
            match = re.fullmatch(r"Orchestrator Web: (http://127\.0\.0\.1:\d+)/#key=([a-f0-9]{64})", line)
            if not match:
                raise AssertionError("missing local web startup address")
            return process, match[1], match[2]
        except BaseException:
            process.terminate()
            process.wait(timeout=10)
            raise

    def stop(process):
        if process.poll() is None:
            process.terminate()  # Only the exact, non-Agent child we still own.
        process.wait(timeout=10)
        process.stdout.close()
        process.stderr.close()

    def call(base, key, payload, origin=None, authorize=True):
        headers = {"Content-Type": "application/json", "Origin": origin or base}
        if authorize:
            headers["Authorization"] = "Bearer " + key
        request = urllib.request.Request(base + "/api", json.dumps(payload).encode(), headers, method="POST")
        try:
            with opener.open(request, timeout=10) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as error:
            return error.code, json.load(error)

    process, base, key = launch(["--registry", str(root / "registry")])
    try:
        for origin, auth, expected in [(None, False, 401), ("https://foreign.invalid", True, 403)]:
            status, _ = call(base, key, {"action": "bootstrap"}, origin, auth)
            assert status == expected
        assert not (root / "registry").exists()
        checks.append("unauthorized and foreign-origin requests rejected without storage")
        with opener.open(base + "/", timeout=10) as response:
            html = response.read().decode("utf-8")
            assert "Orchestrator" in html and key not in html
            assert "frame-ancestors 'none'" in response.headers["Content-Security-Policy"]
        for asset in ("app.js", "model.js", "style.css", "context.js"):
            with opener.open(base + "/" + asset, timeout=10) as response:
                assert response.status == 200 and response.read() == (web_root / asset).read_bytes()
        checks.append("embedded page and all assets served with CSP")
        status, boot = call(base, key, {"action":"bootstrap"})
        assert status == 200
        assert boot["data"]["projects"][0]["name"] == "网页验证工程"
        _, prepared = call(base, key, {"action":"prepare_create", "name":"网页验证 Orchestrator", "directory":str(root / "manager"), "agent":"Codex", "project_ids":["smoke-project","second-project"], "catalog_ticket":boot["data"]["catalog_ticket"]})
        command = {"action":"create", "ticket":prepared["data"]["ticket"]}
        status, created = call(base, key, command)
        assert status == 200, created
        manager_id = created["data"]["manager_id"]
        record = root / "manager" / ".muxdock" / "manager.json"
        before = record.read_bytes()
        _, replay = call(base, key, command)
        assert replay["data"]["historical"] and record.read_bytes() == before
        checks.append("single-directory creation and exact-ticket replay")
        custom_task = task_operation({"objective":"验证 Orchestrator 网页", "scope":"只使用自建测试资料\r\n保留原范围\n", "acceptance":"  Goal / Task / 消息可重新读取\n", "project_id":"smoke-project", "goal_id":"smoke-goal"}, "smoke-task")
        simple_task = task_operation({"objective":"修复登录页的报错\n保留末尾换行\n", "scope":"", "acceptance":"", "project_id":"second-project", "goal_id":""}, "simple-task")
        plan = {"action":"plan", "manager_id":manager_id, "request":{
            "planning_id":"http-smoke-plan", "expected_configuration_revision":0, "expected_ledger_revision":0,
            "operations":[{"kind":"create_goal", "goal_id":"smoke-goal", "objective":"交付可用的网页工作台", "acceptance":"真实保存并可重开"},
                custom_task, simple_task]}}
        status, planned = call(base, key, plan)
        assert status == 200, planned
        assert planned["data"]["delivery_attempted"] is False
        ledger = planned["data"]["ledger_revision"]
        _, replay = call(base, key, plan)
        assert replay["data"]["historical"]
        checks.append("real HTTP planning and persisted-ID replay without delivery")
        _, queued = call(base, key, {"action":"request", "manager_id":manager_id, "request":{"request_id":"smoke-followup", "expected_configuration_revision":0, "expected_ledger_revision":ledger,
            "message":{"kind":"follow_up", "task_id":"smoke-task", "task_revision":1, "run":None, "previous":None, "body":"保留自动化与渲染验收的区别。"}}})
        assert queued["ok"], queued
        ledger = queued["data"]["ledger_revision"]
        status, original_task = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"task", "task_id":"smoke-task"}})
        assert status == 200, original_task
        task_before = original_task["data"]["data"]
        edited_task = task_operation({"objective":"补充网页验证说明\n"}, "smoke-task", task_before)
        edit_plan = {"action":"plan", "manager_id":manager_id, "request":{
            "planning_id":"http-smoke-edit", "expected_configuration_revision":0, "expected_ledger_revision":ledger,
            "operations":[edited_task]}}
        status, edited = call(base, key, edit_plan)
        assert status == 200 and edited["data"]["delivery_attempted"] is False, edited
        ledger = edited["data"]["ledger_revision"]
        saved = record.read_bytes()
        _, old_replay = call(base, key, plan)
        assert old_replay["data"]["historical"] and record.read_bytes() == saved
        checks.append("description-only revision preserves custom details; old create retry cannot overwrite it")
        _, snap = call(base, key, {"action":"snapshot", "manager_id":manager_id, "expected_configuration_revision":0, "expected_ledger_revision":ledger})
        assert snap["ok"] and len(snap["data"]["tasks"]) == 2
        (root / "snapshot.json").write_text(json.dumps(snap["data"], ensure_ascii=False, indent=2), encoding="utf-8")
        for operation in [simple_task, edited_task]:
            saved_task = next(task for task in snap["data"]["tasks"] if task["id"] == operation["task_id"])
            for name, value in operation["spec"].items():
                assert saved_task[name] == value, (name, saved_task)
            assert saved_task["phase"] == "ready"
        assert next(task for task in snap["data"]["tasks"] if task["id"] == "simple-task")["goal_id"] is None
        assert edited_task["spec"]["scope"] == custom_task["spec"]["scope"]
        assert edited_task["spec"]["acceptance"] == custom_task["spec"]["acceptance"]
        (root / "task-commands.json").write_text(json.dumps([plan, edit_plan], ensure_ascii=False, indent=2), encoding="utf-8")
        checks.append("description-only and detailed tasks save through the browser adapter with exact text")
        before_context = record.read_bytes()
        def preview_context(project):
            status, preview = call(base, key, {"action":"context_discover", "manager_id":manager_id, "project_id":project, "expected_configuration_revision":0, "catalog_ticket":boot["data"]["catalog_ticket"]})
            assert status == 200, preview
            return preview["data"]
        def import_context(project, preview, request_id):
            command = {"action":"context_import", "manager_id":manager_id, "project_id":project, "request_id":request_id,
                "expected_context_revision":preview["context_revision"], "ticket":preview["ticket"], "source_ids":[s["id"] for s in preview["sources"]]}
            status, result = call(base, key, command)
            assert status == 200, result
            return command, result["data"]
        alpha_preview = preview_context("smoke-project")
        source_id = alpha_preview["sources"][0]["id"]
        context_command, imported = import_context("smoke-project", alpha_preview, "alpha-import-1")
        assert imported["context_revision"] == 1 and imported["imported"] == 1
        import_context("second-project", preview_context("second-project"), "beta-import-1")
        assert (alpha / "MEMORY.md").read_bytes() == alpha_original_bytes
        assert (beta / "MEMORY.md").read_bytes() == beta_original_bytes
        checks.append("two project memory imports preserve original source files")
        (alpha / "MEMORY.md").write_text("alpha_only_context updated_decision\n", encoding="utf-8")
        changed = preview_context("smoke-project")
        assert changed["sources"][0]["change"] == "changed"
        _, updated = import_context("smoke-project", changed, "alpha-import-2")
        assert updated["context_revision"] == 2
        (alpha / "MEMORY.md").unlink()
        missing = preview_context("smoke-project")
        assert missing["sources"][0]["state"] == "missing"
        _, removed = import_context("smoke-project", missing, "alpha-import-3")
        assert removed["context_revision"] == 3 and removed["unavailable"] == 1
        assert record.read_bytes() == before_context
        checks.append("refresh records changes and deletions while preserving execution ledger")
        preview_request = {"action":"execution_preview", "manager_id":manager_id, "catalog_ticket":boot["data"]["catalog_ticket"], "request":{
            "task_id":"simple-task", "task_revision":1, "expected_configuration_revision":0, "expected_ledger_revision":ledger, "agent":task_agent("")}}
        before_preview = record.read_bytes()
        status, preferred = call(base, key, preview_request)
        assert status == 200 and preferred["data"]["agent"] == "Codex" and not preferred["data"]["can_prepare"], preferred
        interactive_request = dict(preview_request, request=dict(preview_request["request"], transport="native_command", agent="Codex"))
        status, interactive = call(base, key, interactive_request)
        assert status == 200 and interactive["data"]["can_prepare"], interactive
        assert interactive["data"]["transport"] == "interactive" and interactive["data"]["delivery_blocker"] == "none", interactive
        assert record.read_bytes() == before_preview
        checks.append("legacy Codex command requests select interactive transport without launching")
        preview_request["request"]["agent"] = task_agent("ClaudeCode")
        status, prepared_execution = call(base, key, preview_request)
        assert status == 200 and prepared_execution["data"]["can_prepare"], prepared_execution
        preview = prepared_execution["data"]
        assert preview["context"]["project_id"] == "second-project"
        assert preview["context"]["sources"][0]["content"].encode("utf-8") == beta_original_bytes
        assert preview["delivery_blocker"] == "native_editor_confirmation_unavailable"
        assert record.read_bytes() == before_preview
        execution_command = {"action":"execution_prepare", "manager_id":manager_id, "request_id":preview["request_id"], "ticket":preview["ticket"]}
        status, execution = call(base, key, execution_command)
        assert status == 200 and not execution["data"]["delivery_attempted"], execution
        run_reference = execution["data"]["run"]
        ledger = execution["data"]["ledger_revision"]
        status, run_view = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"run", "run_id":run_reference["run_id"]}})
        assert status == 200, run_view
        frozen_input = run_view["data"]["data"]["input"]
        packet = json.loads(frozen_input)
        task_context = json.loads(packet["task_input"])
        assert task_context["context"] == preview["context"]
        assert packet["task"] == simple_task["spec"]
        assert not Path(packet["receipt_directory"]).exists()
        assert run_view["data"]["data"]["stored"]["input_phase"] is None
        assert not run_view["data"]["data"]["stored"]["native_launch_attempted"]
        (root / "worker-input.json").write_bytes(frozen_input.encode("utf-8"))
        before_retry = record.read_bytes()
        status, retry = call(base, key, execution_command)
        assert status == 200 and retry["data"]["historical"] and retry["data"]["run"] == run_reference
        assert record.read_bytes() == before_retry
        checks.append("task creation adapter selects Agent and automatically freezes task/materials into a Run without launch or inbox creation")
        (beta / "MEMORY.md").write_text("updated_beta_materials\n", encoding="utf-8")
        beta_updated_bytes = (beta / "MEMORY.md").read_bytes()
        import_context("second-project", preview_context("second-project"), "beta-import-2")
        assert record.read_bytes() == before_retry

    finally:
        stop(process)
    process, base, key = launch(["--orchestrator-directory", str(root / "manager")])
    try:
        status, overview = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"overview"}})
        assert status == 200, overview
        state = overview["data"]["data"]
        assert state["goals"] == 1 and state["tasks"] == 2 and state["messages"] == 1
        assert state["runs"] == 1 and state["local_native_launch_attempts"] == 0
        assert state["native_manager_session"] is None
        checks.append("new web process reopens one saved preparation; zero launches or native session")
        saved = record.read_bytes()
        status, execution_replay = call(base, key, execution_command)
        assert status == 200 and execution_replay["data"]["historical"] and execution_replay["data"]["run"] == run_reference, execution_replay
        _, original_run = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"run", "run_id":run_reference["run_id"]}})
        assert original_run["data"]["data"]["input"] == frozen_input
        assert record.read_bytes() == saved
        status, collected = call(base, key, {"action":"execution_collect", "manager_id":manager_id, "run":run_reference})
        assert status == 200, collected
        assert not collected["data"]["observations"]["available"]
        assert not collected["data"]["receipts"]["available"] and not collected["data"]["messages"]["available"]
        assert not collected["data"]["notifications"]["available"]  # No launch attempt exists for this preparation.
        assert collected["data"]["notifications"]["committed"] == 0
        assert record.read_bytes() == saved
        retire_command = {"action":"execution_retire", "manager_id":manager_id, "request":{
            "request_id":"cancel-unused-preparation", "expected_configuration_revision":0, "expected_ledger_revision":overview["data"]["ledger_revision"], "run":run_reference}}
        status, retired = call(base, key, retire_command)
        assert status == 200 and not retired["data"]["delivery_attempted"], retired
        saved = record.read_bytes()
        _, retired_replay = call(base, key, retire_command)
        assert retired_replay["data"]["historical"]
        _, original_preparation = call(base, key, execution_command)
        assert original_preparation["data"]["historical"] and original_preparation["data"]["run"] == run_reference
        assert record.read_bytes() == saved
        _, task_after_cancel = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"task", "task_id":"simple-task"}})
        assert task_after_cancel["data"]["data"]["phase"] == "ready"
        checks.append("original execution survives changed materials/restart, independent intake and cancellable unused preparation without replaying a launch")
        for command in [plan, edit_plan]:
            status, replay = call(base, key, command)
            assert status == 200 and replay["data"]["historical"], replay
            assert record.read_bytes() == saved
        for operation in [simple_task, edited_task]:
            status, reopened = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"task", "task_id":operation["task_id"]}})
            assert status == 200, reopened
            for name, value in operation["spec"].items():
                assert reopened["data"]["data"][name] == value
        checks.append("task defaults and exact custom details survive host restart and same-ID replay")
        status, replay = call(base, key, context_command)
        assert status == 200 and replay["data"]["historical"], replay
        assert replay["data"]["context_revision"] == 1
        for project, count in [("smoke-project", 1), ("second-project", 0)]:
            _, result = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"project_context", "project_id":project,
                "query":{"kind":"search", "revision":1, "query":"alpha_only_context", "limit":16}}})
            assert result["data"]["data"]["total_matches"] == count, result
        _, original = call(base, key, {"action":"read", "manager_id":manager_id, "query":{"view":"project_context", "project_id":"smoke-project", "query":{"kind":"source", "revision":1, "source_id":source_id}}})
        assert original["data"]["data"]["content"].encode("utf-8") == alpha_original_bytes
        assert (beta / "MEMORY.md").read_bytes() == beta_updated_bytes
        checks.append("context restart recovery, historical source reads and two-project isolation")
    finally:
        stop(process)
    summary = {"checks":checks, "passed":True, "rendered_acceptance":False, "real_agent_acceptance":False,
        "record_sha256":hashlib.sha256(record.read_bytes()).hexdigest(), "manager_id":manager_id}
    (root / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"passed":len(checks), "evidence":str(root), "rendered_acceptance":False}, ensure_ascii=False))


if __name__ == "__main__":
    main()
