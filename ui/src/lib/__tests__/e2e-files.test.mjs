// The end-to-end runner's file handling (e2e/lib/files.mjs, CodeQL CI-3), tested with vitest.
// Plain JavaScript: it needs Node's fs, which the UI's type check does not know.
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, relative } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  MAX_SCREENSHOT_BYTES,
  createFile,
  filesUnder,
  makeWorkDir,
  pngFromBase64,
  readRegularFile,
  replaceFile,
  reportName,
  writeReportFile,
} from "../../../../e2e/lib/files.mjs";

describe("e2e file handling (CI-3 CodeQL)", () => {
  const base = mkdtempSync(join(tmpdir(), "qfo-files-test-"));
  afterAll(() => rmSync(base, { recursive: true, force: true }));

  it("makes a fresh private work folder each time", () => {
    const a = makeWorkDir(base);
    const b = makeWorkDir(base);
    expect(a).not.toBe(b);
    expect(basename(a).startsWith("qfo-e2e-")).toBe(true);
    if (process.platform !== "win32") expect(statSync(a).mode & 0o077).toBe(0);
  });

  it("never writes through a name that already exists", () => {
    const dir = makeWorkDir(base);
    const p = join(dir, "planted.txt");
    writeFileSync(p, "someone else's");
    expect(() => createFile(p, "ours")).toThrow();
    expect(readFileSync(p, "utf8")).toBe("someone else's");
  });

  it("replaces a polled file atomically and leaves no temporary file", () => {
    const dir = makeWorkDir(base);
    const p = join(dir, "pick.txt");
    replaceFile(p, "one\n");
    replaceFile(p, "two\n");
    expect(readFileSync(p, "utf8")).toBe("two\n");
    expect(readdirSync(dir)).toEqual(["pick.txt"]);
  });

  it("reads regular files through one handle and walks without following links", () => {
    const dir = makeWorkDir(base);
    mkdirSync(join(dir, "a", "b"), { recursive: true });
    createFile(join(dir, "a", "b", "x.mp3"), "x");
    createFile(join(dir, "y.mp3"), "yy");
    expect(readRegularFile(join(dir, "y.mp3")).bytes.toString()).toBe("yy");
    expect(() => readRegularFile(join(dir, "a"))).toThrow(/not a regular file/);
    if (process.platform !== "win32") symlinkSync(join(dir, "a"), join(dir, "loop"));
    const found = filesUnder(dir).map((p) => relative(dir, p).split("\\").join("/")).sort();
    expect(found).toEqual(["a/b/x.mp3", "y.mp3"]);
  });

  it("accepts only real PNG screenshots of bounded size", () => {
    const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.alloc(40)]);
    expect(pngFromBase64(png.toString("base64")).equals(png)).toBe(true);
    expect(() => pngFromBase64(Buffer.from("<html>not a png</html> padding padding padding").toString("base64"))).toThrow(/PNG/);
    expect(() => pngFromBase64("not base64!")).toThrow(/base64/);
    expect(() => pngFromBase64({ value: 1 })).toThrow();
    expect(() => pngFromBase64("A".repeat(Math.ceil((MAX_SCREENSHOT_BYTES * 4) / 3) + 8))).toThrow(/size/);
  });

  it("report files get plain names inside the report folder", () => {
    for (const ok of ["report.json", "01-launch-qfo.png", "driver-2.log"]) expect(reportName(ok)).toBe(ok);
    for (const bad of ["../x.png", "a/b.png", "a\\b.png", "", ".hidden", "x..png", "C:x.png"]) expect(() => reportName(bad)).toThrow();
    const dir = makeWorkDir(base);
    writeReportFile(dir, "report.md", "# one");
    writeReportFile(dir, "report.md", "# two");
    expect(readFileSync(join(dir, "report.md"), "utf8")).toBe("# two");
  });
});
