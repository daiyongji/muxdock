import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

// ADR-0292: the browser grid grows to fill the viewport on one axis, and
// height never shrinks it below the width fit.
const source = await readFile(new URL("../web/app.js", import.meta.url), "utf8");
const constants = ["NARROW_SCREEN_QUERY", "NARROW_TERMINAL_MIN_FONT_SIZE", "TERMINAL_MIN_FONT_SIZE",
  "TERMINAL_DEFAULT_FONT_SIZE", "TERMINAL_ADVANCE_EM", "TERMINAL_LINE_HEIGHT_EM"].map(name => {
  const match = source.match(new RegExp(`^const ${name} = [^;]+;`, "m"));
  assert.ok(match, name);
  return match[0];
}).join("\n");
const fitSource = source.match(/^function fitTerminal\([^]*?^}/m);
assert.ok(fitSource, "fitTerminal");

const ADVANCE_EM = 0.62;
const LINE_HEIGHT_EM = 1.48;

function fit({ width, height, cols, rows, narrow = false, padding = { x: 0, y: 0 } }) {
  const terminal = { style: {} };
  const context = vm.createContext({
    window: {
      getComputedStyle: () => ({
        paddingLeft: `${padding.x}px`, paddingRight: `${padding.x}px`,
        paddingTop: `${padding.y}px`, paddingBottom: `${padding.y}px`,
      }),
      matchMedia: () => ({ matches: narrow }),
    },
    terminal,
    terminalViewport: { clientWidth: width, clientHeight: height },
    currentGrid: { cols, rows },
  });
  vm.runInContext(`${constants}\n${fitSource[0]}\nfitTerminal();`, context);
  assert.match(terminal.style.fontSize, /^\d+\.\d\dpx$/);
  return Number.parseFloat(terminal.style.fontSize);
}

const gridWidth = (font, cols) => font * ADVANCE_EM * cols;
const gridHeight = (font, rows) => font * LINE_HEIGHT_EM * rows;

test("a large desktop window fills its height instead of stopping at 13px", () => {
  // The report: a 130 × 37 Claude grid in a ~2500 × 1140 CSS px viewport.
  const font = fit({ width: 2504, height: 1144, cols: 130, rows: 37 });
  assert.ok(font > 20, `font ${font}`);
  assert.ok(gridHeight(font, 37) <= 1144);
  assert.ok(gridHeight(font, 37) > 1144 - gridHeight(0.01, 37), "height is filled to rounding");
  assert.ok(gridWidth(font, 130) <= 2504, "every column stays visible");
});

test("a large window narrower than the grid's shape fills its width", () => {
  const font = fit({ width: 1250, height: 1144, cols: 130, rows: 37 });
  assert.ok(font > 13, `font ${font}`);
  assert.ok(gridWidth(font, 130) <= 1250);
  assert.ok(gridWidth(font, 130) > 1250 - gridWidth(0.01, 130), "width is filled to rounding");
  assert.ok(gridHeight(font, 37) <= 1144);
});

test("rendered padding is left out on both axes", () => {
  const font = fit({ width: 2504, height: 1144, cols: 130, rows: 37, padding: { x: 22, y: 20 } });
  assert.ok(gridHeight(font, 37) <= 1144 - 40);
  assert.ok(gridHeight(font, 37) > 1144 - 40 - gridHeight(0.01, 37));
});

test("a short viewport never shrinks the text below the default size", () => {
  // A tablet with its keyboard open, or a short desktop window.
  assert.equal(fit({ width: 2000, height: 300, cols: 130, rows: 37 }), 13);
});

test("a viewport narrower than the default size keeps the width fit whatever its height", () => {
  const tall = fit({ width: 900, height: 2000, cols: 130, rows: 37 });
  const short = fit({ width: 900, height: 200, cols: 130, rows: 37 });
  assert.equal(tall, Math.floor((900 / 130 / ADVANCE_EM) * 100) / 100);
  assert.equal(short, tall);
});

test("a phone keeps its readable floor and pans, keyboard up or down", () => {
  assert.equal(fit({ width: 390, height: 600, cols: 130, rows: 37, narrow: true }), 11);
  assert.equal(fit({ width: 390, height: 250, cols: 130, rows: 37, narrow: true }), 11);
});
