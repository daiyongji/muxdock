import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const appPath = new URL("../web/app.js", import.meta.url);
const source = await readFile(appPath, "utf8");
const constants = source.match(/^const ATTACHMENT_(?:MAX_BYTES|QUEUE_MAX_BYTES|QUEUE_MAX_FILES) = .*;$/gm);
assert.equal(constants?.length, 3);
const handlers = ["queuedAttachmentBytes", "enqueueAttachments"].map((name) => {
  const match = source.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"));
  assert.ok(match, `missing production handler: ${name}`);
  return match[0];
});

function queueHarness() {
  const errors = [];
  const context = vm.createContext({
    sessionReady: true, pendingComposerSubmit: null, terminalCommandSession: null, attachmentQueue: [], attachmentActive: false,
    attachmentBatchTotal: 0, attachmentBatchDone: 0,
    attachmentBatchFailed: 0, attachmentBatchFailedNames: [],
    showToast: (message) => errors.push(message),
    setUploadStatus() {}, startNextAttachment() {},
  });
  vm.runInContext([...constants, ...handlers].join("\n"), context);
  return { context, errors };
}

function file(name, size) {
  return { name, size, type: "video/mp4", arrayBuffer() { throw new Error("queue must not read files"); } };
}

test("both reported videos fit in one queue in drop order", () => {
  const { context, errors } = queueHarness();
  const files = [file("01.mp4", 28_461 * 1024), file("02.mp4", 34_638 * 1024)];
  context.enqueueAttachments(files);
  assert.deepEqual(Array.from(context.attachmentQueue, (item) => item.file), files);
  assert.deepEqual(errors, []);
});

test("a file over 100 MiB is named in the error and later files still queue", () => {
  const { context, errors } = queueHarness();
  context.enqueueAttachments([file("oversized.mp4", 100 * 1024 * 1024 + 1), file("02.mp4", 34_638 * 1024)]);
  assert.deepEqual(Array.from(context.attachmentQueue, (item) => item.file.name), ["02.mp4"]);
  assert.deepEqual(errors, ["oversized.mp4 exceeds the 100 MiB limit"]);
});

test("two 100 MiB files fill the queue exactly, including the active file", () => {
  const { context, errors } = queueHarness();
  context.enqueueAttachments([file("first.mp4", 100 * 1024 * 1024)]);
  context.attachmentActive = true;
  context.enqueueAttachments([file("second.mp4", 100 * 1024 * 1024), file("overflow.mp4", 1)]);
  assert.equal(context.attachmentQueue.length, 2);
  assert.deepEqual(errors, ["Pending attachments exceed the 200 MiB queue limit"]);
});
