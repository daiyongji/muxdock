import init, { WebJoiner, compatibilityReport } from "/pkg/muxdock_web_core.js";

const connection = document.querySelector("[data-testid='connection-status']");
const statusText = document.querySelector("#status-text");
const terminal = document.querySelector("#terminal");
const terminalViewport = document.querySelector("#terminal-viewport");
const terminalHistoryBefore = document.querySelector("#terminal-history-before");
const terminalHistoryAfter = document.querySelector("#terminal-history-after");
const terminalInput = document.querySelector("#terminal-input");
const terminalSize = document.querySelector("#terminal-size");
const historyOlderButton = document.querySelector("[data-history='older']");
const historyNewerButton = document.querySelector("[data-history='newer']");
const historyLiveButton = document.querySelector("[data-history='live']");
const sessionTitle = document.querySelector("#session-title");
const sessionMeta = document.querySelector("#session-meta");
const agentTelemetry = document.querySelector("#agent-telemetry");
const agentSummary = document.querySelector("#agent-summary");
const agentToolMark = document.querySelector("#agent-tool-mark");
const agentTool = document.querySelector("#agent-tool");
const agentLocation = document.querySelector("#agent-location");
const agentModel = document.querySelector("#agent-model");
const agentEffort = document.querySelector("#agent-effort");
const agentContextValue = document.querySelector("#agent-context-value");
const agentContextDetail = document.querySelector("#agent-context-detail");
const agentContextMeter = document.querySelector("#agent-context-meter");
const agentQuotaFive = document.querySelector("#agent-quota-five");
const agentQuotaFiveMeter = document.querySelector("#agent-quota-five-meter");
const agentQuotaFiveReset = document.querySelector("#agent-quota-five-reset");
const agentQuotaWeek = document.querySelector("#agent-quota-week");
const agentQuotaWeekMeter = document.querySelector("#agent-quota-week-meter");
const agentQuotaWeekReset = document.querySelector("#agent-quota-week-reset");
const agentGit = document.querySelector("#agent-git");
const agentGitValue = document.querySelector("#agent-git-value");
const reconnectButton = document.querySelector("#reconnect");
const terminalCard = document.querySelector(".terminal-card");
const terminalTools = document.querySelector("#terminal-tools");
const composerStatus = document.querySelector("#composer-status");
const composerActions = document.querySelector("#composer-actions");
const terminalCommandControls = document.querySelector("#terminal-command-controls");
const terminalCommandStart = document.querySelector("#terminal-command-start");
const terminalCommandFinish = document.querySelector("#terminal-command-finish");
const submissionList = document.querySelector("#submission-list");
const recoveryIndicator = document.querySelector("#recovery-indicator");
const submissionSummary = document.querySelector("#submission-summary");
const uploadHistoryList = document.querySelector("#upload-history");
const attachmentButtons = document.querySelectorAll("[data-attach]");
const enterButton = document.querySelector(".enter-key");
const voiceButton = document.querySelector("#voice-input");
const pasteButton = document.querySelector("#paste-input");
const pasteBubble = document.querySelector("#paste-bubble");
const voiceHelp = document.querySelector("#voice-help");
const voiceRetryButton = document.querySelector("#voice-retry");
const fileInput = document.querySelector("#file-input");
const photoInput = document.querySelector("#photo-input");
const uploadStatus = document.querySelector("#upload-status");
const uploadLabel = document.querySelector("#upload-label");
const uploadProgress = document.querySelector("#upload-progress");
const dismissUpload = document.querySelector("#dismiss-upload");
const toast = document.querySelector("#toast");
const labMode = document.documentElement.dataset.webLab === "true";

const evidence = {
  wasm: document.querySelector("#wasm-evidence"),
  broker: document.querySelector("#broker-evidence"),
  snapshot: document.querySelector("#snapshot-evidence"),
  input: document.querySelector("#input-evidence"),
  attachment: document.querySelector("#attachment-evidence"),
};

const keyBytes = {
  escape: [0x1b],
  "ctrl-c": [0x03],
  "ctrl-l": [0x0c],
  "ctrl-/": [0x1f],
  tab: [0x09],
  "arrow-up": [0x1b, 0x5b, 0x41],
  "arrow-down": [0x1b, 0x5b, 0x42],
  "arrow-right": [0x1b, 0x5b, 0x43],
  "arrow-left": [0x1b, 0x5b, 0x44],
  enter: [0x0d],
  backspace: [0x7f],
  delete: [0x1b, 0x5b, 0x33, 0x7e],
  home: [0x1b, 0x5b, 0x48],
  end: [0x1b, 0x5b, 0x46],
  "page-up": [0x1b, 0x5b, 0x35, 0x7e],
  "page-down": [0x1b, 0x5b, 0x36, 0x7e],
};
const HEARTBEAT_INTERVAL_MS = 20_000;
const RECONNECT_BASE_DELAY_MS = 1_200;
const RECONNECT_MAX_DELAY_MS = 15_000;
const ATTACHMENT_MAX_BYTES = 100 * 1024 * 1024;
const ATTACHMENT_QUEUE_MAX_BYTES = 200 * 1024 * 1024;
const ATTACHMENT_QUEUE_MAX_FILES = 16;
const NARROW_SCREEN_QUERY = "(max-width: 560px)";
const NARROW_TERMINAL_MIN_FONT_SIZE = 11;
const TERMINAL_MIN_FONT_SIZE = 8;
const TERMINAL_DEFAULT_FONT_SIZE = 13;
// A cell is at most this wide in em (generous for Cascadia Mono, Consolas and
// SF Mono), so a width fit never pushes the last column past the viewport.
const TERMINAL_ADVANCE_EM = 0.62;
// Matches `#terminal { line-height: 1.48 }` and `.terminal-row` in style.css.
const TERMINAL_LINE_HEIGHT_EM = 1.48;
const TERMINAL_CELL_COLUMN = 0;
const TERMINAL_CELL_WIDTH = 1;
const TERMINAL_CELL_CHARACTER = 2;
const TERMINAL_CELL_FLAGS = 3;
const TERMINAL_CELL_FOREGROUND = 4;
const TERMINAL_CELL_BACKGROUND = 5;
const TERMINAL_COLOR_DEFAULT = -1;
const TERMINAL_COLOR_RGB_TAG = 1 << 24;
const TERMINAL_FLAG_BOLD = 1 << 0;
const TERMINAL_FLAG_UNDERLINE = 1 << 1;
const TERMINAL_FLAG_REVERSE = 1 << 2;
const TERMINAL_FLAG_ITALIC = 1 << 3;
const TERMINAL_FLAG_STRIKETHROUGH = 1 << 5;
const TERMINAL_FLAG_FAINT = 1 << 6;
const TERMINAL_FLAG_HIDDEN = 1 << 7;
const TERMINAL_ANSI_DARK_PLUS = Object.freeze([
  "#000000", "#cd3131", "#0dbc79", "#e5e510",
  "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
  "#666666", "#f14c4c", "#23d18b", "#f5f543",
  "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5",
]);

let joiner = null;
let socket = null;
let reconnectTimer = null;
let heartbeatTimer = null;
let toastTimer = null;
let composing = false;
let pendingComposerSubmit = null;
// A command session belongs to one exact connection. Reconnect never replays
// command text or a selection/confirmation key into a different native menu.
let terminalCommandSession = null;
let voiceSession = null;
let draftStore = createDraftStore();
let uploadStatusTimer = null;
let uploadStatusGeneration = 0;
let pendingAttachmentReferences = [];
let allowComposerLineBreak = false;
let currentGrid = { cols: 72, rows: 20, scrollBack: 0, scrollbackRows: 0 };
let terminalScrollState = null;
let terminalScrollIntent = null;
let submittedInput = false;
let awaitingRoundTrip = false;
let beforeInputHandledByKeydown = null;
let reportedLabInput = false;
let reportedLabOutput = false;
let reportedLabError = false;
let reconnectDelayMs = RECONNECT_BASE_DELAY_MS;
let reconnectAllowed = true;
let hiddenAt = null;
let cachedInvite = null;
let sessionReady = false;
let attachmentQueue = [];
let attachmentActive = false;
let attachmentReading = false;
let attachmentGeneration = 0;
let attachmentActiveSize = 0;
let attachmentBatchTotal = 0;
let attachmentBatchDone = 0;
let attachmentBatchFailed = 0;
let attachmentBatchFailedNames = [];
let dragDepth = 0;
let reportedLabAttachment = false;
let currentSessionMetadata = null;
let currentSessionTool = "";
let renderedTelemetrySignature = "";
// Pending requestAnimationFrame handle, 0 when no terminal render is queued.
let renderFrame = 0;
// Serialized cells of each terminal row currently in the DOM, so a Host
// output frame only rebuilds the rows it changed.
let renderedRowKeys = [];
let currentTerminalLines = [];
let terminalSelectionCapture = null;
let terminalSelectionPointer = null;
const TERMINAL_SELECTION_CACHE_LIMIT = 4096;

// Queueing a WebSocket frame is not a provider receipt. Keep original drafts
// and a bounded recovery journal in this tab, scoped to a hash of its invite.
function createDraftStore(storage = null, key = null) {
  const limit = 20;
  let sequence = 0;
  let data = { draft: "", escapeSent: false, submissions: [], uploads: [], attachments: [] };
  let available = Boolean(storage && key);
  if (available) {
    try {
      const saved = JSON.parse(storage.getItem(key) || "null");
      if (saved && typeof saved.draft === "string"
          && Array.isArray(saved.submissions) && Array.isArray(saved.uploads)) {
        data = {
          draft: saved.draft,
          escapeSent: saved.escapeSent === true,
          attachments: Array.isArray(saved.attachments) ? saved.attachments.filter(ref =>
            ref && typeof ref.name === "string" && typeof ref.reference === "string") : [],
          submissions: saved.submissions.filter(item => item && typeof item.id === "string"
            && typeof item.text === "string" && typeof item.status === "string"
            && Number.isFinite(item.time) && !Number.isNaN(new Date(item.time).valueOf())).slice(-limit).map(item => ({
              id: item.id, text: item.text, status: item.status, time: item.time,
              references: Array.isArray(item.references) ? item.references.filter(ref =>
                ref && typeof ref.name === "string" && typeof ref.reference === "string") : [],
            })),
          uploads: saved.uploads.filter(item => item && typeof item.name === "string"
            && typeof item.detail === "string" && typeof item.status === "string").slice(-limit),
        };
        // A reload cannot establish whether a queued frame reached the Host.
        for (const item of data.submissions) {
          if (item.status === "preparing" || item.status === "needs-enter") item.status = "uncertain";
        }
      }
    } catch { available = false; }
  }
  const persist = () => {
    if (!storage || !key) return false;
    try {
      storage.setItem(key, JSON.stringify(data));
      available = true;
      return true;
    } catch {
      available = false;
      return false;
    }
  };
  return {
    get draft() { return data.draft; },
    get escapeSent() { return data.escapeSent; },
    get available() { return available; },
    get submissions() { return data.submissions; },
    get uploads() { return data.uploads; },
    get attachments() { return data.attachments; },
    saveAttachments(references) { data.attachments = references.map(ref => ({ ...ref })); return persist(); },
    saveDraft(text) { data.draft = text; return persist(); },
    setEscapeSent(value) { data.escapeSent = value; return persist(); },
    add(text, references = []) {
      const item = {
        id: Date.now().toString(36) + "-" + (++sequence) + "-" + Math.random().toString(36).slice(2, 8),
        time: Date.now(), text, references: references.map(ref => ({ ...ref })), status: "preparing",
      };
      data.submissions = [...data.submissions.slice(-(limit - 1)), item];
      return { item, persisted: persist() };
    },
    update(id, status) {
      const item = data.submissions.find(entry => entry.id === id);
      if (item) item.status = status;
      return persist();
    },
    finish(id, draft, attachments = data.attachments) {
      const item = data.submissions.find(entry => entry.id === id);
      if (item) item.status = "submitted";
      data.draft = draft;
      data.attachments = attachments.map(ref => ({ ...ref }));
      return persist();
    },
    remove(id) {
      data.submissions = data.submissions.filter(item => item.id !== id);
      persist();
    },
    upload(name, detail, status) {
      data.uploads = [...data.uploads.slice(-(limit - 1)), { name, detail, status, time: Date.now() }];
      persist();
    },
  };
}

async function restoreDraftStore() {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(inviteFromFragment()));
  const key = "muxdock.composer.v1." + Array.from(new Uint8Array(digest),
    byte => byte.toString(16).padStart(2, "0")).join("");
  let storage = null;
  try { storage = window.sessionStorage; } catch { /* Keep the in-memory journal. */ }
  draftStore = createDraftStore(storage, key);
  terminalInput.value = draftStore.draft;
  pendingAttachmentReferences = [...draftStore.attachments];
  const last = draftStore.submissions.at(-1);
  if (last?.status === "uncertain" && last.text === terminalInput.value) {
    pendingComposerSubmit = {
      text: last.text, references: last.references, recordId: last.id,
      socket: null, joiner: null, state: "uncertain",
    };
    setComposerStatus("上次提交结果未确认，原文已恢复。请先核对终端，再继续编辑或写新消息。");
  } else if (pendingAttachmentReferences.length) {
    pendingComposerSubmit = {
      text: terminalInput.value, references: [...pendingAttachmentReferences], recordId: null,
      socket: null, joiner: null, state: "uncertain",
    };
    setComposerStatus("上次上传的附件可能仍在终端输入区。请先核对，再继续编辑或写新消息；不会自动重复上传。");
  }
  resizeComposer();
  renderRecoveryHistory();
}

function checkpointComposer(event = null) {
  if (terminalCommandSession) {
    if (composing || event?.isComposing) return;
    if (terminalInput.value) sendTerminalCommandText(terminalInput.value);
    return;
  }
  if (event?.inputType === "insertText" && terminalInput.value === "/"
      && ["Codex", "Claude Code", "OpenCode"].includes(currentSessionTool)
      && !composing && startTerminalCommands(true)) return;
  draftStore.saveDraft(terminalInput.value);
  resizeComposer();
  updateAttachmentControls();
}

function speechRecognitionConstructor() {
  if (!window.isSecureContext) return null;
  return window.SpeechRecognition || window.webkitSpeechRecognition || null;
}

function microphonePolicyBlocked() {
  try {
    const policy = document.permissionsPolicy || document.featurePolicy;
    return typeof policy?.allowsFeature === "function" && policy.allowsFeature("microphone") === false;
  } catch {
    // An absent or unsupported policy API does not establish a permission denial.
    return false;
  }
}

function voiceAccessMessage() {
  return microphonePolicyBlocked()
    ? "当前页面的安全策略禁用了麦克风，网页语音暂不可用。请刷新后重试，或使用输入法语音；草稿已保留。"
    : "当前浏览器未允许网页语音，可能受网页权限或内置浏览器限制。若在微信内，可尝试在外部浏览器打开，或使用输入法语音；草稿已保留。";
}

function voiceStartFailureMessage(error) {
  return error?.name === "NotAllowedError" || error?.name === "SecurityError"
    ? voiceAccessMessage()
    : "此浏览器无法启动语音，请使用输入法语音；草稿已保留。";
}

// Quark, Via and in-app browsers expose the speech API but have no service
// behind it, so the button looked usable and every tap failed (2026-11-29).
// One failure that means "this browser cannot" is remembered; the button
// then opens the keyboard for the input method's own voice key.
function webVoiceUnavailable() {
  try {
    return window.localStorage?.getItem("muxdock.webVoiceUnavailable") === "1";
  } catch {
    return false;
  }
}

function rememberWebVoice(available) {
  try {
    if (available) window.localStorage?.removeItem("muxdock.webVoiceUnavailable");
    else window.localStorage?.setItem("muxdock.webVoiceUnavailable", "1");
  } catch {
    // Storage may be refused in private browsing; the next tap simply tries again.
  }
}

function webVoiceUnavailableNow(message) {
  rememberWebVoice(false);
  updateVoiceControl();
  return `${message} 以后在这个浏览器里点话筒按钮会打开键盘，请用输入法键盘上的🎤语音。`;
}

function useInputMethodVoice() {
  terminalTools.open = false;
  // The back key closes the keyboard but leaves the box focused, and focus()
  // on a focused box changes nothing, so the keyboard stayed shut after the
  // first time (Via, 2026-11-29). Blur first so the focus change asks again.
  if (document.activeElement === terminalInput) terminalInput.blur();
  terminalInput.focus();
  showToast("请点输入法键盘上的🎤（话筒）说话；文字进入草稿，不会自动发送。");
}

function retryWebVoice() {
  rememberWebVoice(true);
  updateVoiceControl();
  toggleVoiceInput();
}

function updateVoiceControl() {
  const supported = typeof speechRecognitionConstructor() === "function";
  const fallback = supported && webVoiceUnavailable();
  voiceButton.hidden = !supported;
  voiceRetryButton.hidden = !fallback;
  voiceButton.disabled = Boolean(pendingComposerSubmit) || composing || Boolean(terminalCommandSession);
  voiceButton.classList.toggle("listening", Boolean(voiceSession));
  voiceButton.setAttribute("aria-pressed", String(Boolean(voiceSession)));
  voiceButton.setAttribute("aria-label", voiceSession ? "停止语音识别"
    : fallback ? "打开键盘，用输入法语音输入" : "语音输入，不打开输入法");
  voiceHelp.textContent = supported
    ? (fallback ? "这个浏览器的网页语音不可用。点话筒按钮会打开键盘，请点输入法键盘上的🎤说话；文字进入草稿，不会自动发送。"
      : microphonePolicyBlocked() ? voiceAccessMessage()
      : "语音由浏览器识别，可能使用其在线服务。结果只填入草稿，核对后再发送。录音时再点一次按钮结束。")
    : "当前浏览器不支持独立语音输入，请使用输入法自带的语音功能。";
}

function finishVoiceInput(session, message = "") {
  if (voiceSession !== session) return;
  voiceSession = null;
  checkpointComposer();
  if (message) showToast(message);
}

function stopVoiceInput(abort = false) {
  const session = voiceSession;
  if (!session) return;
  // Detach before abort: a browser may deliver late result/end events.
  if (abort) finishVoiceInput(session);
  try {
    if (abort) session.recognition.abort();
    else session.recognition.stop();
  } catch {
    finishVoiceInput(session, "语音已停止，已识别文字保留在草稿中。");
    try { session.recognition.abort(); } catch { /* The service may already be stopped. */ }
  }
}

function toggleVoiceInput() {
  if (voiceSession) {
    stopVoiceInput();
    return;
  }
  const Recognition = speechRecognitionConstructor();
  if (typeof Recognition !== "function" || pendingComposerSubmit || composing || terminalCommandSession) return;
  if (webVoiceUnavailable()) {
    useInputMethodVoice();
    return;
  }
  if (microphonePolicyBlocked()) {
    showToast(voiceAccessMessage());
    return;
  }
  const value = terminalInput.value;
  const start = terminalInput.selectionStart ?? value.length;
  const end = terminalInput.selectionEnd ?? start;
  let recognition;
  try { recognition = new Recognition(); } catch (error) {
    showToast(webVoiceUnavailableNow(voiceStartFailureMessage(error)));
    return;
  }
  const session = { recognition, before: value.slice(0, start), after: value.slice(end), received: false,
    heard: false };
  recognition.lang = navigator.language || "zh-CN";
  recognition.continuous = true;
  recognition.interimResults = false;
  recognition.maxAlternatives = 1;
  recognition.onaudiostart = () => { session.heard = true; };
  recognition.onresult = event => {
    if (voiceSession !== session) return;
    session.heard = true;
    const text = Array.from(event.results).filter(result => result.isFinal)
      .map(result => result[0]?.transcript || "").join("");
    if (!text) return;
    session.received = true;
    terminalInput.value = session.before + text + session.after;
    checkpointComposer();
    const caret = session.before.length + text.length;
    terminalInput.setSelectionRange(caret, caret);
  };
  recognition.onerror = event => {
    if (voiceSession !== session) return;
    const messages = {
      "not-allowed": voiceAccessMessage(),
      "service-not-allowed": "当前浏览器未提供可用的语音识别服务。若在微信内，可尝试在外部浏览器打开，或使用输入法语音；草稿已保留。",
      "audio-capture": "无法使用麦克风，请检查麦克风或使用输入法语音。",
      "network": "浏览器语音服务连接失败，请重试或使用输入法语音。",
      "no-speech": "没有识别到语音，请重试；原草稿已保留。",
    };
    stopVoiceInput(true);
    const code = event.error || "unknown";
    // These mean the browser cannot do web voice at all, not a passing hiccup.
    // So does any other error before the microphone ever started: Via
    // (2026-12-06) ends every attempt that way with a code outside this list,
    // so it was never remembered and 语音 never fell back to the keyboard.
    const unavailable = ["not-allowed", "service-not-allowed", "network", "language-not-supported"]
      .includes(code) || (!session.heard && !["no-speech", "audio-capture"].includes(code));
    const message = messages[code] || (unavailable
      ? `这个浏览器的网页语音没能启动（${code}），草稿已保留。`
      : `语音识别已停止（${code}），已识别文字保留在草稿中。`);
    showToast(unavailable ? webVoiceUnavailableNow(message) : message);
  };
  recognition.onend = () => finishVoiceInput(session, session.received
    ? "语音已填入草稿，核对后点击 Enter 发送。" : "没有识别到语音，原草稿已保留。");
  voiceSession = session;
  terminalTools.open = false;
  terminalInput.blur();
  updateAttachmentControls();
  try {
    recognition.start();
    showToast("正在听… 再点一次按钮停止；不会自动发送。");
  } catch (error) {
    finishVoiceInput(session, webVoiceUnavailableNow(voiceStartFailureMessage(error)));
    try { recognition.abort(); } catch { /* A failed start may have no active service. */ }
  }
}

function updateRecoveryIndicator() {
  const count = draftStore.submissions.filter(item => item.status !== "reviewed").length;
  recoveryIndicator.hidden = count === 0;
  const label = count ? `${count} 条提交尚未核对，原文已保留，可从提交记录恢复` : "附件、提交记录和终端控制";
  const summary = terminalTools.querySelector("summary");
  summary.setAttribute("aria-label", label);
  summary.title = label;
  submissionSummary.textContent = count ? `提交记录 · ${count} 条待核对` : "提交记录 · 本标签页最近 20 条";
}

function renderRecoveryHistory() {
  updateRecoveryIndicator();
  if (!submissionList || !uploadHistoryList) return;
  const labels = {
    preparing: "准备提交", submitted: "已提交 · 未确认送达", "needs-enter": "回车未发送",
    uncertain: "送达状态不确定", failed: "提交失败", reviewed: "已手动核对",
  };
  submissionList.replaceChildren();
  for (const item of [...draftStore.submissions].reverse()) {
    const row = document.createElement("div");
    row.className = "recovery-item";
    const label = document.createElement("small");
    label.textContent = new Date(item.time).toLocaleTimeString() + " · " + (labels[item.status] || item.status);
    const preview = document.createElement("p");
    preview.textContent = item.text || "仅附件";
    if (item.references?.length) preview.textContent += " · " + item.references.map(ref => ref.name).join(", ");
    row.append(label, preview);
    for (const [action, title] of [["restore", "恢复原文"], ["copy", "复制"], ["review", "已核对"], ["remove", "移除记录"]]) {
      const button = document.createElement("button");
      button.type = "button";
      button.dataset.submission = item.id;
      button.dataset.recovery = action;
      button.textContent = title;
      if (action === "review") button.disabled = item.status === "reviewed";
      row.append(button);
    }
    submissionList.append(row);
  }
  if (!draftStore.submissions.length) submissionList.textContent = "暂无提交记录";
  uploadHistoryList.replaceChildren();
  for (const item of [...draftStore.uploads].reverse()) {
    const row = document.createElement("p");
    row.textContent = item.name + " · " + (item.status === "failed" ? "失败：" : "") + item.detail;
    uploadHistoryList.append(row);
  }
  if (!draftStore.uploads.length) uploadHistoryList.textContent = "暂无上传记录";
}

function recoverSubmission(id, action) {
  const item = draftStore.submissions.find(entry => entry.id === id);
  if (!item) return;
  if (action === "review") {
    if (pendingComposerSubmit?.recordId === id) {
      showToast("请先通过输入框上方的核对选项处理当前提交。");
      return;
    }
    draftStore.update(id, "reviewed");
    renderRecoveryHistory();
  } else if (action === "remove") {
    if (pendingComposerSubmit?.recordId === id) return;
    draftStore.remove(id);
    renderRecoveryHistory();
  } else if (action === "copy") {
    const text = item.text || (item.references || []).map(ref => ref.reference).join("\n");
    if (!navigator.clipboard?.writeText) {
      showToast("此浏览器无法直接复制，请恢复原文后复制。");
      return;
    }
    navigator.clipboard.writeText(text).catch(() => showToast("复制失败，原文仍保留在记录中。"));
  } else if (action === "restore") {
    if (pendingComposerSubmit || voiceSession || terminalInput.value || terminalCommandSession) {
      showToast("当前草稿仍有内容，请先处理；不会把两条消息拼接起来。");
      return;
    }
    terminalInput.value = item.text || (item.references || []).map(ref => ref.reference).join("\n");
    checkpointComposer();
    terminalTools.open = false;
    terminalInput.focus({ preventScroll: true });
    showToast("原文已恢复，尚未重新发送。先核对终端，避免重复提交。");
  }
}

function inviteFromFragment() {
  if (cachedInvite) return cachedInvite;
  const params = new URLSearchParams(location.hash.slice(1));
  const entries = Array.from(params.entries());
  if (entries.length !== 1 || entries[0][0] !== "invite" || !entries[0][1]) {
    throw new Error("This Live Remote link is incomplete or has an invalid invite fragment");
  }
  cachedInvite = entries[0][1];
  return cachedInvite;
}

function setStatus(message, kind = "pending") {
  statusText.textContent = message;
  statusText.title = message;
  statusText.setAttribute("aria-label", message);
  connection.classList.toggle("online", kind === "online");
  connection.classList.toggle("error", kind === "error");
  document.body.dataset.connection = kind;
}

function markEvidence(name, state, label = state) {
  const item = evidence[name];
  if (!item) return;
  item.classList.remove("pending", "pass", "fail");
  item.classList.add(state);
  item.querySelector("b").textContent = label;
  item.dataset.state = state;
}

function showToast(message) {
  toast.textContent = message;
  toast.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toast.classList.remove("show"), 2200);
}

function nonEmptyText(value) {
  return typeof value === "string" ? value.trim() : "";
}

function finiteNumber(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function clampPercent(value) {
  const number = finiteNumber(value);
  return number === null ? null : Math.min(100, Math.max(0, number));
}

function humanizeTokens(value) {
  const tokens = finiteNumber(value);
  if (tokens === null) return "—";
  if (tokens < 1_000) return Math.round(tokens).toString();
  if (tokens < 1_000_000) {
    const thousands = tokens / 1_000;
    return (Number.isInteger(thousands) ? thousands.toString() : thousands.toFixed(1)) + "k";
  }
  const millions = tokens / 1_000_000;
  return (Number.isInteger(millions) ? millions.toString() : millions.toFixed(1)) + "M";
}

function humanizeModel(value) {
  const raw = nonEmptyText(value);
  if (!raw) return "—";
  const withoutMarker = raw.split("[", 1)[0];
  if (!withoutMarker.startsWith("claude-")) return withoutMarker;
  const parts = withoutMarker.slice("claude-".length).split("-");
  const family = parts.shift();
  const version = parts.filter((part) => !(/^\d{8}$/.test(part)));
  if (!family || version.length === 0 || !version.every((part) => /^\d+$/.test(part))) {
    return withoutMarker.slice("claude-".length);
  }
  return family[0].toUpperCase() + family.slice(1) + " " + version.join(".");
}

function contextUsedPercent(usage, tool) {
  const used = finiteNumber(usage?.used_tokens);
  const limit = finiteNumber(usage?.limit_tokens);
  if (used === null || limit === null || limit <= 0) return null;
  const baseline = nonEmptyText(tool).toLowerCase() === "codex" ? 12_000 : 0;
  const effectiveWindow = limit - baseline;
  const numerator = effectiveWindow > 0 ? Math.max(0, used - baseline) : used;
  const denominator = effectiveWindow > 0 ? effectiveWindow : limit;
  return clampPercent((numerator / denominator) * 100);
}

function setMeter(element, value) {
  const percent = clampPercent(value);
  const fill = percent ?? 0;
  element.style.setProperty("--meter-fill", fill + "%");
  element.classList.toggle("warning", percent !== null && percent >= 80);
  if (percent === null) {
    element.removeAttribute("aria-valuenow");
    element.setAttribute("aria-valuetext", "Not reported");
    return;
  }
  const rounded = Math.round(percent);
  element.setAttribute("aria-valuenow", rounded.toString());
  element.setAttribute("aria-valuetext", rounded + "% used");
}

function formatResetIn(value) {
  const resetAt = finiteNumber(value);
  if (resetAt === null) return null;
  const seconds = Math.floor(resetAt - Date.now() / 1_000);
  if (seconds <= 0) return null;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes + "m";
  if (minutes < 1_440) {
    return Math.floor(minutes / 60) + "h" + String(minutes % 60).padStart(2, "0") + "m";
  }
  return Math.floor(minutes / 1_440) + "d" + Math.floor((minutes % 1_440) / 60) + "h";
}

function renderQuota(valueElement, meterElement, resetElement, percentValue, resetValue) {
  const percent = clampPercent(percentValue);
  valueElement.textContent = percent === null ? "—" : Math.round(percent) + "%";
  setMeter(meterElement, percent);
  const reset = formatResetIn(resetValue);
  resetElement.textContent = percent === null
    ? "Not reported"
    : reset
      ? "Resets in " + reset
      : "Reset time unavailable";
}

function agentMark(tool) {
  switch (nonEmptyText(tool).toLowerCase()) {
    case "claude code": return "CC";
    case "codex": return "CX";
    case "opencode": return "OC";
    case "shell": return ">_";
    default: return "AI";
  }
}

function metadataLocation(metadata) {
  const kind = nonEmptyText(metadata?.target_kind).toLowerCase();
  const host = nonEmptyText(metadata?.host_label);
  const project = nonEmptyText(metadata?.project_path);
  let target = "";
  if (kind === "ssh") {
    const hostParts = host.split("@");
    target = host ? "SSH · " + hostParts[hostParts.length - 1] : "SSH";
  } else if (kind === "wsl") {
    target = host ? "WSL · " + host : "WSL";
  } else if (kind === "container") {
    target = host ? "Container · " + host : "Container";
  } else if (kind === "local") {
    target = "Local";
  }
  return [target, project].filter(Boolean).join(" · ") || "Host metadata received";
}

function gitSummary(git) {
  if (!git) return "";
  const parts = [];
  const branch = nonEmptyText(git.branch);
  if (branch) parts.push(branch);
  const worktree = nonEmptyText(git.worktree?.name);
  if (worktree) parts.push("worktree " + worktree);
  const changed = finiteNumber(git.changed);
  const staged = finiteNumber(git.staged);
  if (changed !== null && changed > 0) parts.push(changed + " changed");
  if (staged !== null && staged > 0) parts.push(staged + " staged");
  const insertions = finiteNumber(git.insertions) ?? 0;
  const deletions = finiteNumber(git.deletions) ?? 0;
  if (insertions > 0 || deletions > 0) parts.push("+" + insertions + " −" + deletions);
  const ahead = finiteNumber(git.ahead) ?? 0;
  const behind = finiteNumber(git.behind) ?? 0;
  if (ahead > 0) parts.push("↑" + ahead);
  if (behind > 0) parts.push("↓" + behind);
  const hasWorkingChanges = (changed ?? 0) > 0
    || (staged ?? 0) > 0
    || insertions > 0
    || deletions > 0;
  if (git.dirty === true && !hasWorkingChanges) parts.push("dirty");
  return parts.join(" · ");
}

function updateTelemetrySummary() {
  if (!agentSummary) return;
  agentSummary.querySelectorAll("[data-telemetry-source]").forEach(element => {
    const source = document.getElementById(element.dataset.telemetrySource);
    if (!source) return;
    element.textContent = source.textContent;
    element.title = source.title || source.textContent;
  });
  agentSummary.title = [agentLocation.textContent, agentContextDetail.textContent,
    agentQuotaFiveReset.textContent, agentQuotaWeekReset.textContent].filter(Boolean).join(" · ");
}

function renderAgentTelemetry(metadata, tool, refreshCountdowns = false) {
  currentSessionMetadata = metadata;
  currentSessionTool = tool;
  const signature = JSON.stringify([tool, metadata]);
  if (!refreshCountdowns && signature === renderedTelemetrySignature) return;
  renderedTelemetrySignature = signature;

  const toolName = nonEmptyText(tool) || "Agent session";
  agentTool.textContent = toolName;
  agentToolMark.textContent = agentMark(toolName);

  if (!metadata) {
    agentTelemetry.classList.add("pending");
    agentTelemetry.classList.remove("ready");
    agentLocation.textContent = "Encrypted Agent Dock metadata will appear here.";
    agentLocation.removeAttribute("title");
    agentModel.textContent = "—";
    agentModel.removeAttribute("title");
    agentEffort.textContent = "—";
    agentContextValue.textContent = "—";
    agentContextDetail.textContent = "Not reported";
    setMeter(agentContextMeter, null);
    renderQuota(agentQuotaFive, agentQuotaFiveMeter, agentQuotaFiveReset, null, null);
    renderQuota(agentQuotaWeek, agentQuotaWeekMeter, agentQuotaWeekReset, null, null);
    agentGit.hidden = true;
    updateTelemetrySummary();
    return;
  }

  agentTelemetry.classList.remove("pending");
  agentTelemetry.classList.add("ready");
  const location = metadataLocation(metadata);
  agentLocation.textContent = location;
  agentLocation.title = location;

  const rawModel = nonEmptyText(metadata.model);
  agentModel.textContent = humanizeModel(rawModel);
  if (rawModel) agentModel.title = rawModel;
  else agentModel.removeAttribute("title");
  agentEffort.textContent = nonEmptyText(metadata.effort).toLowerCase() || "—";

  const usage = metadata.usage;
  const contextPercent = contextUsedPercent(usage, toolName);
  agentContextValue.textContent = contextPercent === null
    ? "—"
    : Math.floor(contextPercent) + "%";
  const used = finiteNumber(usage?.used_tokens);
  const limit = finiteNumber(usage?.limit_tokens);
  agentContextDetail.textContent = used === null
    ? "Not reported"
    : limit !== null && limit > 0
      ? humanizeTokens(used) + " / " + humanizeTokens(limit) + " tokens"
      : humanizeTokens(used) + " tokens";
  setMeter(agentContextMeter, contextPercent);

  const subscription = metadata.subscription;
  renderQuota(
    agentQuotaFive,
    agentQuotaFiveMeter,
    agentQuotaFiveReset,
    subscription?.five_hour_pct,
    subscription?.five_hour_resets_at,
  );
  renderQuota(
    agentQuotaWeek,
    agentQuotaWeekMeter,
    agentQuotaWeekReset,
    subscription?.week_pct,
    subscription?.week_resets_at,
  );

  const git = gitSummary(metadata.git);
  agentGit.hidden = !git;
  agentGitValue.textContent = git;
  updateTelemetrySummary();
}

function reportLabEvent(name) {
  if (!labMode) return;
  fetch(`/lab-events/${name}`, {
    method: "POST",
    cache: "no-store",
    keepalive: true,
  }).catch(() => {});
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

function setUploadStatus(message, kind = "idle", completed = 0, total = 0) {
  clearTimeout(uploadStatusTimer);
  const generation = ++uploadStatusGeneration;
  uploadStatus.hidden = kind === "idle";
  dismissUpload.hidden = kind === "idle" || kind === "uploading";
  uploadLabel.textContent = message;
  uploadStatus.classList.toggle("uploading", kind === "uploading");
  uploadStatus.classList.toggle("complete", kind === "complete");
  uploadStatus.classList.toggle("failed", kind === "failed");
  if (total > 0 && kind !== "complete" && kind !== "idle") {
    uploadProgress.hidden = false;
    uploadProgress.max = total;
    uploadProgress.value = Math.min(Math.max(completed, 0), total);
  } else {
    uploadProgress.hidden = true;
    uploadProgress.max = 1;
    uploadProgress.value = 0;
  }
  if (kind === "complete") {
    uploadLabel.textContent = "上传完成 · 详情在＋的上传记录中";
    uploadStatusTimer = setTimeout(() => {
      if (generation === uploadStatusGeneration && !attachmentActive && attachmentQueue.length === 0) {
        uploadStatus.hidden = true;
      }
    }, 2200);
  }
  updateAttachmentControls();
}

function updateAttachmentControls() {
  const uploading = attachmentActive || attachmentReading || attachmentQueue.length > 0;
  attachmentButtons.forEach((button) => { button.disabled = !sessionReady || Boolean(pendingComposerSubmit) || Boolean(terminalCommandSession); });
  enterButton.disabled = !sessionReady || uploading || Boolean(voiceSession)
    || (pendingComposerSubmit ? pendingComposerSubmit.state !== "needs-enter"
      : !terminalCommandSession && !terminalInput.value && pendingAttachmentReferences.length === 0);
  terminalInput.readOnly = pendingComposerSubmit !== null || Boolean(voiceSession);
  pasteButton.disabled = terminalInput.readOnly;
  document.querySelectorAll("[data-key='escape']").forEach(button => {
    button.disabled = !sessionReady || Boolean(terminalInput.value) || Boolean(pendingComposerSubmit) || Boolean(voiceSession)
      || draftStore.escapeSent;
  });
  updateVoiceControl();
  terminalCommandControls.hidden = !terminalCommandSession;
  terminalCommandStart.disabled = !canStartTerminalCommands();
  terminalInput.placeholder = terminalCommandSession
    ? "终端编辑：输入按键…" : "输入消息…";
}

function canStartTerminalCommands() {
  return !terminalCommandSession && sessionReady && joiner && socket?.readyState === WebSocket.OPEN
    && typeof joiner.sendInput === "function" && typeof joiner.sendNamedKey === "function"
    && !pendingComposerSubmit && !voiceSession && !composing
    && !attachmentActive && !attachmentReading && attachmentQueue.length === 0
    && pendingAttachmentReferences.length === 0;
}

function startTerminalCommands(openSlash = false) {
  if (terminalCommandSession || !canStartTerminalCommands()) return false;
  const draft = openSlash ? "" : terminalInput.value;
  const selection = [terminalInput.selectionStart ?? draft.length, terminalInput.selectionEnd ?? draft.length];
  if (openSlash) try {
    // Typed input opens the provider's own completion menu; a bracketed paste
    // is a different operation and must not replace this first slash.
    socket.send(joiner.sendInput("/"));
  } catch (error) {
    showToast(String(error));
    return false;
  }
  terminalCommandSession = { socket, joiner, draft, selection };
  terminalTools.open = false;
  clearComposer();
  draftStore.saveDraft(draft);
  if (openSlash) draftStore.setEscapeSent(false);
  setComposerStatus("终端编辑：可直接修改电脑上未发送的输入（← → 移动，⌫ 删除）；↑↓ 选择，Enter 发送或确认。完成后返回消息草稿。");
  scrollTerminalHistoryToLive();
  if (openSlash) markInputSent();
  updateAttachmentControls();
  terminalInput.focus({ preventScroll: true });
  return true;
}

function finishTerminalCommands(message = "已返回消息草稿。发送前，请确认上方终端已回到消息输入状态。") {
  if (!terminalCommandSession) return;
  const { draft, selection } = terminalCommandSession;
  const unsent = terminalInput.value;
  terminalCommandSession = null;
  // Leaving/reconnecting changes local UI only, never sends Escape, clears a
  // native draft, or replays a command whose result cannot be established.
  if (draft && unsent) {
    const { item } = draftStore.add(unsent, []);
    draftStore.update(item.id, "uncertain");
    renderRecoveryHistory();
    message = "原草稿已恢复，终端文字保存在＋的提交记录中。请核对上方终端后再操作。";
  }
  terminalInput.value = draft || unsent;
  if (draft && selection) terminalInput.setSelectionRange(...selection);
  draftStore.saveDraft(terminalInput.value);
  resizeComposer();
  setComposerStatus(message);
  updateAttachmentControls();
}

function terminalCommandConnectionActive() {
  return terminalCommandSession && sessionReady
    && terminalCommandSession.socket === socket && terminalCommandSession.joiner === joiner
    && socket?.readyState === WebSocket.OPEN;
}

function sendTerminalCommandText(text, paste = false) {
  if (!text) return false;
  if (!terminalCommandConnectionActive()) {
    finishTerminalCommands("终端编辑已中断。请核对上方终端；未发送文字保留在草稿，不会自动重发。");
    return false;
  }
  try {
    socket.send(paste ? joiner.sendPaste(text) : joiner.sendInput(text));
  } catch (error) {
    finishTerminalCommands("终端编辑发送失败，未发送文字保留在草稿。请先核对上方终端。");
    showToast(String(error));
    return false;
  }
  terminalInput.value = "";
  draftStore.setEscapeSent(false);
  resizeComposer();
  scrollTerminalHistoryToLive();
  markInputSent();
  updateAttachmentControls();
  return true;
}

function resetAttachmentUploads(message = null, preserveQueue = true) {
  const interrupted = attachmentActive || attachmentReading || attachmentQueue.length > 0;
  attachmentGeneration += 1;
  // A transfer that reached WASM may already have been staged by the Host
  // when the socket closed. Do not replay that ambiguous item; keep only
  // files that had not started on the wire and report the interrupted name.
  let interruptedName = null;
  if (preserveQueue && attachmentActive && !attachmentReading && attachmentQueue.length > 0) {
    const interruptedItem = attachmentQueue.shift();
    interruptedName = interruptedItem.file.name || "attachment";
    attachmentBatchFailed += 1;
    attachmentBatchFailedNames.push(interruptedName);
  }
  if (!preserveQueue) {
    attachmentQueue = [];
    attachmentBatchTotal = 0;
    attachmentBatchDone = 0;
    attachmentBatchFailed = 0;
    attachmentBatchFailedNames = [];
  }
  attachmentActive = false;
  attachmentReading = false;
  attachmentActiveSize = 0;
  dragDepth = 0;
  terminalCard.classList.remove("drag-active");
  if (message && interrupted) {
    if (interruptedName) {
      draftStore.upload(interruptedName, message, "failed");
      renderRecoveryHistory();
    }
    const queued = attachmentQueue.length;
    const detail = interruptedName ? `${message} · ${interruptedName} was interrupted` : message;
    setUploadStatus(
      queued > 0 ? `${detail} · ${queued} file(s) waiting to retry` : detail,
      "failed",
    );
  } else if (!sessionReady && !uploadStatus.classList.contains("failed")) {
    setUploadStatus("Upload unlocks after the secure session is ready");
  }
}

function queuedAttachmentBytes() {
  return attachmentQueue.reduce((total, item) => total + item.file.size, 0);
}

function enqueueAttachments(files, forceImage = false) {
  if (terminalCommandSession) {
    showToast("请先返回消息草稿，再添加附件。");
    return;
  }
  if (pendingComposerSubmit) {
    showToast("请先核对当前提交，再添加附件。");
    return;
  }
  const candidates = Array.from(files ?? []);
  if (candidates.length === 0) return;
  if (!sessionReady) {
    showToast("Wait for the secure session before uploading");
    return;
  }

  if (attachmentQueue.length === 0 && !attachmentActive) {
    attachmentBatchTotal = 0;
    attachmentBatchDone = 0;
    attachmentBatchFailed = 0;
    attachmentBatchFailedNames = [];
  }
  let pendingBytes = queuedAttachmentBytes();
  let rejected = null;
  for (const file of candidates) {
    if (!file || typeof file.arrayBuffer !== "function") continue;
    if (attachmentQueue.length >= ATTACHMENT_QUEUE_MAX_FILES) {
      rejected = `Only ${ATTACHMENT_QUEUE_MAX_FILES} pending attachments are allowed`;
      break;
    }
    if (file.size > ATTACHMENT_MAX_BYTES) {
      rejected = `${file.name || "Attachment"} exceeds the ${ATTACHMENT_MAX_BYTES / (1024 * 1024)} MiB limit`;
      continue;
    }
    if (pendingBytes + file.size > ATTACHMENT_QUEUE_MAX_BYTES) {
      rejected = `Pending attachments exceed the ${ATTACHMENT_QUEUE_MAX_BYTES / (1024 * 1024)} MiB queue limit`;
      continue;
    }
    attachmentQueue.push({
      file,
      isImage: forceImage || file.type.toLowerCase().startsWith("image/"),
    });
    attachmentBatchTotal += 1;
    pendingBytes += file.size;
  }

  if (rejected) showToast(rejected);
  if (attachmentQueue.length > 0 && !attachmentActive) {
    setUploadStatus(`${attachmentQueue.length} attachment(s) queued`, "uploading");
  } else if (attachmentQueue.length > 1 && attachmentActive) {
    setUploadStatus(`${attachmentQueue.length - 1} attachment(s) queued behind the active upload`, "uploading");
  }
  startNextAttachment();
}

async function startNextAttachment() {
  if (
    attachmentActive
    || attachmentReading
    || attachmentQueue.length === 0
    || !sessionReady
    || !joiner
    || socket?.readyState !== WebSocket.OPEN
  ) {
    return;
  }

  // Keep the active item at the head until the Host confirms it. A reconnect
  // can then retry the same File handle instead of silently losing it.
  const item = attachmentQueue[0];
  const generation = attachmentGeneration;
  const activeJoiner = joiner;
  attachmentActive = true;
  attachmentReading = true;
  attachmentActiveSize = item.file.size;
  const position = attachmentBatchDone + attachmentBatchFailed + 1;
  setUploadStatus(
    `${position}/${attachmentBatchTotal} · Reading ${item.file.name || "attachment"}…`,
    "uploading",
    0,
    item.file.size,
  );
  try {
    const bytes = new Uint8Array(await item.file.arrayBuffer());
    if (generation !== attachmentGeneration || activeJoiner !== joiner) return;
    const action = JSON.parse(activeJoiner.startAttachment(
      item.file.name || "attachment",
      item.file.type || "",
      item.isImage,
      bytes,
    ));
    attachmentReading = false;
    flushOutbound();
    applyAction(action);
  } catch (error) {
    if (generation !== attachmentGeneration || activeJoiner !== joiner) return;
    attachmentReading = false;
    attachmentActive = false;
    attachmentActiveSize = 0;
    if (attachmentQueue[0] === item) attachmentQueue.shift();
    attachmentBatchFailed += 1;
    attachmentBatchFailedNames.push(item.file.name || "attachment");
    draftStore.upload(item.file.name || "附件", String(error), "failed");
    renderRecoveryHistory();
    setUploadStatus(`Upload failed: ${error}`, "failed");
    showToast(String(error));
    queueMicrotask(startNextAttachment);
  }
}

function markInputSent() {
  // Sending a key neither changes connection state nor proves Host receipt.
  if (!reportedLabInput) {
    reportedLabInput = true;
    reportLabEvent("input-sent");
  }
}

function flushOutbound() {
  if (!joiner || !socket || socket.readyState !== WebSocket.OPEN) return;
  for (;;) {
    const control = joiner.takeControl();
    if (!control) break;
    socket.send(control);
  }
  for (;;) {
    const frame = joiner.takeOutbound();
    if (frame.length === 0) break;
    socket.send(frame);
  }
}

function stopHeartbeat() {
  clearInterval(heartbeatTimer);
  heartbeatTimer = null;
}

function startHeartbeat() {
  stopHeartbeat();
  const sendHeartbeat = () => {
    if (!joiner || socket?.readyState !== WebSocket.OPEN) return;
    try {
      socket.send(joiner.heartbeatControl());
      if (currentSessionMetadata) {
        renderAgentTelemetry(currentSessionMetadata, currentSessionTool, true);
      }
    } catch (error) {
      showToast(`Heartbeat failed: ${error}`);
    }
  };
  sendHeartbeat();
  heartbeatTimer = setInterval(sendHeartbeat, HEARTBEAT_INTERVAL_MS);
}

function updateHistoryControls(state) {
  const scrollBack = state.scrollBack ?? 0;
  const scrollbackRows = state.scrollbackRows ?? 0;
  historyOlderButton.disabled = scrollbackRows === 0 || scrollBack >= scrollbackRows;
  historyNewerButton.disabled = scrollBack === 0;
  historyLiveButton.disabled = scrollBack === 0;
}

function rgbHex(red, green, blue) {
  return "#" + [red, green, blue]
    .map((channel) => channel.toString(16).padStart(2, "0"))
    .join("");
}

function terminalPaletteColor(index) {
  if (index < TERMINAL_ANSI_DARK_PLUS.length) {
    return TERMINAL_ANSI_DARK_PLUS[index];
  }
  if (index >= 16 && index <= 231) {
    const offset = index - 16;
    const component = (value) => value === 0 ? 0 : 55 + 40 * value;
    return rgbHex(
      component(Math.floor(offset / 36)),
      component(Math.floor((offset % 36) / 6)),
      component(offset % 6),
    );
  }
  if (index >= 232 && index <= 255) {
    const gray = 8 + 10 * (index - 232);
    return rgbHex(gray, gray, gray);
  }
  return null;
}

function terminalColor(encoded, fallback) {
  if (!Number.isInteger(encoded) || encoded === TERMINAL_COLOR_DEFAULT) return fallback;
  if (encoded >= TERMINAL_COLOR_RGB_TAG) {
    const rgb = encoded & 0xff_ffff;
    return rgbHex((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
  }
  return terminalPaletteColor(encoded) ?? fallback;
}

function terminalSelectionPointFromNode(node, offset = 0) {
  let element = node?.nodeType === 3 ? node.parentElement : node;
  const row = element?.closest?.(".terminal-row");
  if (!row) return null;
  const viewRow = Number.parseInt(row.dataset.row ?? "", 10);
  if (!Number.isInteger(viewRow)) return null;
  const cell = element?.closest?.(".terminal-cell");
  const col = Number.parseInt(cell?.dataset.column ?? "0", 10);
  if (!Number.isInteger(col)) return null;
  const textOffset = node?.nodeType === 3
    ? Array.from(String(node.textContent ?? "").slice(0, Math.max(0, offset))).length
    : 0;
  return {
    row: Math.max(0, currentGrid.scrollbackRows - currentGrid.scrollBack + viewRow),
    col: Math.max(0, col + textOffset),
  };
}

function terminalSelectionPointAtClient(x, y) {
  const rect = terminal.getBoundingClientRect();
  const lineHeight = terminalLineHeight();
  const maxRow = Math.max(0, currentGrid.rows - 1);
  const viewRow = Math.max(0, Math.min(maxRow, Math.floor((y - rect.top) / lineHeight)));
  const hit = document.elementFromPoint?.(x, y)?.closest?.(".terminal-cell");
  const hitRow = hit?.closest?.(".terminal-row");
  const hitColumn = Number.parseInt(hit?.dataset.column ?? "", 10);
  const col = Number.isInteger(hitColumn)
    ? hitColumn
    : Math.max(0, Math.min(
      currentGrid.cols,
      Math.floor((x - rect.left) / Math.max(1, rect.width / Math.max(1, currentGrid.cols))),
    ));
  const row = Number.parseInt(hitRow?.dataset.row ?? "", 10);
  return {
    row: Math.max(0, currentGrid.scrollbackRows - currentGrid.scrollBack
      + (Number.isInteger(row) ? row : viewRow)),
    col,
  };
}

function cacheTerminalSelectionRows() {
  if (!terminalSelectionCapture) return;
  const firstRow = Math.max(0, currentGrid.scrollbackRows - currentGrid.scrollBack);
  for (const [index, line] of currentTerminalLines.entries()) {
    terminalSelectionCapture.rows.set(firstRow + index, String(line ?? ""));
  }
  while (terminalSelectionCapture.rows.size > TERMINAL_SELECTION_CACHE_LIMIT) {
    const oldest = terminalSelectionCapture.rows.keys().next().value;
    if (oldest === undefined) break;
    terminalSelectionCapture.rows.delete(oldest);
  }
}

function terminalSelectionText(capture = terminalSelectionCapture) {
  if (!capture?.anchor || !capture?.head) return "";
  const forward = (capture.anchor.row < capture.head.row)
    || (capture.anchor.row === capture.head.row && capture.anchor.col <= capture.head.col);
  const start = forward ? capture.anchor : capture.head;
  const end = forward ? capture.head : capture.anchor;
  const lines = [];
  for (let row = start.row; row <= end.row; row += 1) {
    const chars = Array.from(capture.rows.get(row) ?? "");
    const from = row === start.row ? start.col : 0;
    const to = row === end.row ? end.col : chars.length;
    lines.push(chars.slice(from, Math.max(from, to)).join(""));
  }
  return lines.join("\n");
}

function updateTerminalSelectionFromPointer() {
  if (!terminalSelectionCapture || !terminalSelectionPointer) return;
  const rect = terminalViewport.getBoundingClientRect();
  const y = terminalSelectionPointer.y;
  const edgeY = y < rect.top ? rect.top : y > rect.bottom ? rect.bottom : y;
  terminalSelectionCapture.head = terminalSelectionPointAtClient(
    terminalSelectionPointer.x,
    edgeY,
  );
  cacheTerminalSelectionRows();
}

function renderTerminalCells(state) {
  const cellRows = state.cellRows;
  if (!Array.isArray(cellRows)) {
    terminal.textContent = state.lines.join("\n");
    terminal.removeAttribute("aria-label");
    terminal.dataset.renderMode = "text";
    renderedRowKeys = [];
    return;
  }

  terminal.setAttribute("aria-label", state.lines.join("\n"));
  const gridKey = `${state.cols}x${state.rows}`;
  if (
    terminal.dataset.renderMode !== "cells"
    || terminal.dataset.grid !== gridKey
    || terminal.childElementCount !== state.rows
  ) {
    terminal.replaceChildren();
    terminal.dataset.renderMode = "cells";
    terminal.dataset.grid = gridKey;
    renderedRowKeys = [];
  }

  for (let rowIndex = 0; rowIndex < state.rows; rowIndex += 1) {
    const cells = Array.isArray(cellRows[rowIndex]) ? cellRows[rowIndex] : [];
    const rowKey = JSON.stringify(cells);
    const existing = terminal.children[rowIndex];
    if (existing && renderedRowKeys[rowIndex] === rowKey) continue;
    const row = buildTerminalRow(rowIndex, cells, state.cols);
    if (existing) terminal.replaceChild(row, existing);
    else terminal.append(row);
    renderedRowKeys[rowIndex] = rowKey;
  }
}

function buildTerminalRow(rowIndex, cells, cols) {
  const row = document.createElement("span");
  row.className = "terminal-row";
  row.dataset.row = String(rowIndex);
  row.style.width = cols + "ch";
  row.setAttribute("aria-hidden", "true");

  for (const cell of cells) {
    if (!Array.isArray(cell) || cell.length < 6) continue;
    const column = cell[TERMINAL_CELL_COLUMN];
    const requestedWidth = cell[TERMINAL_CELL_WIDTH];
    if (!Number.isInteger(column) || column < 0 || column >= cols) continue;
    if (!Number.isInteger(requestedWidth) || requestedWidth < 1) continue;

    const width = Math.min(requestedWidth, cols - column);
    const flags = Number.isInteger(cell[TERMINAL_CELL_FLAGS])
      ? cell[TERMINAL_CELL_FLAGS]
      : 0;
    let foreground = terminalColor(
      cell[TERMINAL_CELL_FOREGROUND],
      "var(--terminal-fg)",
    );
    let background = terminalColor(
      cell[TERMINAL_CELL_BACKGROUND],
      "var(--terminal-bg)",
    );
    if ((flags & TERMINAL_FLAG_REVERSE) !== 0) {
      [foreground, background] = [background, foreground];
    }
    if ((flags & TERMINAL_FLAG_HIDDEN) !== 0) foreground = background;

    const glyph = document.createElement("span");
    glyph.className = "terminal-cell";
    glyph.dataset.column = String(column);
    glyph.dataset.width = String(width);
    glyph.style.left = column + "ch";
    glyph.style.width = width + "ch";
    glyph.style.setProperty("--cell-fg", foreground);
    glyph.style.setProperty("--cell-bg", background);
    const backgroundCode = cell[TERMINAL_CELL_BACKGROUND];
    if (
      (Number.isInteger(backgroundCode) && backgroundCode >= 0)
      || (flags & TERMINAL_FLAG_REVERSE) !== 0
    ) {
      glyph.style.backgroundColor = background;
    }
    if ((flags & TERMINAL_FLAG_BOLD) !== 0) glyph.classList.add("terminal-bold");
    if ((flags & TERMINAL_FLAG_ITALIC) !== 0) glyph.classList.add("terminal-italic");
    if ((flags & TERMINAL_FLAG_UNDERLINE) !== 0) {
      glyph.classList.add("terminal-underline");
    }
    if ((flags & TERMINAL_FLAG_STRIKETHROUGH) !== 0) {
      glyph.classList.add("terminal-strikethrough");
    }
    if ((flags & TERMINAL_FLAG_FAINT) !== 0) glyph.classList.add("terminal-faint");
    glyph.textContent = typeof cell[TERMINAL_CELL_CHARACTER] === "string"
      ? cell[TERMINAL_CELL_CHARACTER]
      : " ";
    row.append(glyph);
  }

  return row;
}

// Queue one terminal render for the next animation frame. The Host sends one
// HostOutput frame per PTY read, so a burst of frames must collapse into a
// single grid render; renderState() always reflects the latest Joiner state.
function scheduleRender() {
  if (renderFrame !== 0) return;
  renderFrame = requestAnimationFrame(() => {
    renderFrame = 0;
    renderTerminal();
  });
}

function renderTerminal(renderedState = null) {
  if (!joiner) return;
  if (renderFrame !== 0) {
    cancelAnimationFrame(renderFrame);
    renderFrame = 0;
  }
  const state = prepareTerminalScrollState(renderedState ?? JSON.parse(joiner.renderState()));
  if (state.title) sessionTitle.textContent = state.title;
  if (state.tool) sessionMeta.textContent = state.tool + " · protocol v7 · E2EE";
  renderAgentTelemetry(state.metadata ?? null, state.tool ?? "");
  if (state.cols > 0 && state.rows > 0) {
    currentGrid = {
      cols: state.cols,
      rows: state.rows,
      scrollBack: state.scrollBack ?? 0,
      scrollbackRows: state.scrollbackRows ?? 0,
      evictedRows: state.evictedRows ?? 0,
    };
    currentTerminalLines = Array.isArray(state.lines) ? state.lines.slice() : [];
    cacheTerminalSelectionRows();
    renderTerminalCells(state);
    const historyStatus = currentGrid.scrollBack > 0
      ? ` · ${currentGrid.scrollBack}/${currentGrid.scrollbackRows} rows back`
      : currentGrid.scrollbackRows > 0
        ? ` · ${currentGrid.scrollbackRows} history rows`
        : "";
    terminalSize.textContent = `${state.cols} × ${state.rows} canonical grid${historyStatus}`;
    updateHistoryControls(currentGrid);
    fitTerminal();
    syncTerminalScrollbar(state);
  }
}

function terminalLineHeight() {
  return Number.parseFloat(window.getComputedStyle(terminal).lineHeight) || 20;
}

// The DOM holds one canonical grid. Spacers give its scrollbar the full
// retained-history range; WASM supplies only the bounded intersecting window.
function prepareTerminalScrollState(state) {
  if (!terminalScrollState || !state.rows) {
    terminalScrollIntent = { followTail: (state.scrollBack ?? 0) === 0,
      topRows: (state.scrollbackRows ?? 0) - (state.scrollBack ?? 0) };
    return state;
  }
  const previous = terminalScrollState;
  const intent = terminalScrollIntent;
  const followTail = intent?.followTail ?? previous.followTail;
  const topRows = intent?.topRows ?? (previous.scrollBack > 0
    ? (state.scrollbackRows ?? 0) - (state.scrollBack ?? 0) + previous.localRows
    : previous.top / previous.lineHeight - Math.max(0, (state.evictedRows ?? 0) - previous.evictedRows));
  const historyRows = state.scrollbackRows ?? 0;
  const desiredBack = followTail ? 0 : historyRows - Math.min(historyRows, Math.max(0, Math.floor(topRows)));
  if (desiredBack !== (state.scrollBack ?? 0)) {
    joiner.scrollHistory(desiredBack - (state.scrollBack ?? 0));
    state = JSON.parse(joiner.renderState());
  }
  terminalScrollIntent = { followTail, topRows: Math.max(0, topRows), userScroll: intent?.userScroll === true };
  return state;
}

function syncTerminalScrollbar(state = null) {
  const lineHeight = terminalLineHeight();
  const startRow = currentGrid.scrollbackRows - currentGrid.scrollBack;
  terminalHistoryBefore.style.height = `${startRow * lineHeight}px`;
  terminalHistoryAfter.style.height = `${currentGrid.scrollBack * lineHeight}px`;
  const intent = terminalScrollIntent;
  const followCommand = Boolean(terminalCommandSession && intent?.followTail && !intent?.userScroll && state?.lines);
  if (followCommand) {
    // Fresh inline TUIs can leave most canonical rows blank below their menu.
    // Follow content without cropping or relocating any authenticated rows.
    const contentRows = state.lines.reduce((end, line, index) => line.trim() ? index + 1 : end, 0);
    const cursorRows = state.cursorVisible ? Math.min(currentGrid.rows, state.cursorRow + 1) : 0;
    const endRows = Math.max(contentRows, cursorRows);
    const padding = window.getComputedStyle(terminalViewport);
    const verticalPadding = (Number.parseFloat(padding.paddingTop) || 0) + (Number.parseFloat(padding.paddingBottom) || 0);
    terminalViewport.scrollTop = endRows > 0
      ? Math.max(startRow * lineHeight, (startRow + endRows) * lineHeight + verticalPadding - terminalViewport.clientHeight)
      : terminalViewport.scrollHeight;
  } else {
    terminalViewport.scrollTop = intent?.followTail
      ? terminalViewport.scrollHeight : (intent?.topRows ?? startRow) * lineHeight;
  }
  terminalScrollState = {
    top: terminalViewport.scrollTop, lineHeight,
    localRows: terminalViewport.scrollTop / lineHeight - startRow,
    followTail: followCommand || terminalViewport.scrollTop + terminalViewport.clientHeight >= terminalViewport.scrollHeight - 1,
    scrollBack: currentGrid.scrollBack, evictedRows: currentGrid.evictedRows ?? 0,
  };
  terminalScrollIntent = null;
}

function handleTerminalViewportScroll() {
  if (!joiner || !terminalScrollState) return;
  const top = terminalViewport.scrollTop;
  if (Math.abs(top - terminalScrollState.top) < 0.75) return;
  const topRows = top / terminalScrollState.lineHeight;
  const followTail = top + terminalViewport.clientHeight >= terminalViewport.scrollHeight - 1;
  const desiredBack = followTail ? 0 : currentGrid.scrollbackRows
    - Math.min(currentGrid.scrollbackRows, Math.max(0, Math.floor(topRows)));
  terminalScrollIntent = { topRows, followTail, userScroll: true };
  if (joiner.scrollHistory(desiredBack - currentGrid.scrollBack)) renderTerminal();
  else syncTerminalScrollbar();
}

// ADR-0292: the grid takes the largest size at which every column and row
// fits the viewport, like a native relay pane (ADR-0079), so a large window is
// not left mostly blank. Height only limits growth past the default size: a
// short viewport (an open phone keyboard) never shrinks the text below the
// width fit, and a narrow one still pans at its readable floor.
function fitTerminal() {
  const viewportStyle = window.getComputedStyle(terminalViewport);
  const horizontalPadding =
    (Number.parseFloat(viewportStyle.paddingLeft) || 0) +
    (Number.parseFloat(viewportStyle.paddingRight) || 0);
  const verticalPadding =
    (Number.parseFloat(viewportStyle.paddingTop) || 0) +
    (Number.parseFloat(viewportStyle.paddingBottom) || 0);
  const usable = Math.max(1, terminalViewport.clientWidth - horizontalPadding);
  const usableHeight = Math.max(1, terminalViewport.clientHeight - verticalPadding);
  const widthFit = usable / Math.max(1, currentGrid.cols) / TERMINAL_ADVANCE_EM;
  const heightFit = usableHeight / Math.max(1, currentGrid.rows) / TERMINAL_LINE_HEIGHT_EM;
  const minimumFontSize = window.matchMedia(NARROW_SCREEN_QUERY).matches
    ? NARROW_TERMINAL_MIN_FONT_SIZE
    : TERMINAL_MIN_FONT_SIZE;
  const readable = Math.max(minimumFontSize, Math.min(TERMINAL_DEFAULT_FONT_SIZE, widthFit));
  const fontSize = Math.max(readable, Math.min(widthFit, heightFit));
  // Round down so the last row and column stay inside the viewport.
  terminal.style.fontSize = `${(Math.floor(fontSize * 100) / 100).toFixed(2)}px`;
}

function historyPageRows() {
  return Math.max(1, Math.min(currentGrid.rows, Math.floor(terminalViewport.clientHeight / terminalLineHeight())) - 1);
}

function scrollTerminalHistory(deltaRows) {
  if (!joiner || !Number.isInteger(deltaRows) || deltaRows === 0) return false;
  const before = terminalViewport.scrollTop;
  terminalViewport.scrollTop -= deltaRows * terminalLineHeight();
  handleTerminalViewportScroll();
  return before !== terminalViewport.scrollTop;
}

function scrollTerminalHistoryToLive() {
  if (!joiner) return false;
  const changed = joiner.scrollHistoryToLive();
  const previousTop = terminalViewport.scrollTop;
  terminalScrollIntent = { followTail: true };
  if (typeof joiner.renderState === "function") renderTerminal();
  else terminalViewport.scrollTop = terminalViewport.scrollHeight;
  updateHistoryControls(currentGrid);
  return changed || previousTop !== terminalViewport.scrollTop;
}

function applyAction(action) {
  document.body.dataset.lastAction = action.kind;
  switch (action.kind) {
    case "joined":
      markEvidence("broker", "pass", "passed");
      setStatus("Broker joined · waiting for snapshot");
      break;
    case "bootstrapping":
    case "snapshot_begin":
    case "snapshot_chunk":
      setStatus("Decrypting terminal snapshot…");
      break;
    case "render":
      scheduleRender();
      markEvidence("snapshot", "pass", "passed");
      if (action.message === "Authenticated host output applied") {
        setStatus("Interactive session connected", "online");
        if (!reportedLabOutput) {
          reportedLabOutput = true;
          reportLabEvent("output-applied");
        }
      }
      if (awaitingRoundTrip) {
        markEvidence("input", "pass", "passed");
        awaitingRoundTrip = false;
      }
      break;
    case "active":
      reconnectDelayMs = RECONNECT_BASE_DELAY_MS;
      reconnectAllowed = true;
      sessionReady = true;
      terminalInput.disabled = false;
      terminalInput.placeholder = "输入消息…";
      updateAttachmentControls();
      if (!attachmentActive && attachmentQueue.length === 0 && !uploadStatus.classList.contains("failed")) {
        setUploadStatus("Choose a file/photo, drop one here, or paste an image");
      }
      setStatus("Interactive session connected", "online");
      startNextAttachment();
      break;
    case "session":
      scheduleRender();
      break;
    case "error":
    case "closed":
      interruptComposerSubmission();
      sessionReady = false;
      setStatus(action.message, "error");
      terminalInput.disabled = false;
      updateAttachmentControls();
      resetAttachmentUploads("Upload interrupted; choose the attachment again");
      break;
    case "attachment_started":
      attachmentActive = true;
      setUploadStatus(
        `${attachmentBatchDone + attachmentBatchFailed + 1}/${attachmentBatchTotal} · ${action.name} · waiting for Host credit`,
        "uploading",
        0,
        action.totalBytes,
      );
      break;
    case "attachment_progress":
      attachmentActive = true;
      setUploadStatus(
        `${attachmentBatchDone + attachmentBatchFailed + 1}/${attachmentBatchTotal} · ${action.name} · ${action.phase === "processing" ? "verifying on Host" : `${formatBytes(action.completedBytes)} / ${formatBytes(action.totalBytes)}`}`,
        "uploading",
        action.completedBytes,
        action.totalBytes,
      );
      break;
    case "attachment_complete":
      attachmentQueue.shift();
      attachmentActive = false;
      attachmentActiveSize = 0;
      attachmentBatchDone += 1;
      pendingAttachmentReferences.push({ name: action.name, reference: action.reference });
      draftStore.saveAttachments(pendingAttachmentReferences);
      draftStore.upload(action.name, action.reference, "complete");
      renderRecoveryHistory();
      const finishedBatch = attachmentQueue.length === 0;
      const batchDetail = attachmentBatchFailed > 0
        ? `${attachmentBatchDone}/${attachmentBatchTotal} done · ${attachmentBatchFailed} failed (${attachmentBatchFailedNames.join(", ")})`
        : `${attachmentBatchDone}/${attachmentBatchTotal} · ${action.name} · staged as ${action.reference}`;
      setUploadStatus(
        finishedBatch ? batchDetail : `${attachmentBatchDone}/${attachmentBatchTotal} · ${action.name} · staged as ${action.reference}`,
        finishedBatch && attachmentBatchFailed > 0 ? "failed" : "complete",
        action.totalBytes,
        action.totalBytes,
      );
      markEvidence("attachment", "pass", "passed");
      showToast(`${action.name} uploaded`);
      if (!reportedLabAttachment) {
        reportedLabAttachment = true;
        reportLabEvent("attachment-complete");
      }
      queueMicrotask(startNextAttachment);
      break;
    case "attachment_failed":
      attachmentQueue.shift();
      attachmentActive = false;
      attachmentActiveSize = 0;
      attachmentBatchFailed += 1;
      if (action.name) attachmentBatchFailedNames.push(action.name);
      draftStore.upload(action.name || "附件", action.message, "failed");
      renderRecoveryHistory();
      setUploadStatus(`${attachmentBatchDone + attachmentBatchFailed}/${attachmentBatchTotal} · ${action.name ? `${action.name} · ` : ""}${action.message}`, "failed", action.completedBytes, action.totalBytes);
      markEvidence("attachment", "fail", "failed");
      showToast(action.message);
      queueMicrotask(startNextAttachment);
      break;
    default:
      break;
  }
}

function scheduleReconnect() {
  clearTimeout(reconnectTimer);
  if (!reconnectAllowed || document.hidden || !navigator.onLine) return;
  const delay = reconnectDelayMs;
  const seconds = Math.max(1, Math.round(delay / 1_000));
  setStatus(`Connection paused · retrying in ${seconds}s…`, "error");
  reconnectDelayMs = Math.min(RECONNECT_MAX_DELAY_MS, Math.round(delay * 1.8));
  reconnectTimer = setTimeout(connect, delay);
}

function handleMessage(event) {
  try {
    const action = typeof event.data === "string"
      ? JSON.parse(joiner.handleControl(event.data))
      : JSON.parse(joiner.handleBinary(new Uint8Array(event.data)));
    flushOutbound();
    applyAction(action);
    if (action.retryable === false) reconnectAllowed = false;
    if (action.retryable && socket?.readyState === WebSocket.OPEN) {
      socket.close();
    }
  } catch (error) {
    fail(error);
  }
}

function connect() {
  clearTimeout(reconnectTimer);
  interruptComposerSubmission();
  stopHeartbeat();
  if (socket) {
    socket.onclose = null;
    socket.onmessage = null;
    socket.onerror = null;
    socket.close();
  }
  sessionReady = false;
  terminalScrollState = null;
  terminalScrollIntent = null;
  currentTerminalLines = [];
  terminalSelectionCapture = null;
  terminalSelectionPointer = null;
  terminalHistoryBefore.style.height = "0px";
  terminalHistoryAfter.style.height = "0px";
  terminalInput.disabled = false;
  updateAttachmentControls();
  resetAttachmentUploads("Upload interrupted; choose the attachment again");
  // A reconnect never discards or replays the local draft.
  submittedInput = false;
  awaitingRoundTrip = false;
  reportedLabInput = false;
  reportedLabOutput = false;
  reportedLabError = false;
  reportedLabAttachment = false;
  setStatus("Connecting to secure relay…");
  try {
    const nextJoiner = new WebJoiner(inviteFromFragment());
    const nextSocket = new WebSocket(nextJoiner.brokerUrl());
    joiner = nextJoiner;
    socket = nextSocket;
    // Decode in WebSocket delivery order. Concurrent Blob.arrayBuffer() reads
    // can reorder sealed frames or finish after this connection is replaced.
    nextSocket.binaryType = "arraybuffer";
    nextSocket.onopen = () => {
      if (socket !== nextSocket || joiner !== nextJoiner) return;
      nextSocket.send(nextJoiner.joinControl());
      startHeartbeat();
      setStatus("WebSocket open · authenticating invite…");
    };
    nextSocket.onmessage = (event) => {
      if (socket === nextSocket && joiner === nextJoiner) handleMessage(event);
    };
    nextSocket.onerror = () => {
      if (socket === nextSocket) setStatus("WebSocket transport error", "error");
    };
    nextSocket.onclose = () => {
      if (socket !== nextSocket) return;
      interruptComposerSubmission();
      stopHeartbeat();
      sessionReady = false;
      terminalInput.disabled = false;
      updateAttachmentControls();
      resetAttachmentUploads("Upload interrupted; choose the attachment again");
      scheduleReconnect();
    };
  } catch (error) {
    fail(error);
  }
}

function clearComposer() {
  terminalInput.value = "";
  checkpointComposer();
}

function resizeComposer() {
  terminalInput.style.height = "44px";
  terminalInput.style.height = `${Math.min(116, Math.max(44, terminalInput.scrollHeight))}px`;
}

function sendTerminalKey(bytes, name = null, controlState = 0) {
  if (!bytes || !sessionReady || !joiner || socket?.readyState !== WebSocket.OPEN) return false;
  if (terminalCommandSession && !terminalCommandConnectionActive()) {
    finishTerminalCommands("连接已变化，请先核对上方终端，再重新进入终端编辑。");
    return false;
  }
  if (name === "escape" && (terminalInput.value || pendingComposerSubmit || draftStore.escapeSent)) {
    showToast("Esc 已拦截：保留本地草稿，并防止连续 Esc 回退会话。");
    return false;
  }
  // Persist the latch before touching the remote terminal. Reloading or
  // storage failure must not turn a second Escape into a history rewind.
  if (name === "escape" && !draftStore.setEscapeSent(true)) {
    showToast("浏览器无法保存防误触状态，终端 Esc 暂不可用。");
    updateAttachmentControls();
    return false;
  }
  try {
    const frame = name && typeof joiner.sendNamedKey === "function"
      ? joiner.sendNamedKey(name, controlState)
      : name === "escape" ? joiner.sendEscape(controlState)
        : joiner.sendKey(Uint8Array.from(bytes));
    socket.send(frame);
    if (terminalCommandSession) scrollTerminalHistoryToLive();
    markInputSent();
    if (name === "enter" && submittedInput) {
      awaitingRoundTrip = true;
      submittedInput = false;
    }
    if (name === "ctrl-c") submittedInput = false;
  } catch (error) {
    showToast(String(error));
    updateAttachmentControls();
    return false;
  }
  updateAttachmentControls();
  return true;
}

function setComposerStatus(message) {
  composerStatus.textContent = message;
  composerStatus.hidden = !message;
  composerActions.hidden = !pendingComposerSubmit
    || !["uncertain", "queued-unpersisted", "needs-enter"].includes(pendingComposerSubmit.state);
}

function completeComposerSubmit(pending) {
  if (pendingComposerSubmit !== pending) return;
  const nextDraft = terminalInput.value === pending.text ? "" : terminalInput.value;
  const submittedReferences = new Set(pending.references.map(ref => ref.reference));
  pendingAttachmentReferences = pendingAttachmentReferences.filter(ref => !submittedReferences.has(ref.reference));
  const persisted = draftStore.finish(pending.recordId, nextDraft, pendingAttachmentReferences);
  if (pending.text) draftStore.setEscapeSent(false);
  renderRecoveryHistory();
  if (!persisted) {
    draftStore.saveDraft(terminalInput.value);
    pending.state = "queued-unpersisted";
    setComposerStatus("已提交，但浏览器无法保存恢复记录。原文暂留；请先核对终端，再选择编辑或写新消息。");
    updateAttachmentControls();
    return;
  }
  terminalInput.value = nextDraft;
  pendingComposerSubmit = null;
  resizeComposer();
  setComposerStatus("");
  updateAttachmentControls();
  scrollTerminalHistoryToLive();
  if (uploadStatus.classList.contains("complete")) setUploadStatus("");
  showToast("已提交，未确认送达；原文可从＋的提交记录恢复。");
}

function deferComposerEnter(pending, uncertain = false) {
  if (pendingComposerSubmit !== pending) return;
  pending.state = uncertain ? "uncertain" : "needs-enter";
  draftStore.update(pending.recordId, pending.state);
  draftStore.saveDraft(terminalInput.value);
  renderRecoveryHistory();
  setComposerStatus(uncertain
    ? "提交结果未确认，原文已保留。请先查看终端，再选择编辑或写新消息，避免重复发送。"
    : "文字已进入发送队列，回车未发送。再次点发送只重试回车，不重复粘贴原文。");
  updateAttachmentControls();
}

function interruptComposerSubmission() {
  if (terminalCommandSession) finishTerminalCommands("连接已变化，终端编辑已暂停。请核对上方终端后重新进入；不会自动重复按键。");
  if (pendingComposerSubmit) deferComposerEnter(pendingComposerSubmit, true);
  else {
    draftStore.saveDraft(terminalInput.value);
    // A queued frame can still be lost after the visible draft was cleared.
    // Mark that uncertainty without replacing or appending to a newer draft.
    const last = draftStore.submissions.at(-1);
    if (last?.status === "submitted") {
      draftStore.update(last.id, "uncertain");
      renderRecoveryHistory();
      showToast("连接发生变化，上次提交未确认；原文保留在＋的提交记录中。");
    }
  }
}

function resolveComposerReview(edit) {
  if (!pendingComposerSubmit || !["uncertain", "queued-unpersisted", "needs-enter"].includes(pendingComposerSubmit.state)) return;
  draftStore.update(pendingComposerSubmit.recordId, "reviewed");
  if (!edit) {
    const reviewed = new Set(pendingComposerSubmit.references.map(ref => ref.reference));
    pendingAttachmentReferences = pendingAttachmentReferences.filter(ref => !reviewed.has(ref.reference));
    draftStore.saveAttachments(pendingAttachmentReferences);
  }
  pendingComposerSubmit = null;
  if (!edit) clearComposer();
  else checkpointComposer();
  setComposerStatus("");
  renderRecoveryHistory();
  updateAttachmentControls();
  if (edit) terminalInput.focus({ preventScroll: true });
  if (edit) showToast("原文已保留。重发前请确认终端中没有残留内容。");
}

function sendComposerEnter(pending) {
  if (socket !== pending.socket || joiner !== pending.joiner || !sessionReady) {
    deferComposerEnter(pending, true);
    return;
  }
  if (!sessionReady || !sendTerminalKey(keyBytes.enter, "enter")) {
    deferComposerEnter(pending);
    return;
  }
  completeComposerSubmit(pending);
}

function submitComposer() {
  if (terminalCommandSession) {
    sendTerminalKey(keyBytes.enter, "enter");
    return;
  }
  if (composing || voiceSession) return;
  if (!sessionReady || !joiner || socket?.readyState !== WebSocket.OPEN) {
    showToast("Wait for the connection. Your draft is kept here.");
    return;
  }
  if (pendingComposerSubmit) {
    if (pendingComposerSubmit.state === "needs-enter") sendComposerEnter(pendingComposerSubmit);
    else showToast('上一条消息仍在提交，请稍候；不会重复发送或拼接原文。');
    return;
  }
  if (attachmentActive || attachmentReading || attachmentQueue.length > 0) {
    showToast("附件仍在上传，原文已保留；上传完成后再发送。");
    return;
  }
  const text = terminalInput.value;
  if (!text && pendingAttachmentReferences.length === 0) return;
  draftStore.saveDraft(text);
  const references = [...pendingAttachmentReferences];
  const { item } = draftStore.add(text, references);
  const pending = { text, references, recordId: item.id, socket, joiner, state: "sending" };
  renderRecoveryHistory();
  // Claim the editor before touching the socket. If the connection closes in
  // the small check→send window, keep this exact text isolated so a later
  // draft cannot silently concatenate with an unconfirmed first message.
  pendingComposerSubmit = pending;
  setComposerStatus("正在提交，原文已保存…");
  updateAttachmentControls();
  let frame;
  try {
    if (text) frame = pending.joiner.sendPaste(text);
  } catch (error) {
    draftStore.update(item.id, "failed");
    pendingComposerSubmit = null;
    setComposerStatus("");
    updateAttachmentControls();
    renderRecoveryHistory();
    showToast(String(error));
    return;
  }
  try {
    if (frame) pending.socket.send(frame);
  } catch (error) {
    deferComposerEnter(pending, true);
    showToast(`消息发送未确认：${String(error)}`);
    return;
  }
  submittedInput = true;
  // Codex/ConPTY can classify an immediate Enter as part of the paste burst.
  // Keep submission separate, and never replay queued text after reconnect.
  setTimeout(() => {
    if (pendingComposerSubmit !== pending || pending.state !== "sending") return;
    if (socket !== pending.socket || joiner !== pending.joiner
        || socket?.readyState !== WebSocket.OPEN || !sessionReady) {
      deferComposerEnter(pending, true);
      return;
    }
    sendComposerEnter(pending);
  }, 200);
}

function sendKey(name) {
  if (voiceSession) return;
  if (terminalCommandSession && name === "enter") {
    sendTerminalKey(keyBytes.enter, "enter");
  } else if (name === "enter") {
    submitComposer();
  } else if (!pendingComposerSubmit) {
    sendTerminalKey(name === "terminal-enter" ? keyBytes.enter : keyBytes[name], name);
  }
}

function specialKeyForEvent(event) {
  // Let the browser read the viewer's clipboard and emit a paste event.
  // Forwarding Ctrl+V asks the remote agent to read the HOST's clipboard.
  if (!event.altKey && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "v") {
    return null;
  }
  if (event.metaKey) return null;
  if (event.ctrlKey && event.key === "/" && !event.altKey && !event.shiftKey) {
    return { bytes: keyBytes["ctrl-/"], name: "ctrl-/", controlState: 8 };
  }
  // The ASCII control mask only works for letters here. '/' would send Ctrl+O.
  if (event.ctrlKey && /^[a-zA-Z]$/.test(event.key)) {
    const name = `ctrl-${event.key.toLowerCase()}`;
    return { bytes: [event.key.toUpperCase().charCodeAt(0) & 0x1f], name,
      controlState: 8 | (event.altKey ? 2 : 0) | (event.shiftKey ? 16 : 0) };
  }
  const names = {
    Escape: "escape",
    Enter: "enter",
    Tab: "tab",
    Backspace: "backspace",
    ArrowUp: "arrow-up",
    ArrowDown: "arrow-down",
    ArrowLeft: "arrow-left",
    ArrowRight: "arrow-right",
    Home: "home", End: "end", Delete: "delete", PageUp: "page-up", PageDown: "page-down",
  };
  const name = names[event.key];
  if (!name) return null;
  const controlState = (event.altKey ? 0x02 : 0)
    | (event.ctrlKey ? 0x08 : 0)
    | (event.shiftKey ? 0x10 : 0);
  return { bytes: keyBytes[name], name, controlState };
}

terminalInput.addEventListener("keydown", (event) => {
  if (event.isComposing || composing || event.keyCode === 229) return;
  if (terminalCommandSession) {
    const special = specialKeyForEvent(event);
    if (special) {
      event.preventDefault();
      if (event.repeat && (special.name === "enter" || special.name === "ctrl-/")) return;
      sendTerminalKey(special.bytes, special.name, special.controlState);
      if (event.key === "Enter") {
        beforeInputHandledByKeydown = "enter";
        setTimeout(() => { beforeInputHandledByKeydown = null; }, 0);
      }
    }
    return;
  }
  if (!terminalInput.value && event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey) {
    const historyAction = {
      PageUp: () => scrollTerminalHistory(historyPageRows()),
      PageDown: () => scrollTerminalHistory(-historyPageRows()),
      End: scrollTerminalHistoryToLive,
    }[event.key];
    if (historyAction?.()) {
      event.preventDefault();
      return;
    }
  }
  if (event.key === "Enter" && event.shiftKey) {
    allowComposerLineBreak = true;
    setTimeout(() => { allowComposerLineBreak = false; }, 0);
    return;
  }
  if (event.key === "Enter") {
    event.preventDefault();
    if (event.repeat) return;
    submitComposer();
    beforeInputHandledByKeydown = "enter";
    setTimeout(() => { beforeInputHandledByKeydown = null; }, 0);
  } else if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    terminalTools.open = false;
    // This is a local editor. Never route its Escape into Codex's rewind
    // shortcut while its separate native composer is empty.
    checkpointComposer();
  }
  // Cursor movement, selection, undo, deletion and clipboard shortcuts belong
  // entirely to the local textarea. No editing bytes are sent to the Host.
});

terminalInput.addEventListener("beforeinput", (event) => {
  if (event.isComposing || composing) return;
  if (terminalCommandSession && ["deleteContentBackward", "deleteContentForward"].includes(event.inputType)) {
    event.preventDefault();
    const name = event.inputType === "deleteContentBackward" ? "backspace" : "delete";
    sendTerminalKey(keyBytes[name], name);
    return;
  }
  if (event.inputType !== "insertLineBreak" && event.inputType !== "insertParagraph") return;
  if (allowComposerLineBreak) {
    allowComposerLineBreak = false;
    return;
  }
  event.preventDefault();
  if (beforeInputHandledByKeydown === "enter") {
    beforeInputHandledByKeydown = null;
    return;
  }
  if (terminalCommandSession) sendTerminalKey(keyBytes.enter, "enter");
  else submitComposer();
});

terminalInput.addEventListener("input", checkpointComposer);
terminalInput.addEventListener("compositionstart", () => { composing = true; });
terminalInput.addEventListener("compositionend", () => {
  composing = false;
  checkpointComposer();
});
terminalCommandStart.addEventListener("click", () => startTerminalCommands());
terminalCommandFinish.addEventListener("click", () => {
  finishTerminalCommands();
  terminalInput.focus({ preventScroll: true });
});
// On a touch screen a focused message box means the keyboard is up, until
// the page grows back with the box still focused (the keyboard was closed by
// the back key or its own button). WeChat on Android shrinks the whole page
// for its keyboard, so `keyboard-open` (visual viewport shorter than the
// page) never fires there; focus and page height do. A browser that never
// resizes for its keyboard keeps 粘贴 while the box is focused.
const touchPointer = window.matchMedia?.("(pointer: coarse)");
let tallestPage = { width: window.innerWidth, height: window.innerHeight };
let keyboardSeenOpen = false;
function syncTouchComposing() {
  if (window.innerWidth !== tallestPage.width) tallestPage = { width: window.innerWidth, height: 0 };
  tallestPage.height = Math.max(tallestPage.height, window.innerHeight);
  const focused = document.activeElement === terminalInput && Boolean(touchPointer?.matches);
  const shrunk = window.innerHeight < tallestPage.height - 120
    || (window.visualViewport?.height ?? window.innerHeight) < window.innerHeight - 120;
  if (!focused) keyboardSeenOpen = false;
  else if (shrunk) keyboardSeenOpen = true;
  document.body.classList.toggle("touch-composing", focused && (shrunk || !keyboardSeenOpen));
}
terminalInput.addEventListener("focus", () => {
  if (voiceSession) stopVoiceInput(true);
  syncTouchComposing();
});
terminalInput.addEventListener("blur", syncTouchComposing);
window.addEventListener("resize", syncTouchComposing);
window.visualViewport?.addEventListener("resize", syncTouchComposing);
voiceButton.addEventListener("click", toggleVoiceInput);
voiceRetryButton.addEventListener("click", retryWebVoice);
updateVoiceControl();

document.querySelectorAll("[data-key]").forEach((button) => {
  button.addEventListener("click", () => sendKey(button.dataset.key));
});
// The terminal edit bar acts on the remote input. Keep the textarea focused
// while its keys are tapped, so a phone keyboard stays open between ← → ⌫
// and typing. "消息草稿" still takes focus as before.
terminalCommandControls.addEventListener("pointerdown", (event) => {
  if (event.target.closest("button:not(#terminal-command-finish)")) event.preventDefault();
});
document.querySelectorAll("[data-terminal-text]").forEach((button) => {
  button.addEventListener("click", () => {
    if (terminalCommandSession) sendTerminalCommandText(button.dataset.terminalText);
  });
});
document.querySelectorAll("[data-compose-review]").forEach(button => {
  button.addEventListener("click", () => resolveComposerReview(button.dataset.composeReview === "edit"));
});
submissionList.addEventListener("click", event => {
  const button = event.target.closest("[data-recovery]");
  if (button) recoverSubmission(button.dataset.submission, button.dataset.recovery);
});
dismissUpload.addEventListener("click", () => {
  if (!attachmentActive && !attachmentReading && attachmentQueue.length === 0) setUploadStatus("");
});
terminalTools.addEventListener("click", (event) => {
  if (event.target.closest("[data-key], [data-attach], [data-history]")) terminalTools.open = false;
});
terminalTools.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && terminalTools.open) {
    event.preventDefault();
    event.stopPropagation();
    terminalTools.open = false;
    terminalTools.querySelector("summary").focus();
  }
});
document.addEventListener("click", (event) => {
  if (!terminalTools.contains(event.target)) terminalTools.open = false;
});
historyOlderButton.addEventListener("click", () => scrollTerminalHistory(historyPageRows()));
historyNewerButton.addEventListener("click", () => scrollTerminalHistory(-historyPageRows()));
historyLiveButton.addEventListener("click", scrollTerminalHistoryToLive);
attachmentButtons.forEach((button) => {
  button.addEventListener("click", () => {
    (button.dataset.attach === "photo" ? photoInput : fileInput).click();
  });
});
fileInput.addEventListener("change", () => {
  enqueueAttachments(fileInput.files, false);
  fileInput.value = "";
});
photoInput.addEventListener("change", () => {
  enqueueAttachments(photoInput.files, true);
  photoInput.value = "";
});
function insertPastedText(plainText) {
  if (terminalInput.readOnly || terminalInput.disabled) return false;
  if (terminalCommandSession) {
    terminalInput.value = plainText;
    sendTerminalCommandText(plainText, true);
    return true;
  }
  const current = terminalInput.value;
  const start = terminalInput.selectionStart ?? current.length;
  const end = terminalInput.selectionEnd ?? start;
  const pasted = plainText.replace(/\r/g, "");
  const next = current.slice(0, start) + pasted + current.slice(end);
  terminalInput.value = next;
  checkpointComposer();
  terminalInput.setSelectionRange(start + pasted.length, start + pasted.length);
  return true;
}

// WeChat on Android with Sogou hides the keyboard under the long-press paste
// bubble, and the page that grows back takes the bubble with it. The 粘贴
// button (shown while the keyboard is open) reads the clipboard directly.
async function pasteFromClipboard() {
  const blocked = "当前提交待核对，原文仍保留。请先恢复编辑再粘贴。";
  if (pendingComposerSubmit) {
    showToast(blocked);
    return;
  }
  let text;
  try {
    text = await navigator.clipboard.readText();
  } catch {
    showToast("浏览器没有允许读取剪贴板，请收起键盘后长按输入框粘贴。");
    return;
  }
  if (!text) {
    showToast("剪贴板里没有文字。");
    return;
  }
  if (pendingComposerSubmit) {
    showToast(blocked);
    return;
  }
  if (insertPastedText(text)) terminalInput.focus({ preventScroll: true });
}

function handleTerminalPaste(event) {
  if (pendingComposerSubmit) {
    event.preventDefault();
    showToast("当前提交待核对，原文仍保留。请先恢复编辑再粘贴。");
    return;
  }
  let files = Array.from(event.clipboardData?.files ?? []);
  if (files.length === 0) {
    files = Array.from(event.clipboardData?.items ?? [])
      .filter((item) => item.kind === "file")
      .map((item) => item.getAsFile())
      .filter(Boolean);
  }
  const hasNonImageFile = files.some((file) => !file.type.toLowerCase().startsWith("image/"));
  const plainText = event.clipboardData?.getData("text/plain") ?? "";
  // Rich clipboard sources can expose complete text plus an incidental image
  // flavor. Preserve the terminal text in that case; image-only clipboard
  // content and explicit non-image files remain attachment uploads.
  if (!hasNonImageFile && plainText.length > 0) {
    event.preventDefault();
    insertPastedText(plainText);
    return;
  }
  if (files.length === 0) return;
  event.preventDefault();
  if (terminalCommandSession) {
    showToast("请先返回消息草稿，再添加附件。");
    return;
  }
  enqueueAttachments(files, files.every((file) => file.type.toLowerCase().startsWith("image/")));
}
terminalInput.addEventListener("paste", handleTerminalPaste);
pasteButton.hidden = !(window.isSecureContext && typeof navigator.clipboard?.readText === "function");
// Keep the textarea focused, so the phone keyboard stays open.
pasteButton.addEventListener("pointerdown", (event) => event.preventDefault());
pasteButton.addEventListener("click", pasteFromClipboard);

// WeChat's own long-press 粘贴 failed with the keyboard up: the bubble took
// the keyboard down with it and vanished as the page grew back, and with
// the keyboard down it came late and far from the box (2026-12-10). In
// WeChat a long press on the message box shows this page's 粘贴 just above
// the finger instead. It moves with the box when the keyboard goes and
// reads the clipboard like the 粘贴 button (ADR-0291).
const LONG_PRESS_PASTE_MS = 350;
const LONG_PRESS_SLOP_PX = 10;
function createLongPressPaste({ input, bubble, row, setTimer, clearTimer }) {
  let press = null;
  let timer = null;
  const stopTimer = () => {
    if (timer !== null) clearTimer(timer);
    timer = null;
  };
  const hide = () => {
    bubble.hidden = true;
  };
  const show = () => {
    if (!press || input.readOnly || input.disabled) return;
    const rowRect = row.getBoundingClientRect();
    const inputRect = input.getBoundingClientRect();
    bubble.hidden = false;
    const width = bubble.offsetWidth || 64;
    const left = Math.max(4, Math.min(press.x - rowRect.left - width / 2, rowRect.width - width - 4));
    bubble.style.left = `${Math.round(left)}px`;
    bubble.style.bottom = `${Math.round(rowRect.bottom - inputRect.top + 6)}px`;
  };
  return {
    hide,
    pointerdown(event) {
      hide();
      stopTimer();
      press = event.pointerType === "touch" ? { x: event.clientX, y: event.clientY } : null;
      if (!press || input.readOnly || input.disabled) return;
      timer = setTimer(() => {
        timer = null;
        show();
      }, LONG_PRESS_PASTE_MS);
    },
    pointermove(event) {
      if (timer === null || !press) return;
      if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > LONG_PRESS_SLOP_PX) {
        stopTimer();
        press = null;
      }
    },
    pointerend() {
      stopTimer();
    },
    // WeChat's long press arrives as contextmenu; its native menu is the
    // one that takes the keyboard down.
    contextmenu(event) {
      if (!press) return;
      event.preventDefault();
      stopTimer();
      if (bubble.hidden) show();
    },
  };
}
if (pasteBubble && /MicroMessenger/i.test(navigator.userAgent)) {
  const longPress = createLongPressPaste({
    input: terminalInput,
    bubble: pasteBubble,
    row: pasteBubble.parentElement,
    setTimer: (fn, ms) => setTimeout(fn, ms),
    clearTimer: (id) => clearTimeout(id),
  });
  terminalInput.addEventListener("pointerdown", longPress.pointerdown);
  terminalInput.addEventListener("pointermove", longPress.pointermove);
  terminalInput.addEventListener("pointerup", longPress.pointerend);
  terminalInput.addEventListener("pointercancel", longPress.pointerend);
  terminalInput.addEventListener("contextmenu", longPress.contextmenu);
  terminalInput.addEventListener("input", longPress.hide);
  terminalInput.addEventListener("blur", longPress.hide);
  document.addEventListener("pointerdown", (event) => {
    if (event.target !== terminalInput && event.target !== pasteBubble) longPress.hide();
  }, true);
  pasteBubble.addEventListener("pointerdown", (event) => event.preventDefault());
  pasteBubble.addEventListener("click", () => {
    longPress.hide();
    pasteFromClipboard();
  });
}
window.addEventListener("dragenter", (event) => {
  if (!Array.from(event.dataTransfer?.types ?? []).includes("Files")) return;
  event.preventDefault();
  dragDepth += 1;
  terminalCard.classList.add("drag-active");
});
window.addEventListener("dragover", (event) => {
  if (!Array.from(event.dataTransfer?.types ?? []).includes("Files")) return;
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
});
window.addEventListener("dragleave", (event) => {
  if (!Array.from(event.dataTransfer?.types ?? []).includes("Files")) return;
  dragDepth = Math.max(0, dragDepth - 1);
  if (dragDepth === 0) terminalCard.classList.remove("drag-active");
});
window.addEventListener("drop", (event) => {
  if (!Array.from(event.dataTransfer?.types ?? []).includes("Files")) return;
  event.preventDefault();
  dragDepth = 0;
  terminalCard.classList.remove("drag-active");
  enqueueAttachments(event.dataTransfer?.files, false);
});
terminalViewport.addEventListener("mousedown", (event) => {
  if (event.button !== 0 || !terminal.contains(event.target)) return;
  const point = terminalSelectionPointAtClient(event.clientX, event.clientY);
  terminalSelectionCapture = {
    anchor: point,
    head: point,
    rows: new Map(),
  };
  terminalSelectionPointer = { x: event.clientX, y: event.clientY };
  cacheTerminalSelectionRows();
});
document.addEventListener("mousemove", (event) => {
  if (!terminalSelectionCapture || (event.buttons & 1) === 0) return;
  terminalSelectionPointer = { x: event.clientX, y: event.clientY };
  updateTerminalSelectionFromPointer();
});
document.addEventListener("mousedown", (event) => {
  if (!terminal.contains(event.target)) {
    terminalSelectionCapture = null;
    terminalSelectionPointer = null;
  }
});
document.addEventListener("mouseup", (event) => {
  if (event.button !== 0) return;
  terminalSelectionPointer = null;
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || !terminalViewport.contains(selection.focusNode)) {
    if (!terminalSelectionText()) terminalSelectionCapture = null;
  }
});
document.addEventListener("selectionchange", () => {
  if (!terminalSelectionCapture) return;
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed
      || (!terminalViewport.contains(selection.anchorNode)
        && !terminalViewport.contains(selection.focusNode))) return;
  const focus = terminalSelectionPointFromNode(selection.focusNode, selection.focusOffset);
  if (focus) {
    terminalSelectionCapture.head = focus;
    cacheTerminalSelectionRows();
  }
});
document.addEventListener("copy", (event) => {
  const copied = terminalSelectionText();
  if (!terminalSelectionCapture || !copied) return;
  const selection = window.getSelection();
  const nativeTerminalSelection = selection && (
    terminalViewport.contains(selection.anchorNode) || terminalViewport.contains(selection.focusNode)
  );
  if (!nativeTerminalSelection && terminalSelectionCapture.anchor.row === terminalSelectionCapture.head.row
      && terminalSelectionCapture.anchor.col === terminalSelectionCapture.head.col) return;
  event.clipboardData?.setData("text/plain", copied);
  event.preventDefault();
});
terminalViewport.addEventListener("scroll", () => {
  handleTerminalViewportScroll();
  updateTerminalSelectionFromPointer();
}, { passive: true });
function focusTerminalInputUnlessSelecting() {
  if (pendingComposerSubmit || voiceSession) return;
  const selection = window.getSelection();
  if (selection && !selection.isCollapsed && (
    terminalViewport.contains(selection.anchorNode)
    || terminalViewport.contains(selection.focusNode)
  )) return;
  terminalInput.focus({ preventScroll: true });
}
terminalViewport.addEventListener("click", focusTerminalInputUnlessSelecting);
reconnectButton.addEventListener("click", () => {
  reconnectDelayMs = RECONNECT_BASE_DELAY_MS;
  reconnectAllowed = true;
  connect();
});
function refreshTerminalLayout() {
  if (typeof joiner?.renderState === "function") renderTerminal();
  else fitTerminal();
}
window.addEventListener("resize", refreshTerminalLayout);
new ResizeObserver(refreshTerminalLayout).observe(terminalViewport);
// The shell follows the visual viewport's size and pan (style.css): the
// browser pans it when the keyboard opens, on long-press and for the paste
// menu, and a pan fires only "scroll", not "resize".
function syncVisualViewport() {
  const viewport = window.visualViewport;
  document.documentElement.style.setProperty("--viewport-height", `${viewport.height}px`);
  document.documentElement.style.setProperty("--viewport-top", `${viewport.offsetTop}px`);
  document.body.classList.toggle("keyboard-open", viewport.height < window.innerHeight - 120);
}
window.visualViewport?.addEventListener("resize", () => {
  syncVisualViewport();
  refreshTerminalLayout();
});
window.visualViewport?.addEventListener("scroll", syncVisualViewport);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    stopVoiceInput(true);
    draftStore.saveDraft(terminalCommandSession?.draft ?? terminalInput.value);
    hiddenAt = Date.now();
    clearTimeout(reconnectTimer);
    stopHeartbeat();
    return;
  }

  const hiddenFor = hiddenAt === null ? 0 : Date.now() - hiddenAt;
  hiddenAt = null;
  if (!reconnectAllowed) return;
  if (hiddenFor >= HEARTBEAT_INTERVAL_MS || socket?.readyState !== WebSocket.OPEN) {
    reconnectDelayMs = RECONNECT_BASE_DELAY_MS;
    connect();
  } else {
    startHeartbeat();
  }
});
window.addEventListener("online", () => {
  if (document.hidden || !reconnectAllowed) return;
  reconnectDelayMs = RECONNECT_BASE_DELAY_MS;
  connect();
});
window.addEventListener("offline", () => {
  interruptComposerSubmission();
  clearTimeout(reconnectTimer);
  stopHeartbeat();
  sessionReady = false;
  terminalInput.disabled = false;
  updateAttachmentControls();
  resetAttachmentUploads("Upload interrupted; choose the attachment again");
  setStatus("Network unavailable · waiting to reconnect", "error");
});
window.addEventListener("pagehide", () => {
  stopVoiceInput(true);
  interruptComposerSubmission();
  draftStore.saveDraft(terminalInput.value);
});

function fail(error) {
  console.error(error);
  if (!reportedLabError) {
    reportedLabError = true;
    reportLabEvent("browser-error");
  }
  setStatus(String(error), "error");
  terminal.textContent = `Unable to open this shared terminal.\n\n${error}`;
  sessionReady = false;
  interruptComposerSubmission();
  terminalInput.disabled = false;
  updateAttachmentControls();
  resetAttachmentUploads("Upload interrupted; choose the attachment again");
}

async function boot() {
  try {
    await restoreDraftStore();
    await init();
    const report = JSON.parse(compatibilityReport());
    if (report.snapshotCases !== 4 || !report.openedNativeFrame || !report.sealedOutboundFrame) {
      throw new Error("The native/WASM compatibility report was incomplete");
    }
    markEvidence("wasm", "pass", "passed");
    connect();
  } catch (error) {
    markEvidence("wasm", "fail", "failed");
    fail(error);
  }
}

boot();
