import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const appPath = process.env.MUXDOCK_TEST_WEB_APP
  ?? new URL("../web/app.js", import.meta.url);
const source = await readFile(appPath, "utf8");

// The Host emits one HostOutput frame per PTY read and the browser must not
// pay a full grid render per frame. These tests drive the production render
// scheduling and row renderer against a minimal DOM double.
function productionFunctions(required, optional = []) {
  const pick = (name, mustExist) => {
    const match = source.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"));
    if (mustExist) assert.ok(match, `missing production handler: ${name}`);
    return match ? match[0] : "";
  };
  return [
    ...required.map((name) => pick(name, true)),
    ...optional.map((name) => pick(name, false)),
  ].join("\n");
}

const terminalConstants = source.match(/^const TERMINAL_CELL_COLUMN[^]*?^\]\);/m);
assert.ok(terminalConstants, "missing TERMINAL_* constants");

function fakeElement(tag) {
  let text = "";
  const el = {
    tagName: tag,
    className: "",
    dataset: {},
    attributes: {},
    style: { setProperty(name, value) { this[name] = value; } },
    classList: {
      add(...names) { el.className = [el.className, ...names].filter(Boolean).join(" "); },
    },
    children: [],
    get childElementCount() { return el.children.length; },
    get textContent() { return text; },
    set textContent(value) { text = String(value); el.children = []; },
    setAttribute(name, value) { el.attributes[name] = String(value); },
    removeAttribute(name) { delete el.attributes[name]; },
    append(...nodes) {
      for (const node of nodes) {
        if (node.isFragment) el.children.push(...node.children);
        else el.children.push(node);
      }
    },
    replaceChildren(...nodes) { el.children = []; text = ""; el.append(...nodes); },
    replaceChild(next, previous) {
      const index = el.children.indexOf(previous);
      if (index < 0) throw new Error("replaceChild: node is not a child");
      el.children[index] = next;
      return previous;
    },
  };
  return el;
}

function fakeDocument() {
  return {
    body: { dataset: {} },
    createElement: (tag) => fakeElement(tag),
    createDocumentFragment: () => Object.assign(fakeElement("#fragment"), { isFragment: true }),
  };
}

function animationFrames() {
  let sequence = 0;
  let pending = [];
  const requested = [];
  const cancelled = [];
  return {
    requested,
    cancelled,
    requestAnimationFrame(callback) {
      sequence += 1;
      pending.push({ id: sequence, callback });
      requested.push(sequence);
      return sequence;
    },
    cancelAnimationFrame(id) {
      cancelled.push(id);
      pending = pending.filter((frame) => frame.id !== id);
    },
    fire() {
      const due = pending.splice(0);
      for (const frame of due) frame.callback(16);
    },
  };
}

function rowText(row) {
  return row.children.map((cell) => cell.textContent).join("");
}

function cellState(lines, cols = 80) {
  return {
    cols,
    rows: lines.length,
    lines,
    cellRows: lines.map((line) => Array.from(line, (ch, column) => [column, 1, ch, 0, -1, -1])),
  };
}

function renderHarness() {
  const document = fakeDocument();
  const terminal = document.createElement("pre");
  const context = vm.createContext({ document, terminal, renderedRowKeys: [] });
  vm.runInContext(
    terminalConstants[0] + "\n" + productionFunctions(
      ["rgbHex", "terminalPaletteColor", "terminalColor", "renderTerminalCells"],
      ["buildTerminalRow"],
    ),
    context,
    { filename: String(appPath) },
  );
  return { context, terminal };
}

function schedulingHarness(overrides = {}, production = ["scheduleRender"]) {
  const frames = animationFrames();
  const document = fakeDocument();
  const context = vm.createContext({
    document,
    requestAnimationFrame: frames.requestAnimationFrame,
    cancelAnimationFrame: frames.cancelAnimationFrame,
    renderFrame: 0,
    markEvidence() {},
    setStatus() {},
    reportLabEvent() {},
    reportedLabOutput: false,
    awaitingRoundTrip: false,
    cacheTerminalSelectionRows() {},
    ...overrides,
  });
  vm.runInContext(
    productionFunctions(["applyAction"], production),
    context,
    { filename: String(appPath) },
  );
  return { context, frames };
}

test("host output frames coalesce into one terminal render per animation frame", () => {
  let renders = 0;
  const h = schedulingHarness({ renderTerminal() { renders += 1; } });
  for (let frame = 0; frame < 50; frame += 1) {
    h.context.applyAction({ kind: "render", message: "Authenticated host output applied" });
  }
  assert.equal(renders, 0, "no render may run synchronously inside the message handler");
  assert.equal(h.frames.requested.length, 1, "a burst requests a single animation frame");
  h.frames.fire();
  assert.equal(renders, 1);

  h.context.applyAction({ kind: "session" });
  h.frames.fire();
  assert.equal(renders, 2, "later output schedules a fresh frame");
});

test("an immediate render drops the pending scheduled frame", () => {
  let cellRenders = 0;
  const h = schedulingHarness({
    joiner: { renderState: () => JSON.stringify({ cols: 80, rows: 24, lines: [], cellRows: [] }) },
    sessionTitle: {},
    sessionMeta: {},
    terminalSize: {},
    currentGrid: { cols: 80, rows: 24, scrollBack: 0, scrollbackRows: 0 },
    renderAgentTelemetry() {},
    renderTerminalCells() { cellRenders += 1; },
    updateHistoryControls() {},
    fitTerminal() {},
    prepareTerminalScrollState: state => state, syncTerminalScrollbar() {},
  }, ["scheduleRender", "renderTerminal"]);
  h.context.applyAction({ kind: "render" });
  assert.equal(cellRenders, 0);
  // History scrolling renders synchronously; the queued host-output frame
  // would only repeat the same latest state.
  h.context.renderTerminal();
  assert.equal(cellRenders, 1);
  assert.deepEqual(h.frames.cancelled, h.frames.requested);
  h.frames.fire();
  assert.equal(cellRenders, 1, "the cancelled frame must not render again");
});

test("unchanged rows keep their DOM nodes when only the tail row changes", () => {
  const { context, terminal } = renderHarness();
  context.renderTerminalCells(cellState(["first line", "second line", "$ "]));
  const [first, second, tail] = terminal.children;
  assert.deepEqual(terminal.children.map(rowText), ["first line", "second line", "$ "]);

  context.renderTerminalCells(cellState(["first line", "second line", "$ ls -la"]));
  assert.equal(terminal.children[0], first, "row 0 was not rebuilt");
  assert.equal(terminal.children[1], second, "row 1 was not rebuilt");
  assert.notEqual(terminal.children[2], tail, "the changed row is rebuilt");
  assert.deepEqual(terminal.children.map(rowText), ["first line", "second line", "$ ls -la"]);
  assert.equal(terminal.attributes["aria-label"], "first line\nsecond line\n$ ls -la");
});

test("selection copy joins cached rows across a scroll window", () => {
  const match = source.match(/^function terminalSelectionText\([^]*?^}/m);
  assert.ok(match, "missing terminalSelectionText");
  const context = vm.createContext({});
  vm.runInContext(match[0], context);
  const capture = {
    anchor: { row: 12, col: 2 },
    head: { row: 15, col: 4 },
    rows: new Map([
      [12, "012345"], [13, "older row"], [14, "next row"], [15, "final row"],
    ]),
  };
  assert.equal(
    context.terminalSelectionText(capture),
    "2345\nolder row\nnext row\nfina",
  );
  assert.equal(
    context.terminalSelectionText({ ...capture, anchor: capture.head, head: capture.anchor }),
    "2345\nolder row\nnext row\nfina",
    "reverse drags copy the same logical range",
  );
});

test("a canonical grid size change rebuilds every row", () => {
  const { context, terminal } = renderHarness();
  context.renderTerminalCells(cellState(["a", "b"], 80));
  const before = [...terminal.children];
  context.renderTerminalCells(cellState(["a", "b"], 100));
  assert.equal(terminal.children.length, 2);
  assert.ok(terminal.children.every((row, index) => row !== before[index]));
  assert.ok(terminal.children.every((row) => row.style.width === "100ch"));

  context.renderTerminalCells(cellState(["a", "b", "c"], 100));
  assert.deepEqual(terminal.children.map(rowText), ["a", "b", "c"]);
});

test("cell rendering recovers after the plain-text fallback replaced the grid", () => {
  const { context, terminal } = renderHarness();
  context.renderTerminalCells(cellState(["one", "two"]));
  context.renderTerminalCells({ cols: 80, rows: 2, lines: ["one", "two"], cellRows: null });
  assert.equal(terminal.dataset.renderMode, "text");
  assert.equal(terminal.children.length, 0);

  context.renderTerminalCells(cellState(["one", "two"]));
  assert.equal(terminal.dataset.renderMode, "cells");
  assert.deepEqual(terminal.children.map(rowText), ["one", "two"]);
});
