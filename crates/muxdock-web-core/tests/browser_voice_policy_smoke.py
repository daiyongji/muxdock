"""Exercise real HTTP microphone policy with the shipped page and a fake recognizer.

No room, microphone, speech service or external network is used.
"""
import functools
from html import unescape
import http.server
import json
import os
import re
import subprocess
import threading
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

repo = Path(__file__).resolve().parents[3]
web = Path(__file__).resolve().parents[1] / "web"
out = repo / "target/validation/20261019-voice-policy"
out.mkdir(parents=True, exist_ok=True)
candidates = [Path(os.environ.get("MUXDOCK_CHROME", "__not_configured__"))]
candidates += sorted((Path(os.environ.get("LOCALAPPDATA", "__not_configured__")) / "ms-playwright").glob(
    "chromium_headless_shell-*/chrome-win/headless_shell.exe"))
candidates += [Path("C:/Program Files/Google/Chrome/Application/chrome.exe")]
chrome = next((path for path in candidates if path.is_file()), None)
if chrome is None:
    raise RuntimeError("Set MUXDOCK_CHROME to a Chromium executable")

policy_header = next(line.split(":", 1)[1].strip()
    for line in (web / "security-headers.conf").read_text(encoding="utf-8").splitlines()
    if line.startswith("Permissions-Policy:"))
assert "microphone=(self)" in policy_header, "The shipping header must allow same-origin microphone access"
blocked_header = policy_header.replace("microphone=(self)", "microphone=()")
app = (web / "app.js").read_text(encoding="utf-8")
app = re.sub(r"^import .*?;\s*", "", app, count=1)
app = re.sub(r"boot\(\);\s*$", "", app)
speech_fixture = r'''
window.fixtureRecognitions = [];
window.webkitSpeechRecognition = undefined;
window.SpeechRecognition = class {
  constructor() { fixtureRecognitions.push(this); }
  start() {
    this.started = true;
    if (location.search.includes("sync-denied")) throw new DOMException("Embedder blocked speech", "NotAllowedError");
  }
  stop() { this.onend(); }
  abort() { this.aborted = true; }
};
'''
harness = r'''
(async () => {
  const failures = [];
  const expect = (ok, text) => { if (!ok) failures.push(text); };
  const params = new URLSearchParams(location.search);
  const blocked = params.get("policy") === "blocked";
  const scenario = params.get("scenario");
  const policy = document.permissionsPolicy || document.featurePolicy;
  expect(typeof policy?.allowsFeature === "function", "real browser policy API is available");
  const allowsMicrophone = policy?.allowsFeature("microphone");
  expect(allowsMicrophone === !blocked, "HTTP header changes the browser's effective microphone policy");
  reconnectAllowed = false;
  cachedInvite = "isolated-microphone-policy-" + location.search;
  await restoreDraftStore();
  sessionReady = true;
  terminalInput.disabled = false;
  terminalInput.value = "原有草稿";
  terminalInput.dispatchEvent(new InputEvent("input", { bubbles: true }));
  terminalInput.focus();
  terminalInput.setSelectionRange(1, 3);
  let sends = 0;
  socket = { readyState: WebSocket.OPEN, send() { sends += 1; } };
  joiner = { sendPaste() { sends += 1; }, sendKey() { sends += 1; } };
  voiceButton.click();
  if (blocked) {
    expect(fixtureRecognitions.length === 0, "denied page policy does not construct a recognizer");
    expect(document.activeElement === terminalInput, "policy denial does not change editor focus");
    expect(terminalInput.selectionStart === 1 && terminalInput.selectionEnd === 3, "policy denial keeps selection");
    expect(toast.textContent.includes("安全策略禁用了麦克风"), "policy denial explains the site policy");
  } else {
    const recognition = fixtureRecognitions[0];
    expect(recognition?.started, "same-origin policy permits the fake recognizer to start");
    if (scenario === "async-denied") recognition.onerror({ error: "not-allowed" });
    if (scenario === "async-denied" || scenario === "sync-denied") {
      expect(toast.textContent.includes("网页权限或内置浏览器限制"), "host denial has neutral actionable wording");
      expect(!toast.textContent.includes("未获得麦克风权限"), "denial is not misclassified as missing user permission");
      expect(recognition.aborted && !voiceSession, "failed recognition is cleaned up");
      expect(document.activeElement !== terminalInput, "failure does not reopen the software keyboard");
      const late = [{ transcript: "迟到结果" }]; late.isFinal = true;
      recognition.onresult({ results: [late] }); recognition.onend();
    } else {
      expect(document.activeElement !== terminalInput, "starting voice blurs the editor");
      const speech = [{ transcript: "“英国”" }]; speech.isFinal = true;
      recognition.onresult({ results: [speech] });
      expect(terminalInput.value === "原“英国”稿", "successful speech changes only the selected draft text");
      voiceButton.click();
      expect(!voiceSession, "explicit stop leaves an editable local draft");
    }
  }
  if (blocked || scenario !== "success") expect(terminalInput.value === "原有草稿", "denial retains the complete original draft");
  expect(!terminalInput.readOnly, "editor is never left locked after denial or stop");
  expect(sends === 0, "voice and permission errors never send terminal input");
  const result = document.createElement("pre");
  result.id = "policy-result"; result.hidden = true;
  result.textContent = JSON.stringify({ failures, allowsMicrophone, blocked, scenario,
    recognizers: fixtureRecognitions.length, sends });
  document.body.append(result);
})().catch(error => {
  const result = document.createElement("pre");
  result.id = "policy-result"; result.hidden = true;
  result.textContent = JSON.stringify({ failures: [String(error)] });
  document.body.append(result);
});
'''
page = (web / "index.html").read_text(encoding="utf-8")
page = page.replace('<link rel="stylesheet" href="/style.css">',
    "<style>" + (web / "style.css").read_text(encoding="utf-8") + "</style>")
page = page.replace('<script type="module" src="/app.js"></script>',
    "<script>" + speech_fixture + app + "\n" + harness + "</script>")
(out / "fixture.html").write_text(page, encoding="utf-8")


class PolicyHandler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        query = parse_qs(urlsplit(self.path).query)
        selected = blocked_header if query.get("policy") == ["blocked"] else policy_header
        self.send_header("Permissions-Policy", selected)
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def log_message(self, *_args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
    functools.partial(PolicyHandler, directory=str(out)))
threading.Thread(target=server.serve_forever, daemon=True).start()
results = []
cases = [("blocked", "blocked", "success"), ("allowed", "self", "success"),
    ("host-denied", "self", "async-denied"), ("start-denied", "self", "sync-denied")]
try:
    for name, policy, scenario in cases:
        url = f"http://127.0.0.1:{server.server_port}/fixture.html?policy={policy}&scenario={scenario}"
        command = [str(chrome), "--headless=new", "--disable-gpu", "--no-first-run",
            "--disable-background-networking", "--hide-scrollbars", "--force-device-scale-factor=1",
            "--virtual-time-budget=1000", "--dump-dom", "--window-size=390,844",
            f"--user-data-dir={out / (name + '-profile')}", f"--screenshot={out / (name + '.png')}", url]
        completed = subprocess.run(command, capture_output=True, timeout=50,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        dom = completed.stdout.decode("utf-8", errors="replace")
        match = re.search(r'<pre id="policy-result" hidden="">(.*?)</pre>', dom)
        if not match:
            (out / (name + ".html")).write_text(dom, encoding="utf-8")
            raise RuntimeError(name + ": missing result; " + completed.stderr.decode("utf-8", errors="replace")[-800:])
        result = json.loads(unescape(match.group(1)))
        result["case"] = name
        result["responsePolicy"] = blocked_header if policy == "blocked" else policy_header
        print(json.dumps(result, ensure_ascii=False), flush=True)
        results.append(result)
finally:
    server.shutdown()
(out / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")
assert all(not result["failures"] for result in results)
