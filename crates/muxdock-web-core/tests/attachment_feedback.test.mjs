import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const appPath = process.env.MUXDOCK_TEST_WEB_APP ?? new URL("../web/app.js", import.meta.url);
const source = await readFile(appPath, "utf8");
function functions(names) {
  return names.map(name => {
    const match = source.match(new RegExp("^function " + name + "\\([^]*?^}", "m"))
      ?? source.match(new RegExp("^async function " + name + "\\([^]*?^}", "m"));
    assert.ok(match, name);
    return match[0];
  }).join("\n");
}
function feedbackHarness() {
  const classes = new Set(), timers = [], history = [], microtasks = [];
  const context = vm.createContext({
    document: { body: { dataset: {} } },
    uploadStatus: { hidden: true, classList: {
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
      contains: name => classes.has(name),
    } },
    uploadLabel: { textContent: "" }, uploadProgress: {}, dismissUpload: {},
    uploadStatusTimer: null, uploadStatusGeneration: 0,
    clearTimeout() {}, setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
    updateAttachmentControls() {}, renderRecoveryHistory() {}, markEvidence() {}, showToast() {},
    reportLabEvent() {}, reportedLabAttachment: false,
    attachmentQueue: [{ file: { name: "previous.png" } }], attachmentActive: true,
    attachmentReading: false, attachmentGeneration: 0, attachmentActiveSize: 100,
    attachmentBatchDone: 0, attachmentBatchTotal: 1, attachmentBatchFailed: 0,
    attachmentBatchFailedNames: [], pendingAttachmentReferences: [],
    draftStore: { saveAttachments() {}, upload(name, detail, status) { history.push({ name, detail, status }); } },
    queueMicrotask: fn => microtasks.push(fn), startNextAttachment() {},
    sessionReady: true, WebSocket: { OPEN: 1 }, socket: { readyState: 1 },
    Uint8Array, flushOutbound() {},
  });
  vm.runInContext(functions(["setUploadStatus", "applyAction"]), context);
  return { context, timers, history, microtasks };
}
test("finished upload hides its progress immediately and retires its old path while retaining history", () => {
  const h = feedbackHarness();
  h.context.applyAction({ kind: "attachment_complete", name: "previous.png",
    reference: ".muxdock/upload/previous-unique.png", totalBytes: 100 });
  assert.equal(h.context.uploadStatus.hidden, false);
  assert.equal(h.context.uploadProgress.hidden, true);
  assert.equal(h.context.uploadLabel.textContent.includes("previous"), false);
  assert.equal(h.history[0].detail, ".muxdock/upload/previous-unique.png");
  h.timers.at(-1).fn();
  assert.equal(h.context.uploadStatus.hidden, true);
  assert.equal(h.context.pendingAttachmentReferences.length, 1, "hiding feedback must not drop the staged attachment");
});
test("an old completion timer cannot hide a new upload or a later failure", () => {
  const h = feedbackHarness();
  h.context.attachmentActive = false;
  h.context.attachmentQueue = [];
  h.context.setUploadStatus("old success", "complete", 100, 100);
  const oldTimer = h.timers.at(-1);
  h.context.attachmentActive = true;
  h.context.setUploadStatus("new file", "uploading", 30, 100);
  oldTimer.fn();
  assert.equal(h.context.uploadStatus.hidden, false);
  assert.equal(h.context.uploadProgress.value, 30);
  h.context.setUploadStatus("new file failed", "failed", 30, 100);
  oldTimer.fn();
  assert.equal(h.context.uploadStatus.hidden, false);
  assert.equal(h.context.uploadLabel.textContent, "new file failed");
});
test("a failed file remains named in the batch result and recovery history after a later success", () => {
  const h = feedbackHarness();
  h.context.attachmentQueue.push({ file: { name: "second.png" } });
  h.context.attachmentBatchTotal = 2;
  h.context.applyAction({ kind: "attachment_failed", name: "previous.png",
    message: "permission denied", completedBytes: 50, totalBytes: 100 });
  h.context.applyAction({ kind: "attachment_complete", name: "second.png",
    reference: ".muxdock/upload/second.png", totalBytes: 100 });
  for (const timer of h.timers) timer.fn();
  assert.equal(h.context.uploadStatus.hidden, false);
  assert.match(h.context.uploadLabel.textContent, /previous\.png/);
  assert.deepEqual(h.history.map(item => item.status), ["failed", "complete"]);
});
test("an unreadable file is failed once and removed from the head instead of retrying forever", async () => {
  const h = feedbackHarness();
  let reads = 0;
  h.context.attachmentActive = false;
  h.context.attachmentQueue = [{
    file: { name: "broken.png", size: 10, arrayBuffer: async () => { reads += 1; throw new Error("read failed"); } },
    isImage: true,
  }];
  h.context.joiner = {};
  vm.runInContext(functions(["startNextAttachment"]), h.context);
  await h.context.startNextAttachment();
  assert.equal(reads, 1);
  assert.equal(h.context.attachmentQueue.length, 0);
  await h.microtasks[0]();
  assert.equal(reads, 1);
  assert.equal(h.history[0].name, "broken.png");
  assert.equal(h.context.attachmentBatchFailed, 1);
});
