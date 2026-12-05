#!/usr/bin/env node
// Imports the bilingual release notes (docs/release/notes-vX.Y.Z.md) into
// app/release-notes.json for the /changelog/ pages. docs/ stays private
// (ADR-0262), so the public website builds from the committed JSON; run this
// in the private repository after adding a new notes file:
//
//   npm run import-notes
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const website = dirname(dirname(fileURLToPath(import.meta.url)));
const notesDir = join(website, "..", "docs", "release");
const output = join(website, "app", "release-notes.json");

if (!existsSync(notesDir)) {
  console.error(`import-notes: ${notesDir} not found (it exists only in the private repository)`);
  process.exit(1);
}

const ideograph = /[\u{2e80}-\u{2fff}\u{3040}-\u{9fff}\u{f900}-\u{faff}]/u;
const fullWidthPunctuation = /[\u{3000}-\u{303f}\u{ff00}-\u{ffef}\u{2018}-\u{201d}]/u;

/**
 * Joins a wrapped continuation line. English always takes a space. Chinese
 * takes none between two ideographs or next to full-width punctuation, and
 * keeps the space it uses around Latin words ("SSH 连接").
 */
function joinWrapped(text, next, chinese) {
  const [before, after] = [text.at(-1), next[0]];
  const tight =
    chinese &&
    (fullWidthPunctuation.test(before) ||
      fullWidthPunctuation.test(after) ||
      (ideograph.test(before) && ideograph.test(after)));
  return tight ? text + next : `${text} ${next}`;
}

/** Bullets of one language block; prose paragraphs after the list are skipped. */
function bullets(lines, chinese) {
  const items = [];
  let current = null;
  for (const line of lines) {
    if (line.startsWith("- ")) {
      current = line.slice(2).trim();
      items.push(current);
    } else if (current !== null && /^\s+\S/.test(line)) {
      current = joinWrapped(current, line.trim(), chinese);
      items[items.length - 1] = current;
    } else {
      current = null;
    }
  }
  return items;
}

function compareVersions(a, b) {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number));
  for (let i = 0; i < 3; i += 1) if (x[i] !== y[i]) return y[i] - x[i];
  return 0;
}

function git(args) {
  try {
    return execFileSync("git", args, { cwd: website, encoding: "utf8" }).trim() || null;
  } catch {
    return null;
  }
}

/** The release tag's date; a few early previews have no tag, so fall back to the notes commit. */
function releaseDate(version, name) {
  return (
    git(["for-each-ref", `refs/tags/v${version}`, "--format=%(creatordate:short)"]) ??
    git(["log", "--diff-filter=A", "--format=%cs", "-1", "--", join(notesDir, name)])
  );
}

const releases = readdirSync(notesDir)
  .map((name) => /^notes-v(\d+\.\d+\.\d+)\.md$/.exec(name))
  .filter(Boolean)
  .map(([name, version]) => {
    const text = readFileSync(join(notesDir, name), "utf8").replace(/\r\n/g, "\n");
    const [en, zh] = text.split(/^MuxDock v.*$/m).slice(1).map((block, index) => bullets(block.split("\n"), index === 1));
    if (!en?.length || !zh?.length) {
      throw new Error(`${name}: expected an English and a Chinese bullet list`);
    }
    const date = releaseDate(version, name);
    if (!date) throw new Error(`${name}: no tag v${version} and no commit`);
    return { version, date, en, zh };
  })
  .sort((a, b) => compareVersions(a.version, b.version));

writeFileSync(output, `${JSON.stringify(releases, null, 2)}\n`);
console.log(`import-notes: wrote ${releases.length} releases (latest v${releases[0].version}) to app/release-notes.json`);
