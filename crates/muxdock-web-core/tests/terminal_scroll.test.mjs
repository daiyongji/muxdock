import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("../web/app.js", import.meta.url), "utf8");
const functions = ["terminalLineHeight", "prepareTerminalScrollState", "syncTerminalScrollbar",
  "handleTerminalViewportScroll", "scrollTerminalHistory", "scrollTerminalHistoryToLive"].map(name => {
  const match = source.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"));
  assert.ok(match, name);
  return match[0];
}).join("\n");

function harness() {
  const state = { cols: 80, rows: 40, scrollBack: 0, scrollbackRows: 1000, evictedRows: 0 };
  const before = { style: { height: "0px" } }, after = { style: { height: "0px" } };
  let scrollTop = 0;
  const viewport = {
    clientHeight: 400,
    get scrollHeight() { return Number.parseFloat(before.style.height) + state.rows * 20 + Number.parseFloat(after.style.height); },
    get scrollTop() { return scrollTop; },
    set scrollTop(value) { scrollTop = Math.max(0, Math.min(this.scrollHeight - this.clientHeight, value)); },
  };
  const context = vm.createContext({
    window: { getComputedStyle: () => ({ lineHeight: "20px" }) }, terminal: {}, terminalViewport: viewport,
    terminalHistoryBefore: before, terminalHistoryAfter: after,
    currentGrid: { ...state }, terminalScrollState: null, terminalScrollIntent: null, terminalCommandSession: null,
    joiner: {
      renderState: () => JSON.stringify(state),
      scrollHistory(delta) {
        const previous = state.scrollBack;
        state.scrollBack = Math.max(0, Math.min(state.scrollbackRows, previous + delta));
        return previous !== state.scrollBack;
      },
      scrollHistoryToLive() { const changed = state.scrollBack !== 0; state.scrollBack = 0; return changed; },
    },
    updateHistoryControls() {},
    renderTerminal() { context.currentGrid = context.prepareTerminalScrollState({ ...state }); context.syncTerminalScrollbar(context.currentGrid); },
  });
  vm.runInContext(functions, context);
  context.renderTerminal();
  const drag = value => { viewport.scrollTop = value; context.handleTerminalViewportScroll(); };
  return { context, state, viewport, drag };
}

test("the scrollbar spans all history and dragging to its bottom reaches the actual live tail", () => {
  const h = harness();
  assert.equal(h.viewport.scrollHeight, 1040 * 20);
  h.drag(500 * 20);
  assert.equal(h.state.scrollBack, 500);
  assert.equal(h.viewport.scrollTop, 10000);
  h.drag(h.viewport.scrollHeight);
  assert.equal(h.state.scrollBack, 0);
  const bottom = h.viewport.scrollTop;
  h.drag(bottom + 200);
  assert.equal(h.viewport.scrollTop, bottom, "wheel movement cannot expose more history below scrollbar bottom");
  assert.equal(h.state.scrollBack, 0);
});

test("scrollbar, wheel-position changes, page keys and Live share one position", () => {
  const h = harness();
  h.drag(0); assert.equal(h.state.scrollBack, 1000);
  h.drag(40 * 20); assert.equal(h.state.scrollBack, 960);
  h.context.scrollTerminalHistory(-20); assert.equal(h.state.scrollBack, 940);
  assert.equal(h.viewport.scrollTop, 60 * 20);
  h.context.scrollTerminalHistoryToLive(); assert.equal(h.state.scrollBack, 0);
  assert.equal(h.viewport.scrollTop + h.viewport.clientHeight, h.viewport.scrollHeight);
});

test("new output and capacity eviction preserve the scrolled content while live viewers follow the tail", () => {
  const h = harness(); h.drag(500 * 20 + 5);
  h.state.scrollbackRows += 20; h.state.scrollBack += 20;
  h.context.renderTerminal(); assert.equal(h.viewport.scrollTop, 10005);
  h.state.evictedRows += 10; h.state.scrollBack += 10;
  h.context.renderTerminal(); assert.equal(h.viewport.scrollTop, 9805);
  h.context.scrollTerminalHistoryToLive();
  h.state.scrollbackRows += 30; h.context.renderTerminal();
  assert.equal(h.state.scrollBack, 0);
  assert.equal(h.viewport.scrollTop + h.viewport.clientHeight, h.viewport.scrollHeight);
});

test("reading earlier rows inside the live grid stays pinned when output first enters history", () => {
  const h = harness(); h.drag(1000 * 20 + 40);
  assert.equal(h.state.scrollBack, 0);
  h.state.scrollbackRows += 20; h.context.renderTerminal();
  assert.equal(h.viewport.scrollTop, 20040);
  assert.equal(h.state.scrollBack, 18);
});

test("sparse native commands follow content while explicit bottom still spans the full canonical grid", () => {
  const h = harness();
  h.state.lines = Array.from({ length: 40 }, (_, index) => index === 6 ? "/resume" : index === 10 ? "Ready" : "");
  h.context.terminalCommandSession = {};
  h.context.terminalScrollIntent = { followTail: true };
  h.context.renderTerminal();
  const menuTop = (h.state.scrollbackRows + 6) * 20;
  assert(menuTop >= h.viewport.scrollTop && menuTop < h.viewport.scrollTop + h.viewport.clientHeight);
  assert.equal(h.state.scrollBack, 0);
  assert.equal(h.context.terminalScrollState.followTail, true);
  h.drag(h.viewport.scrollHeight);
  assert.equal(h.viewport.scrollTop + h.viewport.clientHeight, h.viewport.scrollHeight,
    "explicit scrollbar drag still reaches the physical end of the complete canonical grid");
});
