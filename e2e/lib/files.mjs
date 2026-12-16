// File handling for the end-to-end runner (CodeQL CI-3).
//
// - Everything the run makes for itself lives in ONE private folder made with
//   mkdtemp (owner-only, unpredictable name), never directly in the system
//   temp folder.
// - New files are created with the exclusive flag ("wx", owner-only mode), so
//   a file planted under the same name is never followed or overwritten; a
//   file the app polls (dialog answers, close requests) is replaced
//   atomically: a fresh exclusive file, then a rename over the old one.
// - Files are read through one open handle (open, then fstat), not "stat the
//   name, then open the name".
// - Data from tauri-driver (screenshots) is checked before it is written: a
//   screenshot must be a real PNG of bounded size, and report files get fixed,
//   checked names inside the report folder.

import { randomUUID } from "node:crypto";
import { closeSync, fstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";

/** Makes the run's private work folder inside `base` (owner-only, unpredictable name). */
export function makeWorkDir(base) {
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, "qfo-e2e-"));
}

/** Creates a new file; fails if anything (a file, a link) already has that name. */
export function createFile(path, data) {
  writeFileSync(path, data, { flag: "wx", mode: 0o600 });
}

/** Replaces `path` atomically with a freshly created, exclusive file. */
export function replaceFile(path, data) {
  const fresh = `${path}.${randomUUID()}.new`;
  createFile(fresh, data);
  try {
    renameSync(fresh, path);
  } catch (e) {
    rmSync(fresh, { force: true });
    throw e;
  }
}

/** Reads a regular file through one handle: { bytes, mtimeMs }. Throws for anything else. */
export function readRegularFile(path) {
  const fd = openSync(path, "r");
  try {
    const st = fstatSync(fd);
    if (!st.isFile()) throw new Error(`${basename(path)} is not a regular file`);
    return { bytes: readFileSync(fd), mtimeMs: st.mtimeMs };
  } finally {
    closeSync(fd);
  }
}

/** Every regular file under `dir`, recursively, without following links. */
export function filesUnder(dir) {
  const out = [];
  const walk = (d) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.isFile()) out.push(p);
    }
  };
  walk(dir);
  return out;
}

const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
/** Largest screenshot accepted from the driver. */
export const MAX_SCREENSHOT_BYTES = 32 * 1024 * 1024;

/** Decodes a WebDriver screenshot (base64 PNG); throws unless it is a PNG of sane size. */
export function pngFromBase64(text) {
  if (typeof text !== "string" || text.length === 0 || text.length > Math.ceil((MAX_SCREENSHOT_BYTES * 4) / 3) + 4) {
    throw new Error("screenshot: not a base64 string of acceptable size");
  }
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(text)) throw new Error("screenshot: not base64");
  const bytes = Buffer.from(text, "base64");
  if (bytes.length < PNG_MAGIC.length + 25 || !bytes.subarray(0, PNG_MAGIC.length).equals(PNG_MAGIC)) {
    throw new Error("screenshot: not a PNG");
  }
  if (bytes.length > MAX_SCREENSHOT_BYTES) throw new Error("screenshot: too large");
  return bytes;
}

/** A report file name: letters, digits, '.', '_', '-'; no folders, no "..". */
export function reportName(name) {
  if (typeof name !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,119}$/.test(name) || name.includes("..")) {
    throw new Error(`bad report file name ${JSON.stringify(name)}`);
  }
  return name;
}

/** Writes (replaces) the report file `name` inside the report folder `dir`. */
export function writeReportFile(dir, name, data) {
  replaceFile(join(dir, reportName(name)), data);
}
