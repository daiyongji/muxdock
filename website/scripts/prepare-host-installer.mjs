import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const website = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const source = path.resolve(website, "../packaging/linux-host/bootstrap.sh");
const script = readFileSync(source, "utf8").replace(/\r\n/g, "\n");
if (!/^#!(?:\/usr\/bin\/env bash|\/bin\/sh)\n/.test(script)) {
  throw new Error("Linux Host bootstrap must be the self-contained shell entry point");
}
mkdirSync(path.join(website, "public"), { recursive: true });
writeFileSync(path.join(website, "public/install-host.sh"), script);
