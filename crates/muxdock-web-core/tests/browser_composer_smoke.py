"""Headless DOM smoke for the real browser composer; no real room or agent."""
import functools
import http.server
import json
import os
import re
import subprocess
import threading
from pathlib import Path

repo = Path(__file__).resolve().parents[3]
web = Path(os.environ.get("MUXDOCK_TEST_WEB_DIR", Path(__file__).resolve().parents[1] / "web"))
out = Path(os.environ.get("MUXDOCK_TEST_OUTPUT", repo / "target/validation/20261026-compact-chrome"))
out.mkdir(parents=True, exist_ok=True)
candidates = [Path(os.environ.get("MUXDOCK_CHROME", "__not_configured__"))]
candidates += sorted((Path(os.environ.get("LOCALAPPDATA", "__not_configured__")) / "ms-playwright").glob(
    "chromium_headless_shell-*/chrome-win/headless_shell.exe"))
candidates += [Path("C:/Program Files/Google/Chrome/Application/chrome.exe")]
chrome = next((p for p in candidates if p.is_file()), None)
if chrome is None:
    raise RuntimeError("Set MUXDOCK_CHROME to a Chromium executable")
app = (web / "app.js").read_text(encoding="utf-8")
app = re.sub(r"^import .*?;\s*", "", app, count=1)
app = re.sub(r"boot\(\);\s*$", "", app)
speech_fixture = r'''
// Never access a real microphone/service in the DOM smoke.
window.webkitSpeechRecognition = undefined;
window.SpeechRecognition = location.hash.includes("voice") ? class {
  constructor() { window.fixtureRecognition = this; }
  start() { this.started = true; }
  stop() { this.onend(); }
  abort() { this.aborted = true; }
} : undefined;
'''
harness = r'''
(async () => {
  const failures = [];
  let chromeMeasurements = null;
  const expect = (ok, text) => { if (!ok) failures.push(text); };
  const visible = element => element && element.getClientRects().length > 0
    && getComputedStyle(element).display !== "none";
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const key = name => terminalInput.dispatchEvent(new KeyboardEvent("keydown", {
    key: name, bubbles: true, cancelable: true,
  }));
  const edit = value => {
    terminalInput.value = value;
    terminalInput.dispatchEvent(new InputEvent("input", { inputType: "insertText", bubbles: true }));
  };
  const finish = () => {
    document.activeElement?.blur();
    const assertHeader = () => {
      const brand = document.querySelector(".brand-lockup").getBoundingClientRect();
      const status = statusText.getBoundingClientRect();
      const reconnect = reconnectButton.getBoundingClientRect();
      expect(status.left >= brand.right && status.right <= reconnect.left,
        "connection status never overlaps brand or reconnect button");
      expect(reconnect.right <= innerWidth && status.width > 0, "reconnect and status remain visible");
      expect(statusText.title === statusText.textContent && statusText.getAttribute("aria-label") === statusText.textContent,
        "full status remains available in title and accessible label");
    };
    const originalStatus = statusText.textContent;
    assertHeader();
    setStatus("连接失败：请检查网络并重新连接。Failed to connect to the shared session.", "error");
    assertHeader();
    expect(getComputedStyle(statusText).whiteSpace === "normal"
      && statusText.scrollHeight <= statusText.clientHeight + 1,
      "error status wraps visibly instead of being hidden or clipped");
    setStatus(originalStatus, "online");
    const bounds = terminalInput.getBoundingClientRect();
    const composer = document.querySelector(".terminal-composer").getBoundingClientRect();
    const send = enterButton.getBoundingClientRect();
    expect(!document.querySelector(".terminal-composer > [data-key='escape']"), "no main-bar Escape");
    expect(bounds.width >= (visible(voiceButton) ? 135 : 170), "usable text width");
    expect(composer.height <= 70, "empty composer is one compact row");
    expect(send.right >= innerWidth - 16, "send stays rightmost");
    expect(composer.bottom <= innerHeight + 1 && composer.bottom >= innerHeight - 3, "composer stays at bottom");
    expect(document.documentElement.scrollWidth <= innerWidth, "no page horizontal overflow");
    const result = document.createElement("pre");
    result.id = "smoke-result";
    result.hidden = true;
    result.textContent = JSON.stringify({ failures, width: innerWidth, height: innerHeight,
      inputWidth: bounds.width, composerHeight: composer.height, submissions: draftStore.submissions.length,
      chrome: chromeMeasurements });
    document.body.append(result);
  };
  reconnectAllowed = false;
  reportedLabInput = true;
  cachedInvite = "isolated-browser-fixture-" + location.hash;
  await restoreDraftStore();
  sessionReady = true;
  terminalInput.disabled = false;
  terminalInput.placeholder = "输入消息…";
  const frames = [], accepted = [];
  let nativeText = "", escapeCount = 0;
  socket = { readyState: WebSocket.OPEN, send(frame) {
    frames.push(frame);
    if (frame.kind === "escape" && ++escapeCount >= 2) nativeText = "PREVIOUS MESSAGE ";
    if (frame.kind === "paste" || frame.kind === "typed") { nativeText += frame.text; escapeCount = 0; }
    if (frame.kind === "key" && frame.bytes[0] === 13) { accepted.push(nativeText); nativeText = ""; escapeCount = 0; }
  } };
  joiner = {
    sendEscape: () => ({ kind: "escape" }),
    sendPaste: text => ({ kind: "paste", text }),
    sendKey: bytes => ({ kind: "key", bytes: Array.from(bytes) }),
    sendInput: text => ({ kind: "typed", text }),
    sendNamedKey: (name, state) => name === "escape" ? { kind: "escape" }
      : { kind: "key", name, bytes: keyBytes[name], state },
    scrollHistoryToLive: () => false,
  };
  terminal.textContent = Array.from({ length: 30 }, (_, index) => "Conversation line " + index).join("\n");
  fitTerminal();
  updateAttachmentControls();
  setStatus("Interactive session connected", "online");

  if (location.hash.includes("wechat")) {
    // ADR-0291: WeChat's long press shows this page's 粘贴 above the box.
    expect(/MicroMessenger/.test(navigator.userAgent), "the case runs with a WeChat user agent");
    navigator.clipboard.readText = async () => "长按粘贴的文字";
    terminalInput.focus();
    const box = terminalInput.getBoundingClientRect();
    const at = { pointerType: "touch", isPrimary: true, bubbles: true, cancelable: true,
      clientX: box.left + 40, clientY: box.top + box.height / 2 };
    terminalInput.dispatchEvent(new PointerEvent("pointerdown", at));
    await pause(500);
    const bubble = document.querySelector("#paste-bubble");
    const shown = bubble.getBoundingClientRect();
    expect(visible(bubble), "a long press shows 粘贴");
    expect(shown.bottom <= box.top && shown.bottom >= box.top - 12, "粘贴 sits just above the box");
    expect(shown.left >= 0 && shown.right <= innerWidth && Math.abs((shown.left + shown.right) / 2 - at.clientX) < 2,
      "粘贴 is centred on the finger and stays on screen");
    terminalInput.dispatchEvent(new PointerEvent("pointerup", at));
    const menu = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    terminalInput.dispatchEvent(menu);
    expect(menu.defaultPrevented && visible(bubble), "WeChat's own long-press menu is replaced");
    bubble.dispatchEvent(new PointerEvent("pointerdown", { ...at, clientX: shown.left + 5, clientY: shown.top + 5 }));
    bubble.click(); await pause(50);
    expect(terminalInput.value === "长按粘贴的文字" && !visible(bubble), "tapping 粘贴 pastes and closes it");
    expect(document.activeElement === terminalInput, "the box keeps focus, so the keyboard stays");
    clearComposer(); finish(); return;
  }

  if (location.hash.includes("telemetry")) {
    const metadata = { target_kind: "local", project_path: "D:\\git\\muxdock", model: "gpt-6.1-sol", effort: "xhigh",
      usage: { used_tokens: 481500, limit_tokens: 828400 },
      subscription: { five_hour_pct: null, week_pct: 2, week_resets_at: Date.now() / 1000 + 6 * 86400 },
      git: { branch: "main", dirty: true, changed_files: 1 } };
    renderAgentTelemetry(metadata, "Codex"); await pause(50);
    chromeMeasurements = { telemetryHeight: agentTelemetry.getBoundingClientRect().height,
      terminalTop: terminalViewport.getBoundingClientRect().top, terminalHeight: terminalViewport.clientHeight };
    expect(chromeMeasurements.telemetryHeight <= 36, "telemetry defaults to one compact row");
    const summary = document.querySelector("#agent-summary");
    if (!summary) { expect(false, "native details summary exists"); finish(); return; }
    expect(!agentTelemetry.open, "details are collapsed initially");
    expect(summary.textContent.includes("gpt-6.1-sol") && summary.textContent.includes("57%"), "compact values follow live metadata");
    edit("保留这条本地草稿");
    const before = frames.length;
    summary.click(); await pause(50);
    chromeMeasurements.expandedHeight = agentTelemetry.getBoundingClientRect().height;
    expect(agentTelemetry.open && visible(agentContextDetail) && visible(agentLocation), "details reveal tokens and target location");
    expect(agentContextDetail.textContent.includes("481.5k"), "full token details remain available");
    renderAgentTelemetry({ ...metadata, model: "gpt-6.1-sol-long-model-name-with-extra-configuration", usage: { used_tokens: 550000, limit_tokens: 828400 } }, "Codex");
    expect(agentTelemetry.open, "metadata updates preserve the user's expanded state");
    summary.click(); await pause(50);
    expect(!agentTelemetry.open && agentTelemetry.getBoundingClientRect().height <= 36, "collapse restores the compact row with long metadata");
    expect(terminalInput.value === "保留这条本地草稿" && frames.length === before, "telemetry toggling never edits drafts or sends terminal keys");
    clearComposer(); finish(); return;
  }

  if (location.hash.includes("input-colors")) {
    const pixel = value => {
      const canvas = document.createElement("canvas"); canvas.width = canvas.height = 1;
      const context = canvas.getContext("2d"); context.fillStyle = value; context.fillRect(0, 0, 1, 1);
      return Array.from(context.getImageData(0, 0, 1, 1).data).slice(0, 3);
    };
    const luminance = rgb => rgb.map(channel => {
      const value = channel / 255; return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
    }).reduce((sum, value, index) => sum + value * [.2126, .7152, .0722][index], 0);
    const shell = document.querySelector(".input-shell");
    const swatches = [];
    for (const [name, background, foreground] of [["dark", "#1e1e1e", "#d4d4d4"], ["light", "#ffffff", "#3b3b3b"]]) {
      terminalCard.style.setProperty("--terminal-bg", background);
      terminalCard.style.setProperty("--terminal-fg", foreground);
      const output = pixel(getComputedStyle(terminalViewport).backgroundColor);
      const input = pixel(getComputedStyle(shell).backgroundColor);
      const text = pixel(getComputedStyle(terminalInput).color);
      const left = luminance(input), right = luminance(text);
      expect((Math.max(left, right) + .05) / (Math.min(left, right) + .05) >= 4.5, name + " input text has readable contrast");
      expect(name === "dark" ? luminance(input) > luminance(output) && luminance(input) < .12
        : luminance(input) < luminance(output) && luminance(input) > .75, name + " input uses a related, distinct surface");
      swatches.push({ name, output, input, text });
    }
    terminalCard.style.setProperty("--terminal-bg", "#1e1e1e");
    terminalCard.style.setProperty("--terminal-fg", "#d4d4d4");
    chromeMeasurements = { inputColors: swatches };
    expect(frames.length === 0, "colour changes never send input");
    finish(); return;
  }

  if (location.hash.includes("sparse")) {
    const state = { cols: 80, rows: 40, scrollBack: 0, scrollbackRows: 2000,
      cursorRow: 8, cursorCol: 9, cursorVisible: true, title: "Fresh native Codex", tool: "Codex",
      lines: Array.from({ length: 40 }, (_, index) => index === 1 ? "OpenAI Codex"
        : index === 6 ? "› /resume resume a previous conversation" : index === 8 ? "› /resume"
          : index === 10 ? "Model · Ready" : "") };
    joiner.renderState = () => JSON.stringify({ ...state,
      cellRows: state.lines.map(line => Array.from(line, (character, column) => [column, 1, character, 0, -1, -1])) });
    joiner.scrollHistory = delta => {
      const before = state.scrollBack;
      state.scrollBack = Math.max(0, Math.min(state.scrollbackRows, before + delta));
      return before !== state.scrollBack;
    };
    joiner.scrollHistoryToLive = () => { const changed = state.scrollBack !== 0; state.scrollBack = 0; return changed; };
    renderTerminal(); await pause(50);
    edit("/"); edit("resume"); await pause(50);
    const viewport = terminalViewport.getBoundingClientRect();
    const menu = terminal.children[6].getBoundingClientRect();
    expect(menu.top >= viewport.top && menu.bottom <= viewport.bottom,
      "fresh native command menu remains visible above unused canonical rows");
    expect(state.scrollBack === 0 && terminal.childElementCount === 40,
      "command visibility changes scroll position without cropping or relocating the canonical grid");
    key("ArrowDown"); enterButton.click(); await pause(50);
    const after = terminal.children[6].getBoundingClientRect();
    expect(after.top >= terminalViewport.getBoundingClientRect().top,
      "native navigation keeps the current sparse menu visible");
    finish();
    return;
  }

  if (location.hash.includes("commands")) {
    currentSessionTool = "Codex";
    edit("/");
    expect(visible(terminalCommandControls), "slash exposes native command controls");
    expect(frames.length === 1 && frames[0].kind === "typed" && frames[0].text === "/",
      "slash is typed once, never pasted or submitted");
    edit("resume");
    key("ArrowDown");
    enterButton.click();
    expect(frames.at(-2).name === "arrow-down" && frames.at(-1).name === "enter",
      "keyboard selection and main Enter operate the native menu");
    expect(draftStore.submissions.length === 0, "command keys never become message submissions");
    const bounds = terminalCommandControls.getBoundingClientRect();
    expect(bounds.left >= 0 && bounds.right <= innerWidth, "native controls fit narrow screens");
    terminalCommandFinish.click();
    expect(!visible(terminalCommandControls), "message button returns to local drafts");
    const count = frames.length;
    edit("中文草稿 “英国”"); key("ArrowLeft"); key("Escape");
    expect(frames.length === count && terminalInput.value === "中文草稿 “英国”",
      "returning restores local caret and safe Escape");
    terminalCommandStart.click();
    expect(frames.length === count, "permission controls never inject a slash or clear a remote draft");
    expect(draftStore.draft === "中文草稿 “英国”", "permission controls persist the stashed message draft");
    const slash = new KeyboardEvent("keydown", {
      key: "/", code: "Slash", ctrlKey: true, bubbles: true, cancelable: true,
    });
    terminalInput.dispatchEvent(slash);
    const shortcut = terminalCommandControls.querySelector('[data-key="ctrl-/"]');
    expect(visible(shortcut), "Ctrl+/ is available without a physical keyboard");
    shortcut.click();
    expect(slash.defaultPrevented && frames.length === count + 2
      && frames.at(-2).name === "ctrl-/" && frames.at(-2).state === 8 && frames.at(-1).name === "ctrl-/",
      "keyboard and edit bar each forward Ctrl+/ once");
    key("ArrowDown");
    document.querySelector('[data-terminal-text="2"]').click();
    enterButton.click();
    expect(frames.at(-2).text === "2" && frames.at(-1).name === "enter", "permission digit and empty Enter reach remote");
    terminalCommandFinish.click();
    expect(terminalInput.value === "中文草稿 “英国”", "permission confirmation restores the exact original draft");
    clearComposer(); edit("/");
    finish();
    return;
  }

  if (location.hash.includes("fill")) {
    // ADR-0292: a large window shows the Host grid at the largest size at
    // which every column and row fits, instead of 13px in one corner.
    const state = { cols: 130, rows: 37, scrollBack: 0, scrollbackRows: 600, evictedRows: 0,
      title: "Fill fixture", tool: "Claude Code" };
    const text = index => ("Row " + index + " ").padEnd(state.cols, "-");
    joiner.renderState = () => JSON.stringify({ ...state,
      lines: Array.from({ length: state.rows }, (_, index) => text(index)),
      cellRows: Array.from({ length: state.rows }, (_, index) =>
        Array.from(text(index), (character, column) => [column, 1, character, 0, -1, -1])) });
    joiner.scrollHistory = delta => {
      const before = state.scrollBack;
      state.scrollBack = Math.max(0, Math.min(state.scrollbackRows, before + delta));
      return before !== state.scrollBack;
    };
    joiner.scrollHistoryToLive = () => { const changed = state.scrollBack !== 0; state.scrollBack = 0; return changed; };
    renderTerminal(); await pause(50);
    const style = getComputedStyle(terminalViewport);
    const box = terminalViewport.getBoundingClientRect();
    const inner = {
      left: box.left + parseFloat(style.paddingLeft),
      right: box.left + terminalViewport.clientWidth - parseFloat(style.paddingRight),
      top: box.top + parseFloat(style.paddingTop),
      bottom: box.top + terminalViewport.clientHeight - parseFloat(style.paddingBottom),
    };
    const first = terminal.firstElementChild.getBoundingClientRect();
    const last = terminal.lastElementChild.getBoundingClientRect();
    const lastCell = terminal.lastElementChild.lastElementChild.getBoundingClientRect();
    const widthLeft = inner.right - lastCell.right;
    const heightLeft = (inner.bottom - inner.top) - (last.bottom - first.top);
    expect(parseFloat(terminal.style.fontSize) > 13, "a large window grows the text past 13px");
    expect(widthLeft >= -0.5, "every Host column is visible");
    expect(first.top >= inner.top - 0.5 && last.bottom <= inner.bottom + 0.5,
      "every Host row is visible at the live tail");
    expect(heightLeft < last.height || widthLeft < (inner.right - inner.left) * 0.12,
      "the grid fills the viewport on one axis");
    chromeMeasurements = { fontSize: terminal.style.fontSize, widthLeft, heightLeft,
      inner: { width: inner.right - inner.left, height: inner.bottom - inner.top } };
    finish();
    return;
  }

  if (location.hash.includes("history")) {
    const state = { cols: 80, rows: 80, scrollBack: 0, scrollbackRows: 12000, evictedRows: 0,
      title: "History fixture", tool: "Codex" };
    joiner.renderState = () => JSON.stringify({ ...state,
      lines: Array.from({ length: state.rows }, (_, index) =>
        "Row " + (state.evictedRows + state.scrollbackRows - state.scrollBack + index)),
      cellRows: Array.from({ length: state.rows }, (_, index) => Array.from(
        "Row " + (state.evictedRows + state.scrollbackRows - state.scrollBack + index),
        (character, column) => [column, 1, character, 0, -1, -1])) });
    joiner.scrollHistory = delta => {
      const before = state.scrollBack;
      state.scrollBack = Math.max(0, Math.min(state.scrollbackRows, before + delta));
      return before !== state.scrollBack;
    };
    joiner.scrollHistoryToLive = () => { const changed = state.scrollBack !== 0; state.scrollBack = 0; return changed; };
    renderTerminal(); await pause(50);
    const height = terminalViewport.scrollHeight;
    terminalViewport.scrollTop = height / 3; handleTerminalViewportScroll(); await pause(50);
    expect(state.scrollBack > 0, "native scrollbar reaches retained history");
    const beforeTop = terminalViewport.scrollTop;
    const beforeRow = terminal.firstElementChild.textContent;
    state.scrollbackRows += 30; state.scrollBack += 30;
    renderTerminal(); await pause(50);
    expect(Math.abs(terminalViewport.scrollTop - beforeTop) <= 1, "new output pins the viewed content");
    expect(terminal.firstElementChild.textContent === beforeRow, "new output retains exact displayed history row");
    state.evictedRows += 10; state.scrollBack += 10;
    renderTerminal(); await pause(50);
    expect(terminal.firstElementChild.textContent === beforeRow, "capacity eviction keeps the same content anchor");
    terminalViewport.scrollTop = terminalViewport.scrollHeight;
    handleTerminalViewportScroll(); await pause(50);
    expect(state.scrollBack === 0, "dragging all the way down returns WASM to live history");
    const liveTop = terminalViewport.scrollTop;
    terminalViewport.scrollTop += 500; handleTerminalViewportScroll(); await pause(50);
    expect(terminalViewport.scrollTop === liveTop && state.scrollBack === 0,
      "wheel cannot reveal more history after scrollbar bottom");
    expect(terminal.lastElementChild.getBoundingClientRect().bottom <= terminalViewport.getBoundingClientRect().bottom,
      "last native row is actually visible at scrollbar bottom");
    expect(terminal.childElementCount === 80, "long histories retain a bounded DOM grid");
    finish();
    return;
  }

  if (location.hash.includes("voice")) {
    expect(visible(voiceButton), "supported browser shows standalone voice");
    terminalInput.focus();
    voiceButton.click();
    expect(document.activeElement !== terminalInput, "voice closes input keyboard focus");
    expect(terminalInput.readOnly && enterButton.disabled, "recording cannot submit incomplete text");
    const recording = window.fixtureRecognition;
    const speech = [{ transcript: "语音草稿" }]; speech.isFinal = true;
    recording.onresult({ results: [speech] });
    expect(terminalInput.value === "语音草稿", "voice fills visible local draft");
    expect(frames.length === 0, "voice never sends automatically");
    voiceButton.click();
    expect(!terminalInput.readOnly && !voiceSession, "stop returns to editable draft without focus");
    expect(document.activeElement !== terminalInput, "stop does not reopen keyboard");
    clearComposer();
    if (location.hash.includes("active")) voiceButton.click();
    finish();
    return;
  }
  expect(!visible(voiceButton), "unsupported browser preserves the compact original toolbar");

  if (location.hash.includes("uncertain")) {
    edit("断线后仍然可恢复的原文"); enterButton.click(); await pause(250);
    const record = draftStore.submissions.at(-1);
    expect(visible(recoveryIndicator), "unconfirmed queue shows compact plus marker");
    expect(terminalInput.value === "", "journal exists before the visible draft clears");
    edit("正在写的新草稿");
    const sent = frames.length;
    interruptComposerSubmission();
    expect(record.status === "uncertain" && terminalInput.value === "正在写的新草稿",
      "disconnect preserves both original record and newer draft separately");
    expect(toast.textContent.includes("上次提交未确认"), "post-queue disconnect explicitly explains uncertainty");
    terminalTools.open = true; document.querySelector(".recovery-group").open = true;
    document.querySelector('[data-submission="' + record.id + '"][data-recovery="review"]').click();
    expect(!visible(recoveryIndicator) && record.status === "reviewed", "manual review clears marker");
    expect(terminalInput.value === "正在写的新草稿" && frames.length === sent, "review does not alter or send draft");
    clearComposer();
    document.querySelector('[data-submission="' + record.id + '"][data-recovery="restore"]').click();
    expect(terminalInput.value === record.text && frames.length === sent, "reviewed original is still exactly recoverable");
    clearComposer();
    finish();
    return;
  }

  if (location.hash.includes("attachment-reload")) {
    if (!sessionStorage.getItem("reload-phase")) {
      attachmentQueue = [{ file: { name: "retained.png" } }];
      attachmentActive = true; attachmentBatchTotal = 1;
      applyAction({ kind: "attachment_complete", name: "retained.png",
        reference: ".muxdock/upload/retained.png", totalBytes: 100 });
      edit("图片说明保留");
      sessionStorage.setItem("reload-phase", "saved");
      location.reload();
      return;
    }
    expect(pendingAttachmentReferences.length === 1, "actual reload restores staged attachment identity");
    expect(pendingComposerSubmit?.state === "uncertain" && visible(composerActions), "attachments require review after refresh");
    submitComposer();
    expect(frames.length === 0, "refresh never reinjects the staged image or caption");
    resolveComposerReview(true);
    submitComposer(); await pause(250);
    expect(draftStore.attachments.length === 0 && pendingAttachmentReferences.length === 0,
      "reviewed completed submission clears persisted references by value");
    expect(frames.length === 2 && frames[0].text === "图片说明保留", "only caption and Enter, no duplicate reference");
    finish();
    return;
  }

  if (location.hash.includes("reload")) {
    if (!sessionStorage.getItem("reload-phase")) {
      edit("原文不能因刷新而消失");
      submitComposer();
      sessionStorage.setItem("reload-phase", "saved");
      location.reload();
      return;
    }
    expect(terminalInput.value === "原文不能因刷新而消失", "actual reload restores exact original");
    expect(pendingComposerSubmit?.state === "uncertain", "reload requires review");
    submitComposer();
    expect(frames.length === 0, "reload never replays text or Enter");
    expect(visible(composerActions), "review actions visible");
    resolveComposerReview(true);
    expect(!terminalInput.readOnly, "explicit review permits local editing");
    clearComposer();
    finish();
    return;
  }

  edit("“英国” *** 当前消息，保留完整顺序 ***");
  const original = terminalInput.value;
  for (let i = 0; i < 4; i += 1) { key("Escape"); sendKey("escape"); }
  expect(frames.length === 0, "four Escapes with a draft never reach native composer");
  expect(statusText.textContent === "Interactive session connected", "Escape never changes connection status");
  enterButton.click();
  await pause(250);
  expect(accepted.length === 1 && accepted[0] === original, "only exact current message is submitted");
  expect(terminalInput.value === "", "saved submission clears only after recovery copy exists");
  expect(draftStore.submissions[0].text === original, "recovery journal retains text");
  terminalInput.dispatchEvent(new InputEvent("beforeinput", { inputType: "insertParagraph", cancelable: true }));
  expect(accepted.length === 1, "late keyboard Send does not add Enter");
  for (let i = 0; i < 4; i += 1) sendKey("escape");
  expect(frames.filter(frame => frame.kind === "escape").length === 1, "explicit remote Escape cannot double-rewind");
  edit("第二条独立文字");
  submitComposer(); await pause(250);
  expect(accepted[1] === "第二条独立文字", "old message is not prepended");

  attachmentQueue = [{ file: { name: "old-photo.png" } }];
  attachmentBatchTotal = 1;
  attachmentBatchDone = 0;
  attachmentBatchFailed = 0;
  attachmentActive = true;
  applyAction({ kind: "attachment_complete", name: "old-photo.png",
    reference: ".muxdock/upload/old-photo.png", totalBytes: 100 });
  expect(!visible(uploadProgress), "completed upload has no 100 percent progress bar");
  expect(!uploadLabel.textContent.includes("old-photo"), "long old path leaves main panel immediately");
  edit("图片说明"); submitComposer(); await pause(250);
  expect(!visible(uploadStatus), "successful submission clears completed upload feedback");
  edit("下一轮纯文字"); submitComposer(); await pause(250);
  expect(draftStore.submissions.at(-1).references.length === 0, "old image is not attached to later text");
  expect(!visible(uploadStatus), "later text round has no stale image card");

  const firstId = draftStore.submissions[0].id;
  terminalTools.open = true;
  document.querySelector(".recovery-group").open = true;
  const restoreButton = document.querySelector('[data-submission="' + firstId + '"][data-recovery="restore"]');
  restoreButton.click();
  expect(terminalInput.value === original && !terminalTools.open, "real restore button restores exact text");
  const count = frames.length;
  edit("正在写的新草稿");
  recoverSubmission(firstId, "restore");
  expect(terminalInput.value === "正在写的新草稿" && frames.length === count, "restore does not merge or send");
  clearComposer();
  expect(uploadHistoryList.textContent.includes(".muxdock/upload/old-photo.png"), "upload details remain under plus");
  if (location.hash.includes("tools")) terminalTools.open = true;
  finish();
})().catch(error => {
  const result = document.createElement("pre");
  result.id = "smoke-result"; result.hidden = true;
  result.textContent = JSON.stringify({ failures: [String(error)] });
  document.body.append(result);
});
'''
html = (web / "index.html").read_text(encoding="utf-8")
html = html.replace('<link rel="stylesheet" href="/style.css">',
                    "<style>" + (web / "style.css").read_text(encoding="utf-8") + "</style>")
html = html.replace('<script type="module" src="/app.js"></script>',
                    "<script>" + speech_fixture + app + "\n" + harness + "</script>")
(out / "fixture.html").write_text(html, encoding="utf-8")


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
    functools.partial(QuietHandler, directory=str(out)))
threading.Thread(target=server.serve_forever, daemon=True).start()
results = []
cases = [
    ("phone-390", 390, 844, ""), ("phone-320", 320, 568, ""),
    ("phone-360", 360, 800, ""), ("keyboard", 390, 420, ""),
    ("small-keyboard", 320, 300, ""), ("desktop", 1440, 900, ""),
    ("tools", 390, 844, "tools"), ("reload", 390, 844, "reload"),
    ("voice-320", 320, 568, "voice"), ("voice-390", 390, 844, "voice-active"),
    ("voice-keyboard", 360, 420, "voice"), ("uncertain", 390, 844, "uncertain"),
    ("attachment-reload", 390, 844, "attachment-reload"),
    ("commands-320", 320, 568, "commands"),
    ("commands-keyboard", 390, 420, "commands"),
    ("commands-desktop", 1440, 900, "commands"),
    ("history-320", 320, 568, "history"),
    ("history-desktop", 1440, 900, "history"),
    ("fill-wide", 2504, 1340, "fill"), ("fill-half", 1250, 1340, "fill"),
    ("commands-sparse-320", 320, 568, "sparse"),
    ("commands-sparse-desktop", 1440, 900, "sparse"),
    ("telemetry-desktop", 1664, 880, "telemetry"),
    ("telemetry-390", 390, 844, "telemetry"),
    ("telemetry-320", 320, 568, "telemetry"),
    ("input-colors-desktop", 1664, 880, "input-colors"),
    ("input-colors-320", 320, 568, "input-colors"),
    ("wechat-longpress-390", 390, 844, "wechat"),
]
wechat_agent = ("Mozilla/5.0 (Linux; Android 14; Phone) AppleWebKit/537.36 (KHTML, like Gecko) "
                "Chrome/132.0.0.0 Mobile Safari/537.36 XWEB/1320275 MicroMessenger/8.0.55")
if os.environ.get("MUXDOCK_BROWSER_CASES"):
    selected = set(os.environ["MUXDOCK_BROWSER_CASES"].split(","))
    cases = [case for case in cases if case[0] in selected]
try:
    for name, width, height, fragment in cases:
        url = "http://127.0.0.1:" + str(server.server_port) + "/fixture.html#" + fragment
        command = [str(chrome), "--headless=new", "--disable-gpu", "--no-first-run",
            "--disable-background-networking", "--hide-scrollbars", "--force-device-scale-factor=1",
            "--virtual-time-budget=4000", "--dump-dom", f"--window-size={width},{height}",
            f"--user-data-dir={out / (name + '-profile')}", f"--screenshot={out / (name + '.png')}", url]
        if fragment == "wechat":
            command.insert(-1, "--user-agent=" + wechat_agent)
        completed = subprocess.run(command, capture_output=True, timeout=50,
                                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        dom = completed.stdout.decode("utf-8", errors="replace")
        match = re.search(r'<pre id="smoke-result" hidden="">(.*?)</pre>', dom)
        if not match:
            (out / (name + ".html")).write_text(dom, encoding="utf-8")
            raise RuntimeError(name + ": missing result; " + completed.stderr.decode("utf-8", errors="replace")[-800:])
        result = json.loads(match.group(1))
        result["case"] = name
        print(json.dumps(result, ensure_ascii=False), flush=True)
        results.append(result)
finally:
    server.shutdown()
(out / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")
assert all(not result["failures"] for result in results)
