// Makes the messy test library (see lib/library.mjs) and writes its
// manifest (relative path and SHA-256 of every file) beside it.
// Usage: node e2e/make-library.mjs <folder> [--seed N] [--extra N]

import { writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { makeLibrary } from "./lib/library.mjs";

const args = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = args.indexOf(name);
  return i >= 0 ? Number(args[i + 1]) : dflt;
};
const dir = args.find((a, i) => !a.startsWith("--") && !(i > 0 && args[i - 1].startsWith("--")));
if (!dir) {
  console.error("usage: node e2e/make-library.mjs <folder> [--seed N] [--extra N]");
  process.exit(2);
}
const root = resolve(dir);
const seed = opt("--seed", Number(process.env.QFO_SEED ?? 20261216));
const lib = makeLibrary(root, { seed, extra: opt("--extra", 0) });
writeFileSync(join(root, "..", "library-manifest.json"), JSON.stringify({ seed, ...lib }, null, 1));
console.log(`made ${lib.files.length} files (${lib.audio} audio) in ${root} (seed ${seed})`);
