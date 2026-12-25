// Checks a transfer on disk: every track of the queue is in the destination,
// byte-identical (SHA-256), and in the queue's order the way the order
// method promises (file names, file dates, or both). No partial files left.
// Usage: node e2e/check-dest.mjs <queue.qfo.json> <destination> <numbered-prefix|timestamps|both>

import { readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join } from "node:path";
import { sha256 } from "./lib/library.mjs";

const [queueFile, dest, method] = process.argv.slice(2);
if (!queueFile || !dest || !["numbered-prefix", "timestamps", "both"].includes(method)) {
  console.error("usage: node e2e/check-dest.mjs <queue.qfo.json> <destination> <numbered-prefix|timestamps|both>");
  process.exit(2);
}
const AUDIO = new Set([".mp3", ".flac", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".aiff", ".aif", ".wma"]);
const want = JSON.parse(readFileSync(queueFile, "utf8")).tracks.map((t) => sha256(readFileSync(t.path)));
const all = readdirSync(dest);
const files = all
  .filter((n) => AUDIO.has(extname(n).toLowerCase()))
  .map((n) => ({ name: n, mtime: statSync(join(dest, n)).mtimeMs, hash: sha256(readFileSync(join(dest, n))) }));
const problems = [];
if (files.length !== want.length) problems.push(`${files.length} audio files, expected ${want.length}`);
const byName = [...files].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0)).map((f) => f.hash);
const byTime = [...files].sort((a, b) => a.mtime - b.mtime).map((f) => f.hash);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
if (method !== "timestamps" && !same(byName, want)) problems.push("file names do not sort into the queue order");
if (method !== "numbered-prefix" && !same(byTime, want)) problems.push("file dates do not sort into the queue order");
if (!same([...want].sort(), files.map((f) => f.hash).sort())) problems.push("contents differ from the sources (not byte-identical)");
const parts = all.filter((n) => /\.part$|\.qfo-part|\.tmp$/i.test(n));
if (parts.length) problems.push(`partial files left: ${parts.join(", ")}`);
if (problems.length) {
  console.error(`FAIL ${dest} (${method}): ${problems.join("; ")}`);
  process.exit(1);
}
console.log(`PASS ${dest} (${method}): ${files.length} files byte-identical and in order`);
