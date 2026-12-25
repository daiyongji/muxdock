import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const appPath = process.env.MUXDOCK_TEST_WEB_APP
  ?? new URL("../web/app.js", import.meta.url);
const source = await readFile(appPath, "utf8");
const names = ["markInputSent", "clearComposer", "resizeComposer", "sendTerminalKey", "sendKey", "specialKeyForEvent",
  "setComposerStatus", "completeComposerSubmit", "deferComposerEnter", "sendComposerEnter",
  "submitComposer", "updateAttachmentControls", "insertPastedText", "pasteFromClipboard", "handleTerminalPaste", "createDraftStore",
  "checkpointComposer", "interruptComposerSubmission", "resolveComposerReview", "recoverSubmission", "updateRecoveryIndicator",
  "canStartTerminalCommands", "startTerminalCommands", "finishTerminalCommands", "terminalCommandConnectionActive", "sendTerminalCommandText"];
const handlers = names.map(name => {
  const match = source.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^}`, "m"));
  assert.ok(match, `missing production handler: ${name}`);
  return match[0];
}).join("\n");

function inputHarness(options = {}) {
  const calls = [], statuses = [], sent = [], toasts = [], timers = [], uploads = [], listeners = {};
  const summary = { setAttribute(name, value) { this[name] = value; } };
  const stored = new Map();
  const storage = options.storage ?? { getItem: key => stored.get(key) ?? null,
    setItem: (key, value) => stored.set(key, value) };
  const input = { value: "", selectionStart: 0, selectionEnd: 0, readOnly: false, disabled: false,
    style: {}, scrollHeight: 44,
    focus() {}, setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
    addEventListener(type, fn) { listeners[type] = fn; } };
  const context = vm.createContext({
    Uint8Array,
    storage,
    document: { querySelectorAll: () => [] },
    terminalTools: { open: false, querySelector: () => summary }, voiceSession: null, updateVoiceControl() {},
    recoveryIndicator: { hidden: true }, submissionSummary: {},
    renderRecoveryHistory() { context.updateRecoveryIndicator(); },
    composerActions: { hidden: true },
    terminalCommandSession: null, currentSessionTool: "Codex",
    terminalCommandControls: { hidden: true }, terminalCommandStart: { disabled: true },
    attachmentActive: false, attachmentReading: false, attachmentQueue: [], pendingAttachmentReferences: [],
    uploadStatus: { classList: { contains: () => false } },
    WebSocket: { OPEN: 1 },
    socket: { readyState: 1, send: frame => sent.push(frame) },
    joiner: {
      sendEscape: state => { calls.push(["escape", state]); return "sealed-escape"; },
      sendKey: bytes => { calls.push(["raw", Array.from(bytes)]); return "sealed-raw"; },
      sendPaste: text => { calls.push(["paste", text]); return "sealed-paste"; },
    },
    setStatus: (message, kind = "pending") => statuses.push({ message, kind }),
    showToast: message => toasts.push(message),
    setTimeout: (fn, ms) => { timers.push({ fn, ms }); return timers.length; },
    clearTimeout() {},
    enqueueAttachments: (files, images) => uploads.push({ files: Array.from(files), images }),
    historyPageRows: () => 20, scrollTerminalHistory: () => true, scrollTerminalHistoryToLive: () => true,
    reportedLabInput: true, submittedInput: false, awaitingRoundTrip: false,
    composerValue: "", pendingComposerSubmit: null, sessionReady: true, composing: false,
    allowComposerLineBreak: false, beforeInputHandledByKeydown: null,
    attachmentButtons: [], enterButton: { disabled: false }, composerStatus: { hidden: true, textContent: "" },
    pasteButton: { disabled: false },
    navigator: { clipboard: { readText: async () => {
      if (options.clipboard instanceof Error) throw options.clipboard;
      return options.clipboard ?? "";
    } } },
    terminalInput: input,
  });
  vm.runInContext(source.match(/^const keyBytes = \{[^]*?^\};/m)[0], context);
  vm.runInContext(handlers, context, { filename: String(appPath) });
  vm.runInContext('draftStore = createDraftStore(storage, "room-a"); terminalInput.addEventListener("input", checkpointComposer);', context);
  for (const type of ["keydown", "beforeinput", "compositionstart", "compositionend"]) {
    const match = source.match(new RegExp(`^terminalInput.addEventListener\\("${type}", [^]*?\\}\\);`, "m"));
    assert.ok(match, `missing ${type} listener`);
    vm.runInContext(match[0], context);
  }
  const edit = value => { input.value = value; listeners.input({ inputType: "insertText" }); };
  const flushSubmit = () => {
    const due = timers.filter(timer => timer.ms === 200);
    timers.splice(0);
    due.forEach(timer => timer.fn());
  };
  const key = (key, extra = {}) => {
    let prevented = false;
    listeners.keydown({ key, ...extra, preventDefault() { prevented = true; }, stopPropagation() {} });
    return prevented;
  };
  const paste = (text, files = [], items = []) => {
    let prevented = false;
    context.handleTerminalPaste({ clipboardData: { files, items, getData: () => text },
      preventDefault() { prevented = true; } });
    return prevented;
  };
  return { context, storage, calls, statuses, sent, toasts, input, listeners, timers, uploads, edit, flushSubmit, key, paste };
}

function commandHarness() {
  const h = inputHarness();
  h.context.joiner.sendInput = text => { h.calls.push(["text", text]); return "sealed-text"; };
  h.context.joiner.sendNamedKey = (name, state) => { h.calls.push(["named", name, state]); return "sealed-key"; };
  return h;
}

test("typing slash opens the native menu and empty Enter confirms it without submitting a draft", () => {
  const h = commandHarness();
  h.edit("/");
  assert.deepEqual(h.calls, [["text", "/"]]);
  assert.equal(h.context.terminalCommandControls.hidden, false);
  assert.equal(h.context.enterButton.disabled, false);
  h.edit("resume");
  h.key("ArrowDown");
  h.key("Enter");
  h.listeners.beforeinput({ inputType: "insertParagraph", preventDefault() {} });
  h.flushSubmit();
  h.context.sendKey("enter");
  assert.deepEqual(h.calls, [["text", "/"], ["text", "resume"],
    ["named", "arrow-down", 0], ["named", "enter", 0], ["named", "enter", 0]]);
  assert.equal(h.context.draftStore.submissions.length, 0);
  assert.equal(h.input.value, "");
});

test("command mode preserves IME commits and paste boundaries without duplicate text or automatic Enter", () => {
  const h = commandHarness(); h.edit("/");
  h.listeners.compositionstart();
  h.input.value = "中文😀";
  h.listeners.input({ inputType: "insertCompositionText", isComposing: true });
  assert.equal(h.calls.length, 1);
  h.listeners.compositionend();
  h.listeners.input({ inputType: "insertText" });
  h.paste("“英国”\n下一行");
  assert.deepEqual(h.calls, [["text", "/"], ["text", "中文😀"], ["paste", "“英国”\n下一行"]]);
  assert.equal(h.context.draftStore.submissions.length, 0);
});

test("local prose, pasted slashes and attachment drafts keep their previous editor behavior", () => {
  const h = commandHarness();
  h.paste("/resume");
  assert.equal(h.calls.length, 0);
  h.key("ArrowLeft");
  assert.equal(h.calls.length, 0);
  h.context.clearComposer();
  h.context.pendingAttachmentReferences = [{ name: "photo", reference: "@photo" }];
  h.edit("/");
  assert.equal(h.context.terminalCommandSession, null);
  assert.equal(h.calls.length, 0);
  assert.equal(h.input.value, "/");
});

test("reconnect and send failure stop native commands without replaying slash or menu confirmation", () => {
  const h = commandHarness(); h.edit("/");
  h.context.socket = { readyState: 1, send: () => { throw new Error("stale command must not send"); } };
  h.key("Enter");
  assert.equal(h.context.terminalCommandSession, null);
  assert.deepEqual(h.calls, [["text", "/"]]);
  const failed = commandHarness(); failed.edit("/");
  failed.context.socket.send = () => { throw new Error("disconnected"); };
  failed.edit("未发送的命令查询");
  assert.equal(failed.context.terminalCommandSession, null);
  assert.equal(failed.context.draftStore.draft, "未发送的命令查询");
  assert.equal(failed.input.value, "未发送的命令查询");
});

test("command Escape retains double-rewind protection and returning to drafts sends no hidden keys", () => {
  const h = commandHarness(); h.edit("/");
  h.key("Escape"); h.key("Escape");
  assert.deepEqual(h.calls, [["text", "/"], ["named", "escape", 0]]);
  h.context.finishTerminalCommands();
  h.edit("普通草稿"); h.key("ArrowLeft");
  assert.equal(h.input.value, "普通草稿");
  assert.equal(h.calls.length, 2);
  h.key("Enter"); h.flushSubmit();
  assert.deepEqual(h.calls.slice(2), [["paste", "普通草稿"], ["named", "enter", 0]]);
});

test("permission controls preserve an existing draft and send digits and empty Return directly", () => {
  const h = commandHarness(); h.edit("还没写完的消息 “中国”");
  assert.equal(h.context.startTerminalCommands(), true);
  assert.equal(h.calls.length, 0, "entering terminal controls sends no slash or hidden key");
  assert.equal(h.context.draftStore.draft, "还没写完的消息 “中国”");
  h.key("ArrowDown"); h.edit("2"); h.context.sendKey("enter");
  assert.deepEqual(h.calls, [["named", "arrow-down", 0], ["text", "2"], ["named", "enter", 0]]);
  assert.equal(h.context.draftStore.draft, "还没写完的消息 “中国”");
  h.context.finishTerminalCommands();
  assert.equal(h.input.value, "还没写完的消息 “中国”");
  assert.equal(h.context.draftStore.submissions.length, 0);
});

test("terminal edit keys move and delete in the remote input and leave the stashed draft alone", () => {
  // A draft typed on the desktop lives in the agent's own input box. From a
  // phone, terminal edit mode reaches it with ← → ⌫ instead of the local draft.
  const h = commandHarness(); h.edit("手机上的草稿");
  assert.equal(h.context.startTerminalCommands(), true);
  for (const name of ["arrow-left", "arrow-left", "backspace", "arrow-right"]) h.context.sendKey(name);
  h.edit("改");
  assert.deepEqual(h.calls, [
    ["named", "arrow-left", 0], ["named", "arrow-left", 0], ["named", "backspace", 0],
    ["named", "arrow-right", 0], ["text", "改"],
  ]);
  assert.equal(h.context.draftStore.draft, "手机上的草稿");
  h.context.finishTerminalCommands();
  assert.equal(h.input.value, "手机上的草稿");
});

test("Ctrl+/ reaches the terminal once per press and leaves local drafts alone", () => {
  const h = commandHarness();
  h.edit("draft");
  const ctrl = { ctrlKey: true, code: "Slash" };
  assert.equal(h.key("/", ctrl), false);
  assert.equal(h.context.startTerminalCommands(), true);
  assert.equal(h.key("/", { ...ctrl, isComposing: true }), false);
  assert.equal(h.key("/", { ...ctrl, altKey: true }), false);
  assert.equal(h.key("/", ctrl), true);
  assert.equal(h.key("/", { ...ctrl, repeat: true }), true);
  h.context.sendKey("ctrl-/");
  assert.deepEqual(h.calls, [["named", "ctrl-/", 8], ["named", "ctrl-/", 0]]);
  delete h.context.joiner.sendNamedKey;
  h.key("/", ctrl);
  assert.deepEqual(h.calls.at(-1), ["raw", [0x1f]]);
  h.context.finishTerminalCommands();
  assert.equal(h.input.value, "draft");
});

test("the terminal edit bar offers ← → ⌫ and Ctrl+/ and keeps the textarea focused", async () => {
  const html = await readFile(new URL("../web/index.html", import.meta.url), "utf8");
  const bar = html.match(/<div id="terminal-command-controls"[^]*?<\/div>/)[0];
  for (const key of ["arrow-left", "arrow-right", "backspace", "ctrl-/"]) {
    assert.match(bar, new RegExp(`data-key="${key}"`), `missing ${key} button`);
  }
  assert.match(html, /id="terminal-command-start"[^>]*>在终端里编辑/);
  assert.match(source, /terminalCommandControls\.addEventListener\("pointerdown"[^]*?preventDefault\(\)/);
});

test("a failed terminal edit cannot overwrite or merge with the stashed message draft", () => {
  const h = commandHarness(); h.edit("原来的消息草稿"); h.context.startTerminalCommands();
  h.context.socket.send = () => { throw new Error("closed"); };
  h.edit("菜单查询");
  assert.equal(h.input.value, "原来的消息草稿");
  assert.equal(h.context.draftStore.draft, "原来的消息草稿");
  assert.equal(h.context.draftStore.submissions.at(-1).text, "菜单查询");
  assert.equal(h.context.draftStore.submissions.at(-1).status, "uncertain");
});

test("only explicit terminal Escape reaches WASM; repeated Escape cannot rewind the conversation", () => {
  const h = inputHarness();
  for (let i = 0; i < 4; i += 1) {
    h.context.sendKey("escape");
    h.key("Escape");
  }
  assert.deepEqual(h.calls, [["escape", 0]]);
  assert.equal(h.context.draftStore.escapeSent, true);
  assert.deepEqual(h.statuses, [], "terminal keys do not masquerade as connection transitions");
});

test("disconnect after queueing marks the original uncertain without replacing a newer local draft", () => {
  const h = inputHarness();
  h.edit("需要保留的上一条原文"); h.key("Enter"); h.flushSubmit();
  assert.equal(h.input.value, "");
  const record = h.context.draftStore.submissions.at(-1);
  h.edit("正在编辑的新消息");
  const sent = h.sent.length;
  h.context.interruptComposerSubmission();
  assert.equal(record.status, "uncertain");
  assert.equal(h.input.value, "正在编辑的新消息");
  assert.equal(h.context.draftStore.draft, "正在编辑的新消息");
  assert.match(h.toasts.at(-1), /上次提交未确认/);
  const notices = h.toasts.length;
  h.context.interruptComposerSubmission();
  assert.equal(h.toasts.length, notices, "repeat offline/close events do not repeat the same notice");
  h.context.recoverSubmission(record.id, "restore");
  assert.equal(h.input.value, "正在编辑的新消息", "recovery cannot mix with current draft");
  h.edit(""); h.context.recoverSubmission(record.id, "restore");
  assert.equal(h.input.value, "需要保留的上一条原文");
  assert.equal(h.sent.length, sent, "review/recovery never replays input");
});

test("unconfirmed submissions light the plus marker; explicit review clears it without changing drafts or sending", () => {
  const h = inputHarness();
  h.edit("核对前保留"); h.key("Enter"); h.flushSubmit();
  const record = h.context.draftStore.submissions.at(-1);
  assert.equal(h.context.recoveryIndicator.hidden, false);
  assert.match(h.context.submissionSummary.textContent, /1 条待核对/);
  h.edit("新草稿");
  const sent = h.sent.length;
  h.context.recoverSubmission(record.id, "review");
  assert.equal(record.status, "reviewed");
  assert.equal(h.context.recoveryIndicator.hidden, true);
  assert.equal(h.input.value, "新草稿");
  assert.equal(h.sent.length, sent);
  h.context.interruptComposerSubmission();
  assert.equal(record.status, "reviewed", "later disconnect cannot undo explicit review");
  assert.equal(h.context.createDraftStore(h.storage, "room-a").submissions.at(-1).status, "reviewed");
});

test("image-only submission atomically retires persisted attachment references while retaining its recovery record", () => {
  const h = inputHarness();
  const reference = { name: "photo.png", reference: ".muxdock/upload/photo.png" };
  h.context.pendingAttachmentReferences = [reference];
  h.context.draftStore.saveAttachments([reference]);
  h.key("Enter"); h.flushSubmit();
  assert.deepEqual(h.calls, [["raw", [13]]]);
  const restored = h.context.createDraftStore(h.storage, "room-a");
  assert.equal(restored.attachments.length, 0);
  assert.equal(restored.submissions.at(-1).references[0].reference, reference.reference);
});

test("typing then pressing Escape four times preserves the exact next message without remote history edits", () => {
  const h = inputHarness();
  h.edit("“英国” *** 新消息，不要混入旧消息 ***");
  for (let i = 0; i < 4; i += 1) {
    h.key("Escape");
    h.context.sendKey("escape");
  }
  h.key("Escape", { ctrlKey: true, altKey: true, shiftKey: true });
  assert.deepEqual(h.sent, []);
  const original = h.input.value;
  h.key("Enter");
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", original], ["raw", [13]]]);
  assert.equal(h.context.draftStore.submissions.at(-1).text, original);
});

test("silent terminal input leaves the connection status alone and later explicit keys can send", () => {
  const h = inputHarness();
  h.context.sendKey("escape");
  h.context.sendKey("terminal-enter");
  assert.deepEqual(h.statuses, []);
  assert.deepEqual(h.calls.at(-1), ["raw", [13]]);
});

test("a rejected Escape send does not report successful input", () => {
  const h = inputHarness();
  h.context.joiner.sendEscape = () => { throw new Error("not active"); };
  assert.equal(h.context.sendTerminalKey([27], "escape"), false);
  assert.deepEqual(h.sent, []);
  assert.deepEqual(h.statuses, []);
});

test("clipboard shortcuts, cursor keys and editing shortcuts stay entirely local", () => {
  const h = inputHarness();
  h.edit("“中国”");
  for (const [key, modifiers] of [
    ["v", { ctrlKey: true }], ["V", { ctrlKey: true, shiftKey: true }], ["v", { metaKey: true }],
    ["Insert", { shiftKey: true }], ["ArrowLeft", {}], ["ArrowRight", {}], ["Home", {}], ["End", {}],
    ["Backspace", {}], ["Delete", {}], ["a", { ctrlKey: true }], ["c", { ctrlKey: true }],
    ["x", { ctrlKey: true }], ["z", { ctrlKey: true }],
  ]) assert.equal(h.key(key, modifiers), false);
  assert.deepEqual(h.sent, []);
});

test("edits and multiline quotes stay local until Enter sends the final text once", () => {
  const h = inputHarness();
  h.edit("但是我发现手机，当时选中可以复制。");
  h.edit("问题6：“中国”；但是我发现手机，当时选中可以复制。");
  h.edit("问题6：“中国”；\n我发现手机可以复制😀。");
  const expected = h.input.value;
  assert.deepEqual(h.sent, []);
  h.key("Enter");
  assert.deepEqual(h.calls, [["paste", expected]]);
  assert.equal(h.input.readOnly, true);
  h.key("Enter");
  h.context.sendKey("arrow-left");
  assert.equal(h.calls.length, 1);
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", expected], ["raw", [13]]]);
  assert.equal(h.input.value, "");
  assert.equal(h.input.readOnly, false);
});

test("Shift+Enter adds a local line and IME confirmation cannot submit", () => {
  const h = inputHarness();
  h.edit("中文");
  assert.equal(h.key("Enter", { shiftKey: true }), false);
  let prevented = false;
  h.listeners.beforeinput({ inputType: "insertLineBreak", preventDefault() { prevented = true; } });
  assert.equal(prevented, false);
  h.edit("中文\n“中国”");
  h.listeners.compositionstart();
  h.key("Enter");
  h.context.submitComposer();
  h.listeners.compositionend();
  h.key("Enter", { keyCode: 229 });
  assert.deepEqual(h.sent, []);
});

test("mobile Enter submits once and does not duplicate a physical Enter", () => {
  const h = inputHarness();
  h.edit("“中国”");
  h.key("Enter");
  h.listeners.beforeinput({ inputType: "insertParagraph", preventDefault() {} });
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", "“中国”"], ["raw", [13]]]);
  h.edit("mobile draft");
  h.context.beforeInputHandledByKeydown = null;
  h.listeners.beforeinput({ inputType: "insertParagraph", preventDefault() {} });
  h.flushSubmit();
  assert.deepEqual(h.calls.slice(-2), [["paste", "mobile draft"], ["raw", [13]]]);
});

test("clipboard text inserts at the local selection without sending or submitting", () => {
  const h = inputHarness();
  h.edit("before after"); h.input.setSelectionRange(7, 12);
  assert.equal(h.paste("“中国”\r\n😀"), true);
  assert.equal(h.input.value, "before “中国”\n😀");
  assert.deepEqual(h.sent, []);
});

test("image-only and explicit file clipboard use uploads while rich text remains a draft", () => {
  const h = inputHarness();
  const image = { name: "screenshot.png", type: "image/png" };
  h.paste("", [], [{ kind: "file", getAsFile: () => image }]);
  assert.deepEqual(h.uploads, [{ files: [image], images: true }]);
  h.paste("聊天内容", [image]);
  assert.equal(h.input.value, "聊天内容");
  assert.equal(h.uploads.length, 1);
  const file = { name: "report.pdf", type: "application/pdf" };
  h.paste("report.pdf", [file]);
  assert.deepEqual(h.uploads.at(-1), { files: [file], images: false });
  assert.deepEqual(h.sent, []);
});

test("offline or rejected paste keeps the complete editable draft", () => {
  const h = inputHarness();
  h.context.socket.readyState = 3;
  h.paste("“中国”\nlocal draft");
  h.key("Enter");
  assert.equal(h.input.value, "“中国”\nlocal draft");
  assert.deepEqual(h.sent, []);
  h.context.socket.readyState = 1;
  h.context.joiner.sendPaste = () => { throw new Error("inactive"); };
  h.key("Enter");
  assert.equal(h.input.value, "“中国”\nlocal draft");
  assert.equal(h.input.readOnly, false);
  assert.equal(h.context.pendingComposerSubmit, null);
});

test("a socket race after paste isolates the original draft instead of merging the next message", () => {
  const h = inputHarness();
  h.context.socket.send = () => { throw new Error("socket closed after paste"); };
  h.edit("第一条原文");
  h.key("Enter");
  assert.equal(h.context.pendingComposerSubmit.state, "uncertain");
  assert.equal(h.input.readOnly, true);
  assert.match(h.toasts.at(-1), /消息发送未确认/);
  const original = h.input.value;
  h.context.resolveComposerReview(true);
  assert.equal(h.input.value, original);
  assert.equal(h.context.pendingComposerSubmit, null);
});

test("reconnect between paste and Enter cancels automatic submit and never replays text", () => {
  const h = inputHarness();
  h.edit("one original draft"); h.key("Enter");
  h.context.socket = { readyState: 1, send: frame => h.sent.push(frame) };
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", "one original draft"]]);
  assert.equal(h.context.pendingComposerSubmit.state, "uncertain");
  assert.equal(h.input.value, "one original draft");
  h.key("Enter");
  assert.deepEqual(h.calls, [["paste", "one original draft"]]);
  assert.equal(h.input.value, "one original draft");
  h.context.resolveComposerReview(true);
  assert.equal(h.input.readOnly, false);
  assert.equal(h.context.draftStore.submissions.at(-1).text, "one original draft");
});

test("failed Enter can retry Enter only without duplicating the queued text", () => {
  const h = inputHarness();
  h.edit("“中国”"); h.key("Enter");
  h.context.socket.send = () => { throw new Error("connection closed"); };
  h.flushSubmit();
  assert.equal(h.input.value, "“中国”");
  assert.equal(h.context.pendingComposerSubmit.state, "needs-enter");
  h.context.socket.send = frame => h.sent.push(frame);
  h.key("Enter");
  assert.equal(h.calls.filter(call => call[0] === "paste").length, 1);
  assert.equal(h.input.value, "");
});

test("explicit remote navigation leaves an unsent local draft untouched", () => {
  const h = inputHarness();
  h.edit("local draft"); h.context.sendKey("arrow-left");
  assert.equal(h.input.value, "local draft");
  assert.deepEqual(h.calls, [["raw", [27, 91, 68]]]);
});

test("history shortcuts work with an empty draft and leave draft selection local", () => {
  const h = inputHarness();
  assert.equal(h.key("PageUp", { shiftKey: true }), true);
  h.edit("local draft");
  assert.equal(h.key("PageUp", { shiftKey: true }), false);
  assert.deepEqual(h.sent, []);
});

test("reviewing an interrupted submit preserves the draft without sending Ctrl-C or a delayed Enter", () => {
  const h = inputHarness();
  h.edit("draft to keep"); h.key("Enter");
  h.context.sendKey("ctrl-c");
  h.context.interruptComposerSubmission();
  h.context.resolveComposerReview(true);
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", "draft to keep"]]);
  assert.equal(h.input.value, "draft to keep");
  assert.equal(h.input.readOnly, false);
});

test("releasing a terminal text selection preserves it for copying; a plain click focuses input", () => {
  const inside = {};
  const outside = {};
  let focused = 0;
  let selection = { isCollapsed: false, anchorNode: inside, focusNode: inside };
  const context = vm.createContext({
    pendingComposerSubmit: null, voiceSession: null,
    window: { getSelection: () => selection },
    terminalViewport: { contains: (node) => node === inside },
    terminalInput: { focus: () => { focused += 1; } },
  });
  const handler = source.match(/^function focusTerminalInputUnlessSelecting\([^]*?^}/m);
  assert.ok(handler);
  vm.runInContext(handler[0], context);
  context.focusTerminalInputUnlessSelecting();
  assert.equal(focused, 0);
  selection = { isCollapsed: true, anchorNode: inside, focusNode: inside };
  context.focusTerminalInputUnlessSelecting();
  assert.equal(focused, 1);
  selection = { isCollapsed: false, anchorNode: outside, focusNode: outside };
  context.focusTerminalInputUnlessSelecting();
  assert.equal(focused, 2);
});

test("a late IME send event and an empty composer never send a second terminal Enter", () => {
  const h = inputHarness();
  h.edit("only one submission");
  h.key("Enter");
  h.flushSubmit();
  h.listeners.beforeinput({ inputType: "insertParagraph", preventDefault() {} });
  h.context.sendKey("enter");
  h.key("Enter", { repeat: true });
  assert.deepEqual(h.calls, [["paste", "only one submission"], ["raw", [13]]]);
  assert.equal(h.context.draftStore.submissions.length, 1);
});

test("separate submissions remain separate and recovery never appends to a newer draft", () => {
  const h = inputHarness();
  h.edit("第一条 “英国”");
  h.key("Enter"); h.flushSubmit();
  const firstId = h.context.draftStore.submissions[0].id;
  h.edit("第二条，保持独立");
  h.context.recoverSubmission(firstId, "restore");
  assert.equal(h.input.value, "第二条，保持独立");
  h.key("Enter"); h.flushSubmit();
  h.context.recoverSubmission(firstId, "restore");
  assert.equal(h.input.value, "第一条 “英国”");
  assert.deepEqual(h.calls, [
    ["paste", "第一条 “英国”"], ["raw", [13]],
    ["paste", "第二条，保持独立"], ["raw", [13]],
  ]);
});

test("queued text remains recoverable after a tab reload and cannot leak into another room", () => {
  const h = inputHarness();
  const text = "*** Ask codex to do anything ***\n“原文”";
  h.edit(text); h.key("Enter"); h.flushSubmit();
  const restored = h.context.createDraftStore(h.storage, "room-a");
  assert.equal(restored.draft, "");
  assert.equal(restored.submissions.at(-1).text, text);
  assert.equal(restored.submissions.at(-1).status, "submitted", "queueing is not delivery confirmation");
  assert.equal(h.context.createDraftStore(h.storage, "room-b").submissions.length, 0);
});

test("a reload while Enter is pending retains the original draft and records uncertain delivery", () => {
  const h = inputHarness();
  h.edit("keep through refresh"); h.key("Enter");
  const restored = h.context.createDraftStore(h.storage, "room-a");
  assert.equal(restored.draft, "keep through refresh");
  assert.equal(restored.submissions[0].status, "uncertain");
  assert.deepEqual(h.calls, [["paste", "keep through refresh"]]);
});

test("blocked browser storage cannot silently clear a submitted message or resend it on a second tap", () => {
  const h = inputHarness({ storage: { getItem: () => null, setItem() { throw new Error("quota"); } } });
  h.edit("recover even when storage fails"); h.key("Enter"); h.flushSubmit();
  assert.equal(h.input.value, "recover even when storage fails");
  assert.equal(h.context.pendingComposerSubmit.state, "queued-unpersisted");
  assert.equal(h.context.composerActions.hidden, false);
  h.context.submitComposer();
  assert.deepEqual(h.calls, [["paste", "recover even when storage fails"], ["raw", [13]]]);
  assert.equal(h.context.draftStore.submissions[0].text, h.input.value);
});

test("Escape guard survives a refresh and resets only after a new text submission", () => {
  const h = inputHarness();
  h.context.sendKey("escape");
  h.context.draftStore = h.context.createDraftStore(h.storage, "room-a");
  h.context.sendKey("escape");
  assert.deepEqual(h.calls, [["escape", 0]]);
  h.edit("new message"); h.key("Enter"); h.flushSubmit();
  h.context.sendKey("escape");
  assert.deepEqual(h.calls.at(-1), ["escape", 0]);
  assert.equal(h.calls.filter(call => call[0] === "escape").length, 2);
});

test("uploading attachments hold the draft; a completed image-only message sends one Enter", () => {
  const h = inputHarness();
  h.edit("caption"); h.context.attachmentActive = true;
  h.context.submitComposer();
  assert.equal(h.input.value, "caption");
  assert.deepEqual(h.sent, []);
  h.context.attachmentActive = false;
  h.context.clearComposer();
  h.context.pendingAttachmentReferences = [{ name: "image.png", reference: "@image.png" }];
  h.context.submitComposer(); h.flushSubmit();
  h.context.submitComposer();
  assert.deepEqual(h.calls, [["raw", [13]]]);
  assert.equal(h.context.pendingAttachmentReferences.length, 0);
  assert.equal(h.context.draftStore.submissions[0].references[0].name, "image.png");
});

test("paste and terminal interruption cannot alter a submission while its Enter is pending", () => {
  const h = inputHarness();
  h.edit("first exact text"); h.key("Enter");
  h.paste("unrelated later text");
  h.context.sendKey("ctrl-c");
  h.context.sendKey("escape");
  h.flushSubmit();
  assert.deepEqual(h.calls, [["paste", "first exact text"], ["raw", [13]]]);
  assert.equal(h.context.draftStore.submissions[0].text, "first exact text");
});

test("terminal Escape is not transmitted if its cross-refresh latch cannot be saved", () => {
  const h = inputHarness({ storage: { getItem: () => null, setItem() { throw new Error("blocked"); } } });
  h.context.sendKey("escape");
  assert.deepEqual(h.sent, []);
  assert.equal(h.context.draftStore.escapeSent, true);
});

test("the phone shell follows the visual viewport's pan, so the composer stays above the keyboard", async () => {
  const fn = source.match(/^function syncVisualViewport\(\)[^]*?^}/m);
  assert.ok(fn, "missing production syncVisualViewport");
  const vars = {}; const classes = {};
  const viewport = { height: 563, offsetTop: 281 };
  const context = vm.createContext({
    window: { visualViewport: viewport, innerHeight: 844 },
    document: {
      documentElement: { style: { setProperty: (name, value) => { vars[name] = value; } } },
      body: { classList: { toggle: (name, on) => { classes[name] = on; } } },
    },
  });
  vm.runInContext(fn[0], context);
  context.syncVisualViewport();
  assert.deepEqual(vars, { "--viewport-height": "563px", "--viewport-top": "281px" });
  assert.equal(classes["keyboard-open"], true);
  // A pan alone fires only "scroll"; a resize-only listener left the shell
  // behind and the composer jumped between the middle and the bottom.
  assert.match(source, /visualViewport\?\.addEventListener\("scroll", syncVisualViewport\)/);
  assert.match(source, /visualViewport\?\.addEventListener\("resize", \(\) => \{\s*syncVisualViewport\(\);/);
  const css = await readFile(new URL("../web/style.css", import.meta.url), "utf8");
  const shell = css.match(/^\.shell\.preview-shell \{[^}]*position: fixed;[^}]*\}/m);
  assert.ok(shell, "the Live Remote shell is fixed to the viewport");
  assert.match(shell[0], /top: var\(--viewport-top\);/);
  assert.match(shell[0], /height: var\(--viewport-height\);/);
});

test("the 粘贴 button inserts clipboard text at the caret without long-press", async () => {
  const h = inputHarness({ clipboard: "剪贴板\r\n内容" });
  h.edit("前后");
  h.input.selectionStart = 1; h.input.selectionEnd = 1;
  await h.context.pasteFromClipboard();
  assert.equal(h.input.value, "前剪贴板\n内容后");
  assert.equal(h.input.selectionStart, 7);
  assert.equal(h.context.draftStore.draft, "前剪贴板\n内容后");
  assert.deepEqual(h.sent, [], "a paste only fills the draft");
});

test("the 粘贴 button pastes into the remote input in terminal edit mode", async () => {
  const h = inputHarness({ clipboard: "/resume" });
  h.context.joiner.sendInput = text => { h.calls.push(["text", text]); return "sealed-text"; };
  h.context.joiner.sendNamedKey = (name, state) => { h.calls.push(["named", name, state]); return "sealed-key"; };
  h.context.startTerminalCommands();
  await h.context.pasteFromClipboard();
  assert.deepEqual(h.calls, [["paste", "/resume"]]);
});

test("the 粘贴 button leaves the draft alone when it cannot paste", async () => {
  const denied = Object.assign(new Error("denied"), { name: "NotAllowedError" });
  for (const [clipboard, toast] of [[denied, /长按输入框粘贴/], ["", /没有文字/]]) {
    const h = inputHarness({ clipboard });
    h.edit("原稿");
    await h.context.pasteFromClipboard();
    assert.equal(h.input.value, "原稿");
    assert.match(h.toasts.at(-1), toast);
  }
  const h = inputHarness({ clipboard: "新内容" });
  h.edit("已提交的原文"); h.key("Enter");
  await h.context.pasteFromClipboard();
  assert.match(h.toasts.at(-1), /当前提交待核对/);
  assert.equal(h.context.draftStore.submissions.at(-1).text, "已提交的原文");
});

test("粘贴 takes 语音's slot only while the keyboard is open and keeps the textarea focused", async () => {
  const html = await readFile(new URL("../web/index.html", import.meta.url), "utf8");
  assert.match(html, /<button id="paste-input"[^>]*hidden><svg class="composer-icon"[^]*?<\/svg><\/button>\s*<button id="voice-input"/);
  const css = await readFile(new URL("../web/style.css", import.meta.url), "utf8");
  assert.match(css, /^\.paste-input \{[^}]*display: none;/m);
  // Either signal shows 粘贴 in 语音's slot. WeChat on Android shrinks the whole
  // page for its keyboard, so only the focused-on-touch signal fires there.
  assert.match(css, /^body\.keyboard-open \.paste-input:not\(\[hidden\]\),\nbody\.touch-composing \.paste-input:not\(\[hidden\]\) \{ display: block; \}/m);
  assert.match(css, /^body\.keyboard-open \.paste-input:not\(\[hidden\]\) \+ \.voice-input,\nbody\.touch-composing \.paste-input:not\(\[hidden\]\) \+ \.voice-input \{ display: none; \}/m);
  assert.match(source, /pasteButton\.addEventListener\("pointerdown", \(event\) => event\.preventDefault\(\)\)/);
});

function touchComposingHarness({ coarse = true } = {}) {
  const block = source.match(/^const touchPointer = [^]*?^window\.visualViewport\?\.addEventListener\("resize", syncTouchComposing\);\n/m);
  assert.ok(block, "missing the touch-composing listeners");
  const inputListeners = {}; const windowListeners = {}; const classes = new Set();
  const input = { addEventListener: (type, fn) => { inputListeners[type] = fn; } };
  const viewport = { height: 725, addEventListener: (type, fn) => { windowListeners["vv." + type] = fn; } };
  const window = {
    innerWidth: 390, innerHeight: 725, visualViewport: viewport,
    matchMedia: query => ({ matches: query === "(pointer: coarse)" && coarse }),
    addEventListener: (type, fn) => { windowListeners[type] = fn; },
  };
  const document = { activeElement: null, body: { classList: {
    toggle: (name, on) => { if (on) classes.add(name); else classes.delete(name); },
  } } };
  const context = vm.createContext({ window, document, terminalInput: input, voiceSession: null, stopVoiceInput() {} });
  vm.runInContext(block[0], context);
  return {
    shown: () => classes.has("touch-composing"),
    focus() { document.activeElement = input; inputListeners.focus(); },
    blur() { document.activeElement = null; inputListeners.blur(); },
    // WeChat on Android: the whole page shrinks for the keyboard.
    pageHeight(height) { window.innerHeight = height; viewport.height = height; windowListeners.resize(); },
  };
}

test("粘贴 shows while the phone keyboard is up and gives 语音 back when it closes", () => {
  const h = touchComposingHarness();
  h.focus();
  assert.equal(h.shown(), true, "a tap on the box opens the keyboard");
  h.pageHeight(380);
  assert.equal(h.shown(), true, "keyboard up");
  h.pageHeight(725);
  assert.equal(h.shown(), false, "keyboard closed with the box still focused");
  h.pageHeight(380);
  assert.equal(h.shown(), true, "a second tap reopens the keyboard");
  h.blur();
  assert.equal(h.shown(), false);
  h.focus();
  assert.equal(h.shown(), true, "a fresh focus starts over");
});

test("粘贴 stays while focused in a browser that never resizes, and never shows on a desktop", () => {
  const still = touchComposingHarness();
  still.focus();
  still.pageHeight(725);
  assert.equal(still.shown(), true);
  const desktop = touchComposingHarness({ coarse: false });
  desktop.focus();
  desktop.pageHeight(380);
  assert.equal(desktop.shown(), false);
});

test("in WeChat a long press on the message box shows 粘贴 just above the finger", () => {
  const fn = source.match(/^function createLongPressPaste\([^]*?^}/m);
  assert.ok(fn, "missing production createLongPressPaste");
  const timers = [];
  const context = vm.createContext({ LONG_PRESS_PASTE_MS: 350, LONG_PRESS_SLOP_PX: 10, Math });
  vm.runInContext(fn[0], context);
  const input = { readOnly: false, disabled: false,
    getBoundingClientRect: () => ({ top: 700, bottom: 744, left: 60, width: 250 }) };
  const bubble = { hidden: true, offsetWidth: 60, style: {} };
  const row = { getBoundingClientRect: () => ({ top: 690, bottom: 754, left: 0, width: 390 }) };
  const press = context.createLongPressPaste({
    input, bubble, row,
    setTimer: (run, ms) => { timers.push({ run, ms, live: true }); return timers.length - 1; },
    clearTimer: (id) => { timers[id].live = false; },
  });
  const fire = () => timers.filter(t => t.live).forEach(t => { t.live = false; t.run(); });
  const touch = (x, y) => ({ pointerType: "touch", clientX: x, clientY: y });

  press.pointerdown(touch(200, 720));
  assert.equal(timers.at(-1).ms, 350);
  fire();
  assert.equal(bubble.hidden, false);
  assert.equal(bubble.style.left, "170px");
  assert.equal(bubble.style.bottom, "60px", "6 px above the box, measured from the row's bottom");
  press.pointerend();
  assert.equal(bubble.hidden, false, "lifting the finger keeps the bubble");

  // A drag is a scroll or a selection, not a long press.
  press.pointerdown(touch(200, 720));
  assert.equal(bubble.hidden, true, "a new press hides the old bubble");
  press.pointermove(touch(230, 720));
  fire();
  assert.equal(bubble.hidden, true);

  // A short tap shows nothing; WeChat's own long press shows ours instead.
  press.pointerdown(touch(380, 720));
  press.pointerend();
  fire();
  assert.equal(bubble.hidden, true);
  let prevented = false;
  press.contextmenu({ preventDefault: () => { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(bubble.hidden, false);
  assert.equal(bubble.style.left, "326px", "kept inside the row");

  // A mouse keeps the native menu; a box waiting on a submit shows nothing.
  press.pointerdown({ pointerType: "mouse", clientX: 200, clientY: 720 });
  prevented = false;
  press.contextmenu({ preventDefault: () => { prevented = true; } });
  assert.equal(prevented, false);
  assert.equal(bubble.hidden, true);
  input.readOnly = true;
  press.pointerdown(touch(200, 720));
  fire();
  assert.equal(bubble.hidden, true);
});

test("the long-press 粘贴 is wired only in WeChat and pastes like the 粘贴 button", async () => {
  assert.match(source, /if \(pasteBubble && \/MicroMessenger\/i\.test\(navigator\.userAgent\)\) \{/);
  assert.match(source, /pasteBubble\.addEventListener\("pointerdown", \(event\) => event\.preventDefault\(\)\);/);
  assert.match(source, /pasteBubble\.addEventListener\("click", \(\) => \{\s*longPress\.hide\(\);\s*pasteFromClipboard\(\);/);
  const html = await readFile(new URL("../web/index.html", import.meta.url), "utf8");
  assert.match(html, /<div class="terminal-composer">[^]*<button id="paste-bubble"[^>]*hidden>粘贴<\/button>[^]*<label class="input-shell"/);
});
