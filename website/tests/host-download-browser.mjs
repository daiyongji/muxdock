import assert from "node:assert/strict";
import { createServer } from "node:http";
import { readFile, stat, mkdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = fileURLToPath(new URL("../out/", import.meta.url));
const images = fileURLToPath(new URL("../../target/host-publish/screenshots/", import.meta.url));
const mime = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".ttf": "font/ttf" };
const server = createServer(async (request, response) => {
  try {
    const relative = decodeURIComponent(new URL(request.url, "http://localhost").pathname).replace(/^\/+/, "");
    if (relative.split("/").includes("..")) throw new Error("invalid path");
    let file = path.join(root, relative);
    if ((await stat(file)).isDirectory()) file = path.join(file, "index.html");
    response.writeHead(200, { "Content-Type": mime[path.extname(file)] || "application/octet-stream" });
    response.end(await readFile(file));
  } catch { response.writeHead(404); response.end(); }
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
let browser;
try {
  browser = await chromium.launch({ headless: true, executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE });
  await mkdir(images, { recursive: true });
  for (const [locale, route] of [["zh", "zh/download"], ["en", "download"]]) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    // Exercise the actual copy handler without changing the user's OS clipboard.
    await page.addInitScript(() => Object.defineProperty(navigator, "clipboard", { value: { writeText: async value => { window.fixtureCopied = value; } } }));
    await page.goto(`http://127.0.0.1:${server.address().port}/${route}/#linux-host`);
    const section = page.locator("#linux-host");
    await section.getByRole("button").click();
    assert.equal(await page.evaluate(() => window.fixtureCopied), "curl -fsSL https://www.muxdock.com/install-host.sh | bash");
    await section.locator("summary").click();
    await section.screenshot({ path: path.join(images, `${locale}-desktop.png`) });
    await page.setViewportSize({ width: 390, height: 844 });
    await section.screenshot({ path: path.join(images, `${locale}-mobile.png`) });
    const box = await section.boundingBox();
    assert.ok(box.x >= 0 && box.x + box.width <= 391, "Host instructions must fit mobile width");
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log("PASS: English/Chinese Host install instructions, copy handler and desktop/mobile rendering.");
} finally {
  await browser?.close();
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
}
