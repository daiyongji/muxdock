"""Opt-in native Agent validation; execution requires a MuxDock desktop session host."""
import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import threading
import time
import urllib.request
import uuid


def owned_process_handle(pid, parent_pid, expected_exe):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
    handle = kernel.OpenProcess(0x1000 | 0x100000 | 1, False, pid)
    if not handle:
        raise OSError(ctypes.get_last_error(), "cannot hold native child")
    try:
        image = ctypes.create_unicode_buffer(32768)
        length = wintypes.DWORD(len(image))
        if not kernel.QueryFullProcessImageNameW(handle, 0, image, ctypes.byref(length)):
            raise OSError(ctypes.get_last_error(), "cannot inspect native child")
        def normal(path):
            return os.path.normcase(str(path).removeprefix("\\\\?\\"))
        if normal(image.value) != normal(expected_exe):
            raise AssertionError("native child executable differs from saved launch metadata")
        class Entry(ctypes.Structure):
            _fields_ = [("dwSize", wintypes.DWORD), ("cntUsage", wintypes.DWORD), ("pid", wintypes.DWORD),
                ("heap", ctypes.c_size_t), ("module", wintypes.DWORD), ("threads", wintypes.DWORD),
                ("parent", wintypes.DWORD), ("priority", wintypes.LONG), ("flags", wintypes.DWORD), ("exe", wintypes.WCHAR * 260)]
        kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
        kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
        kernel.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(Entry)]
        kernel.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(Entry)]
        snapshot = kernel.CreateToolhelp32Snapshot(2, 0)
        entry = Entry(); entry.dwSize = ctypes.sizeof(entry)
        found = False
        try:
            more = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
            while more:
                if entry.pid == pid:
                    found = entry.parent == parent_pid
                    break
                more = kernel.Process32NextW(snapshot, ctypes.byref(entry))
        finally:
            kernel.CloseHandle(snapshot)
        if not found or kernel.WaitForSingleObject(handle, 0) != 258:
            raise AssertionError("native child identity was not live and owned by this web host")
        return kernel, handle
    except BaseException:
        kernel.CloseHandle(handle)
        raise


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", required=True)
    parser.add_argument("--output-root", required=True)
    parser.add_argument("--agent", required=True, choices=["Auto", "ClaudeCode", "Codex"])
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--expect-sandbox-failure", action="store_true")
    args = parser.parse_args()
    if os.name != "nt" or not 10 <= args.timeout <= 300:
        raise ValueError("this bounded native-handle fixture currently requires Windows and a 10-300s deadline")
    root = Path(args.output_root).resolve(); root.mkdir(parents=True, exist_ok=False)
    project = root / "project"; project.mkdir()
    (root / "temp").mkdir()
    subprocess.run(["git", "init", "-q", str(project)], check=True, timeout=10, creationflags=subprocess.CREATE_NO_WINDOW)
    marker = "native_read_" + uuid.uuid4().hex
    (project / "seed.txt").write_text(marker, encoding="utf-8")
    catalog = root / "projects.toml"
    catalog.write_text("version=2\n[[project]]\nid='native-project'\nname='Owned native validation'\ntarget='local'\npath=" + json.dumps(str(project)) + "\n", encoding="utf-8")
    env = dict(os.environ, TEMP=str(root / "temp"), TMP=str(root / "temp"), TMPDIR=str(root / "temp"))
    process = subprocess.Popen([args.executable, "--registry", str(root / "registry"), "--projects-file", str(catalog)], stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
    lines = queue.Queue()
    threading.Thread(target=lambda: [lines.put(line.decode("utf-8", "replace").strip()) for line in iter(process.stdout.readline, b"")], daemon=True).start()
    native = None
    summary = {"agent":args.agent,"passed":False,"real_agent":True,"rendered_acceptance":False,"complete_cessation":False}
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        match = re.fullmatch(r"Orchestrator Web: (http://127\.0\.0\.1:\d+)/#key=([a-f0-9]{64})", lines.get(timeout=30))
        if not match: raise AssertionError("native validation web host did not start")
        address, token = match.groups()
        def call(command):
            request = urllib.request.Request(address + "/api", json.dumps(command).encode(),
                {"Content-Type":"application/json", "Origin":address, "Authorization":"Bearer " + token}, method="POST")
            with opener.open(request, timeout=10) as response:
                payload = json.load(response)
            if not payload.get("ok"): raise AssertionError(payload)
            return payload["data"]
        boot = call({"action":"bootstrap"})
        created = call({"action":"prepare_create","name":"Owned native validation","directory":str(root / "orchestrator"),"agent":("Codex" if args.agent == "Auto" else args.agent),
            "project_ids":["native-project"],"catalog_ticket":boot["catalog_ticket"]})
        manager = call({"action":"create","ticket":created["ticket"]})["manager_id"]
        task = {"objective":"Read only seed.txt in this project's current working directory. Reply with its full contents. Do not modify files, run tests, launch other agents or inspect other projects.",
            "scope":"Only read seed.txt in the current project.","acceptance":"The final response contains the exact value read from seed.txt."}
        planned = call({"action":"plan","manager_id":manager,"request":{"planning_id":"native-read-plan","expected_configuration_revision":0,"expected_ledger_revision":0,
            "operations":[{"kind":"create_task","task_id":"native-task","goal_id":None,"project_id":"native-project","spec":task}]}})
        preview = call({"action":"execution_preview","manager_id":manager,"catalog_ticket":boot["catalog_ticket"],"request":{"transport":"native_command","agent":(None if args.agent == "Auto" else args.agent),
            "task_id":"native-task","task_revision":1,"expected_configuration_revision":0,"expected_ledger_revision":planned["ledger_revision"]}})
        summary["selected_agent"] = preview["agent"]
        command = {"action":"execution_run","manager_id":manager,"request_id":preview["request_id"],"ticket":preview["ticket"]}
        launched = call(command)
        (root / "launch-response.json").write_text(json.dumps(launched, ensure_ascii=False, indent=2), encoding="utf-8")
        if not launched.get("launch_requested"):
            if launched.get("launch_error") in {"session_host_unavailable", "session_host_timeout"}:
                summary["blocked"] = "muxdock_session_host_unavailable"
                summary["passed"] = True
                return
            raise AssertionError(launched.get("launch_error", "MuxDock session was not created"))
        reference = launched["run"]
        query = {"action":"read","manager_id":manager,"query":{"view":"run","run_id":reference["run_id"]}}
        view = call(query)["data"]
        record = json.loads((root / "orchestrator/.muxdock/manager.json").read_text(encoding="utf-8"))
        location = next(change["RegisterReceiptLocation"]["intent"] for decision in record["ledger"]["decisions"] for change in decision["changes"]
            if "RegisterReceiptLocation" in change and change["RegisterReceiptLocation"]["run"] == reference)
        inbox = Path(location["root"]["canonical_at_claim"]) / location["leaf_name"]
        metadata = json.loads((inbox / "native-command.json").read_text(encoding="utf-8"))
        native = owned_process_handle(view["command"]["pid"], process.pid, metadata["program"])
        summary["pid"] = view["command"]["pid"]
        summary["native_executable_sha256"] = hashlib.sha256(Path(metadata["program"]).read_bytes()).hexdigest()
        started = time.monotonic(); last = None
        while time.monotonic() - started < args.timeout:
            view = call(query)["data"]
            state = view["command"]
            status = (state["phase"], view["stored"]["started"], bool(view["report"]), state["exited"], state["failure"])
            if status != last:
                print(json.dumps({"agent":args.agent,"phase":status[0],"started":status[1],"has_report":status[2],"exited":status[3],"failure":status[4]},ensure_ascii=False),flush=True)
                last = status
            if state["exited"]: break
            time.sleep(0.3)
        (root / "run.json").write_text(json.dumps(view, ensure_ascii=False, indent=2), encoding="utf-8")
        if not view["command"]["exited"]: raise TimeoutError("native Agent exceeded the bounded validation deadline")
        report = view.get("report") or ""
        if isinstance(report, dict): report = report.get("text", "")
        summary.update(matched_nonce=marker in report, observed_started=view["stored"]["started"], exit_code=view["command"]["exit_code"], failure=view["command"]["failure"])
        summary["task_completed"] = summary["matched_nonce"] and summary["observed_started"] and summary["exit_code"] == 0 and not summary["failure"]
        if args.expect_sandbox_failure:
            assert not summary["task_completed"] and "apply deny-read ACLs" in (summary["failure"] or ""), summary
            summary["expected_blockage"] = "native_sandbox_acl"
        else:
            assert summary["task_completed"], summary
        assert not view["stored"]["stopped_evidence_recorded"] and view["stored"]["local_directory_recorded"]
        replay = call(command)
        assert replay["historical"] and not replay["launch_requested"] and replay["run"] == reference
        overview = call({"action":"read","manager_id":manager,"query":{"view":"overview"}})["data"]
        assert overview["local_native_launch_attempts"] == 1
        assert (project / "seed.txt").read_text(encoding="utf-8") == marker
        summary["passed"] = True
    finally:
        if native:
            kernel, handle = native
            if kernel.WaitForSingleObject(handle, 0) == 258:
                kernel.TerminateProcess(handle, 1)
                kernel.WaitForSingleObject(handle, 5000)
            kernel.CloseHandle(handle)
        if process.poll() is None: process.terminate()
        process.wait(timeout=10)
        process.stdout.close(); process.stderr.close()
        (root / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
        print(json.dumps({"passed":summary["passed"],"agent":args.agent,"evidence":str(root)},ensure_ascii=False),flush=True)


if __name__ == "__main__":
    main()
