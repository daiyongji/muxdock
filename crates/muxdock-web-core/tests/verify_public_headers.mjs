// Read-only deployment gate: packaged policy must match the actual HTTPS response.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

assert.notEqual(process.env.NODE_TLS_REJECT_UNAUTHORIZED, "0", "Enable TLS verification before checking production headers");
const origin = new URL(process.argv[2] || "https://share.muxdock.com/");
assert.equal(origin.protocol, "https:");
assert.equal(origin.username + origin.password + origin.search + origin.hash, "", "Use the public origin without credentials or invite data");
const contract = await readFile(new URL("../web/security-headers.conf", import.meta.url), "utf8");
const expected = contract.split(/\r?\n/).filter(line => line && !line.startsWith("#"))
  .map(line => {
    const colon = line.indexOf(":");
    assert(colon > 0, "Invalid header contract line");
    return [line.slice(0, colon), line.slice(colon + 1).trim()];
  });

for (const asset of ["/", "/app.js", "/style.css", "/pkg/muxdock_web_core_bg.wasm"]) {
  const response = await fetch(new URL(asset, origin), {
    method: "HEAD", redirect: "error", signal: AbortSignal.timeout(15_000),
  });
  assert.equal(response.status, 200, asset);
  for (const [name, value] of expected) {
    assert.equal(response.headers.get(name), value, `${asset}: ${name} differs from the packaged contract`);
  }
  if (asset.endsWith(".wasm")) assert.match(response.headers.get("content-type") || "", /^application\/wasm(?:;|$)/);
  console.log("PUBLIC_HEADERS_OK", asset);
}
const hidden = await fetch(new URL("/security-headers.conf", origin), { method: "HEAD", signal: AbortSignal.timeout(15_000) });
assert.equal(hidden.status, 404, "Deployment input must not be served publicly");
console.log("PUBLIC_HEADER_CONTRACT_VERIFIED");
