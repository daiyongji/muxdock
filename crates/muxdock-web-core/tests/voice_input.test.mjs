import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("../web/app.js", import.meta.url), "utf8");
const names = ["speechRecognitionConstructor", "updateVoiceControl", "finishVoiceInput",
  "stopVoiceInput", "toggleVoiceInput", "checkpointComposer", "updateAttachmentControls",
  "submitComposer", "sendKey", "focusTerminalInputUnlessSelecting", "microphonePolicyBlocked",
  "voiceAccessMessage", "voiceStartFailureMessage", "webVoiceUnavailable", "rememberWebVoice",
  "webVoiceUnavailableNow", "useInputMethodVoice", "retryWebVoice"];
const handlers = names.map(name => {
  const match = source.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"));
  assert.ok(match, name);
  return match[0];
}).join("\n");

function harness(options = {}) {
  const recordings = [], toasts = [], drafts = [], frames = [];
  class Recognition {
    constructor() { recordings.push(this); if (options.constructorError) throw options.constructorError; }
    start() {
      this.started = true;
      if (options.startError) throw options.startError;
      if (options.throwStart) throw new Error("unavailable");
    }
    stop() { this.stopped = true; }
    abort() { this.aborted = true; }
  }
  const input = { value: "", selectionStart: 0, selectionEnd: 0, readOnly: false,
    blur() { this.blurred = true; }, focus() { this.focused = true; },
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; } };
  const attributes = {};
  const stored = options.stored || new Map();
  const localStorage = options.storageThrows
    ? { getItem() { throw new Error("denied"); }, setItem() { throw new Error("denied"); },
      removeItem() { throw new Error("denied"); } }
    : { getItem: key => stored.get(key) ?? null, setItem: (key, value) => stored.set(key, value),
      removeItem: key => stored.delete(key) };
  const context = vm.createContext({
    window: { isSecureContext: options.secure !== false,
      ...(options.unsupported ? {} : { webkitSpeechRecognition: Recognition }),
      getSelection: () => ({ isCollapsed: true }), localStorage },
    navigator: { language: "zh-CN" },
    terminalInput: input, terminalTools: { open: true }, voiceHelp: {}, voiceRetryButton: { hidden: true },
    voiceButton: { classList: { toggle() {} }, setAttribute(key, value) { attributes[key] = value; } },
    voiceSession: null, pendingComposerSubmit: null, composing: false, terminalCommandSession: null,
    terminalCommandControls: { hidden: true }, terminalCommandStart: {}, canStartTerminalCommands: () => false,
    resizeComposer() {}, draftStore: { escapeSent: false, saveDraft(value) { drafts.push(value); } },
    showToast: message => toasts.push(message), sessionReady: true,
    attachmentActive: false, attachmentReading: false, attachmentQueue: [], pendingAttachmentReferences: [],
    attachmentButtons: [], enterButton: {}, pasteButton: {}, document: { querySelectorAll: () => [], ...options.document },
    sendTerminalKey: bytes => frames.push(bytes), keyBytes: { enter: [13] },
  });
  vm.runInContext(handlers, context);
  const result = (recognition, texts) => recognition.onresult({ results: texts.map(text => {
    const entry = [{ transcript: text }]; entry.isFinal = true; return entry;
  }) });
  return { context, input, recordings, toasts, drafts, frames, attributes, result, stored };
}

// Quark and Via (2026-11-29): the speech API exists, every start fails, and
// the 语音 button looked usable. One such failure is remembered per browser;
// the button then opens the keyboard for the input method's voice key.
test("a browser whose web voice cannot work is remembered and 语音 opens the keyboard instead", () => {
  for (const fail of [
    h => h.recordings[0].onerror({ error: "not-allowed" }),
    h => h.recordings[0].onerror({ error: "service-not-allowed" }),
    h => h.recordings[0].onerror({ error: "network" }),
  ]) {
    const stored = new Map();
    const first = harness({ stored });
    first.input.value = "草稿";
    first.context.toggleVoiceInput();
    fail(first);
    assert.match(first.toasts.at(-1), /输入法键盘上的🎤/);
    assert.equal(first.input.value, "草稿");
    assert.equal(first.context.voiceRetryButton.hidden, false);

    const later = harness({ stored });
    later.context.updateVoiceControl();
    assert.equal(later.context.voiceButton.hidden, false, "the button stays");
    assert.match(later.context.voiceHelp.textContent, /网页语音不可用/);
    assert.equal(later.attributes["aria-label"], "打开键盘，用输入法语音输入");
    later.context.toggleVoiceInput();
    assert.equal(later.recordings.length, 0, "no second failing attempt");
    assert.equal(later.input.focused, true, "the keyboard opens");
    assert.equal(later.context.terminalTools.open, false);
    assert.match(later.toasts.at(-1), /🎤/);
  }
});

// Via (2026-12-06): every tap toasted "语音识别已停止" and the keyboard never
// opened, because its error code was outside the remembered list. Any error
// before the microphone started now means the browser cannot.
test("an unknown error before the microphone starts is remembered and names its code", () => {
  for (const error of ["aborted", "something-new", undefined]) {
    const stored = new Map();
    const h = harness({ stored });
    h.input.value = "草稿";
    h.context.toggleVoiceInput();
    h.recordings[0].onerror({ error });
    assert.equal(stored.get("muxdock.webVoiceUnavailable"), "1", String(error));
    assert.match(h.toasts.at(-1), new RegExp(`没能启动（${error ?? "unknown"}）`));
    assert.match(h.toasts.at(-1), /输入法键盘上的🎤/);
    assert.equal(h.input.value, "草稿");

    const later = harness({ stored });
    later.context.toggleVoiceInput();
    assert.equal(later.recordings.length, 0, "no second failing attempt");
    assert.equal(later.input.focused, true, "the keyboard opens");
  }
});

// Via (2026-11-29): only the first tap opened the keyboard. The back key had
// closed it but left the box focused, and focusing a focused box does nothing.
test("语音 reopens the keyboard even when the box kept focus after the keyboard closed", () => {
  const stored = new Map([["muxdock.webVoiceUnavailable", "1"]]);
  const h = harness({ stored });
  const calls = [];
  h.input.blur = () => { calls.push("blur"); h.context.document.activeElement = null; };
  h.input.focus = () => { calls.push("focus"); h.context.document.activeElement = h.input; };
  h.context.document.activeElement = h.input;
  h.context.toggleVoiceInput();
  assert.deepEqual(calls, ["blur", "focus"]);
  h.context.document.activeElement = null;
  calls.length = 0;
  h.context.toggleVoiceInput();
  assert.deepEqual(calls, ["focus"], "an unfocused box just takes focus");
  assert.equal(h.recordings.length, 0);
});

test("a failed start is remembered too, and retry clears the memory and tries again", () => {
  const stored = new Map();
  const h = harness({ stored, throwStart: true });
  h.context.toggleVoiceInput();
  assert.match(h.toasts.at(-1), /输入法键盘上的🎤/);
  assert.equal(stored.get("muxdock.webVoiceUnavailable"), "1");

  const retry = harness({ stored });
  retry.context.retryWebVoice();
  assert.equal(stored.has("muxdock.webVoiceUnavailable"), false);
  assert.equal(retry.recordings[0].started, true);
  assert.equal(retry.context.voiceRetryButton.hidden, true);
});

test("passing failures are not remembered and refused storage never blocks voice", () => {
  for (const [error, heard] of [["no-speech", false], ["audio-capture", false], ["aborted", true],
    ["bad-grammar", true]]) {
    const stored = new Map();
    const h = harness({ stored });
    h.context.toggleVoiceInput();
    if (heard) h.recordings[0].onaudiostart();
    h.recordings[0].onerror({ error });
    assert.equal(stored.size, 0, error);
    assert.match(h.toasts.at(-1), heard ? new RegExp(`（${error}）`) : /./);
  }
  const h = harness({ storageThrows: true });
  h.context.toggleVoiceInput();
  h.recordings[0].onerror({ error: "not-allowed" });
  h.context.toggleVoiceInput();
  assert.equal(h.recordings.length, 2, "without storage it simply tries again");
});

test("unsupported or insecure browsers hide standalone voice and keep the input-method fallback", () => {
  for (const options of [{ unsupported: true }, { secure: false }]) {
    const h = harness(options);
    h.context.updateVoiceControl();
    assert.equal(h.context.voiceButton.hidden, true);
    assert.match(h.context.voiceHelp.textContent, /输入法/);
    h.context.toggleVoiceInput();
    assert.equal(h.recordings.length, 0);
    assert.equal(h.input.blurred, undefined);
  }
});

test("explicit microphone policy denial does not start recognition or disturb the draft selection/focus", () => {
  for (const key of ["permissionsPolicy", "featurePolicy"]) {
    const h = harness({ document: { [key]: { allowsFeature(name) {
      assert.equal(name, "microphone"); return false;
    } } } });
    h.input.value = "已有草稿"; h.input.selectionStart = 1; h.input.selectionEnd = 3;
    h.context.updateVoiceControl();
    assert.match(h.context.voiceHelp.textContent, /安全策略禁用了麦克风/);
    h.context.toggleVoiceInput();
    assert.equal(h.recordings.length, 0);
    assert.equal(h.input.value, "已有草稿");
    assert.equal(h.input.selectionStart, 1); assert.equal(h.input.selectionEnd, 3);
    assert.equal(h.input.blurred, undefined);
    assert.equal(h.input.readOnly, false);
    assert.equal(h.context.voiceSession, null);
    assert.match(h.toasts.at(-1), /安全策略禁用了麦克风/);
    assert.deepEqual(h.frames, []);
  }
});

test("missing, unsupported or throwing policy inspection never becomes a false permission denial", () => {
  for (const policy of [undefined, {}, { allowsFeature() { throw new Error("unsupported"); } },
    { allowsFeature: () => true }]) {
    const h = harness({ document: { featurePolicy: policy } });
    h.context.toggleVoiceInput();
    assert.equal(h.recordings[0].started, true);
    assert.equal(h.context.voiceSession.recognition, h.recordings[0]);
  }
});

test("synchronous access/security errors do not blame the user and preserve the draft without refocusing", () => {
  for (const name of ["NotAllowedError", "SecurityError"]) {
    for (const point of ["startError", "constructorError"]) {
      const error = new Error("blocked by embedder"); error.name = name;
      const h = harness({ [point]: error, document: { featurePolicy: { allowsFeature: () => true } } });
      h.input.value = "不能丢失的原文";
      h.context.toggleVoiceInput();
      assert.match(h.toasts.at(-1), /网页权限或内置浏览器限制/);
      assert.match(h.toasts.at(-1), /可尝试在外部浏览器打开/);
      assert.doesNotMatch(h.toasts.at(-1), /用户拒绝|未获得麦克风权限/);
      assert.equal(h.input.value, "不能丢失的原文");
      assert.equal(h.input.focused, undefined);
      assert.equal(h.input.readOnly, false);
      assert.equal(h.context.voiceSession, null);
      if (point === "startError") assert.equal(h.recordings[0].aborted, true);
    }
  }
});

test("voice inserts at the local selection, closes the keyboard and never submits or duplicates final results", () => {
  const h = harness();
  h.input.value = "前面的旧字后面";
  h.input.selectionStart = 3; h.input.selectionEnd = 5;
  h.context.toggleVoiceInput();
  const recording = h.recordings[0];
  assert.equal(recording.lang, "zh-CN");
  assert.equal(h.input.blurred, true);
  assert.equal(h.input.readOnly, true);
  assert.equal(h.context.enterButton.disabled, true);
  assert.equal(h.context.terminalTools.open, false);
  h.result(recording, ["“英国”"]);
  h.result(recording, ["“英国”", "第二句"]);
  assert.equal(h.input.value, "前面的“英国”第二句后面");
  assert.equal(h.drafts.at(-1), h.input.value);
  h.context.submitComposer(); h.context.sendKey("terminal-enter");
  h.context.focusTerminalInputUnlessSelecting();
  assert.deepEqual(h.frames, []);
  assert.equal(h.input.focused, undefined, "reading the terminal must not reopen keyboard while recording");
  h.context.toggleVoiceInput();
  assert.equal(recording.stopped, true);
  recording.onend();
  assert.equal(h.input.readOnly, false);
  assert.equal(h.attributes["aria-pressed"], "false");
  assert.deepEqual(h.frames, []);
});

test("not-allowed with microphone policy permitted remains a neutral error and ignores late speech callbacks", () => {
  const h = harness({ document: { featurePolicy: { allowsFeature: () => true } } });
  h.input.value = "已有草稿"; h.input.selectionStart = 4; h.input.selectionEnd = 4;
  h.context.toggleVoiceInput();
  const recording = h.recordings[0];
  recording.onerror({ error: "not-allowed" });
  assert.equal(recording.aborted, true);
  assert.equal(h.input.value, "已有草稿");
  assert.match(h.toasts.at(-1), /网页权限或内置浏览器限制/);
  assert.doesNotMatch(h.toasts.at(-1), /用户拒绝|未获得麦克风权限/);
  assert.equal(h.input.readOnly, false);
  h.input.value = "新的键盘草稿";
  h.result(recording, ["迟到的结果"]); recording.onend();
  assert.equal(h.input.value, "新的键盘草稿");
});

test("page-hide abort retains recognized text and a new recording owns all later callbacks", () => {
  const h = harness();
  h.context.toggleVoiceInput();
  const first = h.recordings[0];
  h.result(first, ["保留的语音"]);
  h.context.stopVoiceInput(true);
  assert.equal(h.input.value, "保留的语音");
  assert.equal(h.drafts.at(-1), "保留的语音");
  h.context.toggleVoiceInput();
  const second = h.recordings[1];
  h.result(first, ["旧回调"]); first.onend();
  assert.equal(h.context.voiceSession.recognition, second);
  assert.equal(h.input.value, "保留的语音");
  h.result(second, ["新语音"]); second.onend();
  assert.equal(h.input.value, "保留的语音新语音");
});

test("failed start and no-speech completion leave selected text intact; pending/IME cannot start", () => {
  for (const options of [{ throwStart: true }, {}]) {
    const h = harness(options);
    h.input.value = "原文"; h.input.selectionEnd = 2;
    h.context.toggleVoiceInput();
    if (!options.throwStart) h.recordings[0].onend();
    assert.equal(h.input.value, "原文");
    assert.equal(h.input.readOnly, false);
    assert.equal(h.context.voiceSession, null);
  }
  const h = harness();
  h.context.pendingComposerSubmit = {};
  h.context.toggleVoiceInput();
  h.context.pendingComposerSubmit = null; h.context.composing = true;
  h.context.toggleVoiceInput();
  assert.equal(h.recordings.length, 0);
});
