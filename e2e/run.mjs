// QFO end-to-end UI test: uses the real built app like a person would,
// through tauri-driver (W3C WebDriver), with a screenshot and a
// PASS / FAIL / BLOCKED / SKIPPED result for every step (Sevbify style).
//
//   QFO_APP=target/debug/qfo-app QFO_CLI=target/debug/qfo node e2e/run.mjs
//
// The app must be a test build with the `e2e-hooks` feature (see
// src-tauri/src/e2e_hooks.rs): file dialogs are answered from a file and the
// app's data folder is a test folder. Release builds never have the hooks.
//
// Environment:
//   QFO_APP          the app binary (required)
//   QFO_CLI          the qfo command-line tool, used as the independent oracle (required)
//   QFO_E2E_OUT      report folder (default e2e-report)
//   QFO_SEED         seed for the library and the difficult user (default 20261216)
//   QFO_ACTIONS      difficult-user actions (default 400)
//   QFO_E2E_PORT     tauri-driver port (default 4444; the native driver uses the next one)
//   TAURI_DRIVER     tauri-driver binary (default: tauri-driver on PATH)
//   QFO_NATIVE_DRIVER  native WebDriver (Windows: msedgedriver.exe matching WebView2)
//   QFO_E2E_ONLY     "journey", "chaos" or both (default both)
//   QFO_E2E_STRICT   1: a BLOCKED step fails the run as well (CI sets this, so the release gate
//                    never accepts a run that checked less than it should)
//
// Exit code: 0 if no step failed (and, when strict, none was blocked), 1 otherwise.

import { spawn, spawnSync } from "node:child_process";
import { createWriteStream, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync } from "node:fs";
import { AsyncLocalStorage } from "node:async_hooks";
import { homedir, tmpdir, userInfo } from "node:os";
import { basename, extname, join, relative, resolve } from "node:path";
import { Driver, KEY, sleep } from "./lib/webdriver.mjs";
import { makeLibrary, rng, sha256 } from "./lib/library.mjs";
import { createFile, filesUnder, makeWorkDir, readRegularFile, replaceFile, writeReportFile } from "./lib/files.mjs";
import { leaksIn, privateNeedles, runOutcome, wholeNumber } from "./lib/outcome.mjs";

const env = process.env;
/** A whole-number setting from the environment; a typo stops the run instead of becoming NaN (finding P-L4). */
function numberSetting(name, fallback) {
  try {
    return wholeNumber(name, env[name], fallback);
  } catch (e) {
    console.error(e.message);
    process.exit(2);
  }
}
const cfg = {
  app: env.QFO_APP && resolve(env.QFO_APP),
  cli: env.QFO_CLI && resolve(env.QFO_CLI),
  out: resolve(env.QFO_E2E_OUT || "e2e-report"),
  seed: numberSetting("QFO_SEED", 20261216),
  actions: numberSetting("QFO_ACTIONS", 400),
  port: numberSetting("QFO_E2E_PORT", 4444),
  driver: env.TAURI_DRIVER || "tauri-driver",
  native: env.QFO_NATIVE_DRIVER || "",
  only: (env.QFO_E2E_ONLY || "journey,chaos").split(","),
  strict: env.QFO_E2E_STRICT === "1",
};
/**
 * Steps that may be BLOCKED even in strict mode, by system. Empty: every
 * step must run on the systems CI tests (finding P-M1). Add a step here only
 * with a reason it cannot run there.
 */
const MAY_BLOCK = { linux: [], win32: [], darwin: [] }[process.platform] ?? [];
if (!cfg.app || !cfg.cli) {
  console.error("set QFO_APP (test build of the app) and QFO_CLI (the qfo tool)");
  process.exit(2);
}
const WIN = process.platform === "win32";
const MAC = process.platform === "darwin";
const MOD = MAC ? KEY.Meta : KEY.Control;

mkdirSync(cfg.out, { recursive: true });
// One private, unpredictable work folder (mkdtemp); everything the run makes is inside it.
const work = makeWorkDir(realpathSync(env.QFO_E2E_WORK || tmpdir()));
const hooks = join(work, "hooks");
const libRoot = join(work, "library");
const destRoot = join(work, "dest");
for (const d of [hooks, libRoot, destRoot]) mkdirSync(d, { recursive: true });

// ------------------------------------------------------------- reporting

const steps = [];
const consoleErrors = [];
let blockedBy = null;

class Outcome extends Error {
  constructor(status, detail) {
    super(detail);
    this.status = status;
  }
}
const blocked = (why) => new Outcome("blocked", why);
const skipped = (why) => new Outcome("skipped", why);

function shotName(n, name) {
  return `${String(n).padStart(2, "0")}-${name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "")}.png`;
}

async function screenshot(file) {
  try {
    writeReportFile(cfg.out, file, await d.screenshot());
    return file;
  } catch {
    return null;
  }
}

/**
 * The running step's cancellation flag. A step that runs out of time is
 * reported at once, but its code would go on clicking in the background
 * and disturb the next step; `until()` and `stopIfCancelled()` end it at
 * the next wait instead (finding P-L5).
 */
const stepScope = new AsyncLocalStorage();
function stopIfCancelled() {
  const c = stepScope.getStore();
  if (c?.cancelled) throw new Error(`cancelled: ${c.cancelled}`);
}

/** Runs one step: PASS unless it throws. `critical` steps block the rest on failure. */
async function step(name, fn, { critical = false, timeoutMs = 180_000 } = {}) {
  const n = steps.length + 1;
  const t0 = Date.now();
  let status = "pass";
  let detail = "";
  if (blockedBy) {
    status = "blocked";
    detail = `not run: "${blockedBy}" failed`;
  } else {
    try {
      let timer;
      const scope = { cancelled: "" };
      const limit = new Promise((_, rej) => {
        timer = setTimeout(() => {
          scope.cancelled = `step "${name}" ran out of time`;
          rej(new Error(`step took longer than ${timeoutMs / 1000} s (hang?)`));
        }, timeoutMs);
      });
      try {
        detail = (await Promise.race([stepScope.run(scope, fn), limit])) ?? "";
      } finally {
        clearTimeout(timer);
      }
    } catch (e) {
      status = e instanceof Outcome ? e.status : "fail";
      detail = e?.message ?? String(e);
      if (status === "fail" && critical) {
        blockedBy = name;
        showDriverLog();
      }
    }
  }
  const shot = status === "blocked" ? null : await screenshot(shotName(n, name));
  const s = { n, step: name, status, detail: String(detail), screenshot: shot, ms: Date.now() - t0 };
  steps.push(s);
  console.log(`${status.toUpperCase().padEnd(7)} ${n}. ${name}${detail ? ` - ${detail}` : ""}`);
  writeReport();
  return status === "pass";
}

function writeReport() {
  const icon = { pass: "PASS", fail: "FAIL", blocked: "BLOCKED", skipped: "SKIPPED" };
  const sys = `${process.platform} ${process.arch}, node ${process.version}, seed ${cfg.seed}, ${cfg.actions} difficult-user actions`;
  writeReportFile(cfg.out, "report.json", JSON.stringify({ system: sys, seed: cfg.seed, steps, consoleErrors }, null, 1));
  const rows = steps.map(
    (s) => `| ${s.n} | ${s.step} | ${icon[s.status]} | ${s.detail.replace(/\|/g, "/").replace(/\n/g, " ").slice(0, 300)} | ${s.screenshot ?? ""} |`,
  );
  const md = `| # | Step | Result | Details | Screenshot |\n|---|---|---|---|---|\n${rows.join("\n")}\n\n${sys}\n`;
  writeReportFile(cfg.out, "report.md", md);
  if (consoleErrors.length) writeReportFile(cfg.out, "errors.txt", consoleErrors.join("\n") + "\n");
}

// -------------------------------------------------------- driver and app

let driverProc = null;
let driverRuns = 0;
const d = new Driver(cfg.port, { timeoutMs: 60_000 });

async function startApp() {
  driverRuns += 1;
  const log = createWriteStream(join(cfg.out, `driver-${driverRuns}.log`));
  const args = ["--port", String(cfg.port), "--native-port", String(cfg.port + 1)];
  if (cfg.native) args.push("--native-driver", cfg.native);
  driverProc = spawn(cfg.driver, args, { env: { ...env, QFO_E2E_DIR: hooks }, stdio: ["ignore", "pipe", "pipe"] });
  driverProc.stdout.pipe(log);
  driverProc.stderr.pipe(log);
  await d.waitReady();
  // tauri-driver turns tauri:options into the native driver's own options (WebKitWebDriver, msedgedriver).
  await d.start({ browserName: "wry", "tauri:options": { application: cfg.app } });
  await d.waitFor(".app", { ms: 30_000 });
  await watchConsole();
}

/** Prints the end of the current WebDriver log, so a CI log shows why the app could not be driven. */
function showDriverLog() {
  if (!driverRuns) return;
  const file = join(cfg.out, `driver-${driverRuns}.log`);
  let text = "";
  try {
    text = readFileSync(file, "utf8");
  } catch {
    return;
  }
  const lines = text.split(/\r?\n/).slice(-60).join("\n");
  console.log(`--- last lines of driver-${driverRuns}.log ---\n${lines}\n--- end of driver log ---`);
}

async function stopDriver() {
  await d.quit().catch(() => {});
  if (driverProc) {
    driverProc.kill();
    await new Promise((r) => (driverProc.exitCode !== null ? r() : driverProc.once("exit", r)));
    driverProc = null;
  }
}

/** Collects console errors, uncaught errors and unhandled promise rejections in the page. */
async function watchConsole() {
  await d.exec(`
    if (window.__qfoE2e) return;
    window.__qfoE2e = [];
    const keep = (m) => window.__qfoE2e.push(String(m).slice(0, 2000));
    const orig = console.error.bind(console);
    console.error = (...a) => { keep("console.error: " + a.map(String).join(" ")); orig(...a); };
    window.addEventListener("error", (e) => keep("uncaught: " + e.message));
    window.addEventListener("unhandledrejection", (e) => keep("unhandled rejection: " + (e.reason && e.reason.message ? e.reason.message : JSON.stringify(e.reason))));
  `);
}

async function takeConsoleErrors() {
  const errs = (await d.exec("const e = window.__qfoE2e || []; window.__qfoE2e = []; return e;")) ?? [];
  consoleErrors.push(...errs);
  return errs;
}

/** Waits for the app to exit by itself (its WebDriver session dies). */
async function waitForExit(ms = 30_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try {
      await d.title();
    } catch {
      return true;
    }
    await sleep(300);
  }
  return false;
}

// --------------------------------------------------------------- helpers

/** Answers the next file dialog (no paths: cancel). */
function answer(...paths) {
  replaceFile(join(hooks, "pick.txt"), paths.join("\n") + "\n");
}

async function until(fn, { ms = 15_000, what = "condition" } = {}) {
  const end = Date.now() + ms;
  let last;
  for (;;) {
    stopIfCancelled();
    try {
      last = await fn();
      if (last) return last;
    } catch (e) {
      last = e.message;
    }
    if (Date.now() > end) throw new Error(`timed out waiting for ${what} (last: ${JSON.stringify(last)?.slice(0, 200)})`);
    await sleep(200);
  }
}

/** A visible, enabled button (or menu item, radio...) whose text or label contains `text`. */
async function findButton(text, { within = "document", exact = false } = {}) {
  return until(
    async () => {
      const el = await d.exec(
        `const [text, exact, scope] = arguments;
         const root = scope === "document" ? document : document.querySelector(scope);
         if (!root) return null;
         const norm = (s) => (s || "").replace(/\\s+/g, " ").trim();
         const hit = [...root.querySelectorAll("button, [role=menuitem], [role=radio], [role=switch], [role=checkbox]")].find((b) => {
           const r = b.getBoundingClientRect();
           if (r.width === 0 || r.height === 0 || b.disabled) return false;
           const t = norm(b.textContent), l = norm(b.getAttribute("aria-label"));
           return exact ? t === text || l === text : t.includes(text) || l.includes(text);
         });
         if (hit) hit.scrollIntoView({ block: "nearest" });
         return hit || null;`,
        text,
        exact,
        within,
      );
      return el && Object.values(el)[0];
    },
    { what: `button "${text}"` },
  );
}

async function click(text, opts) {
  await d.click(await findButton(text, opts));
}

async function queue() {
  return d.invoke("queue_state");
}

function cli(...args) {
  const r = spawnSync(cfg.cli, args, { encoding: "utf8", maxBuffer: 64 << 20 });
  return { code: r.status, out: r.stdout, err: r.stderr };
}

function real(p) {
  // QFO saves canonical Windows paths with the verbatim prefix (\\?\D:\...),
  // which Node's realpathSync cannot walk. Drop it first.
  if (p.startsWith("\\\\?\\UNC\\")) p = "\\\\" + p.slice(8);
  else if (p.startsWith("\\\\?\\")) p = p.slice(4);
  return realpathSync(p);
}

/** Track paths of a saved queue file, in order. */
function queuePaths(file) {
  return JSON.parse(readFileSync(file, "utf8")).tracks.map((t) => real(t.path));
}

let saves = 0;
/** Saves the queue through the app's own Queue file > Save queue menu. */
async function saveQueue(tag) {
  saves += 1;
  const file = join(hooks, `saved-${saves}-${tag}.qfo.json`);
  answer(file);
  await click("Queue file");
  await click("Save queue");
  await until(() => existsSync(file), { what: `${basename(file)} to be saved` });
  await sleep(200);
  return queuePaths(file);
}

const AUDIO = new Set([".mp3", ".flac", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".aiff", ".aif", ".wma"]);
function audioFiles(dir) {
  return readdirSync(dir)
    .filter((n) => AUDIO.has(extname(n).toLowerCase()))
    .map((n) => {
      const { bytes, mtimeMs } = readRegularFile(join(dir, n));
      return { name: n, mtime: mtimeMs, hash: sha256(bytes) };
    });
}

function leftovers(dir) {
  return readdirSync(dir).filter((n) => /\.part$|\.qfo-part|\.tmp$/i.test(n));
}

function libraryHashes() {
  const out = {};
  for (const p of filesUnder(libRoot)) out[relative(libRoot, p)] = sha256(readRegularFile(p).bytes);
  return out;
}

function readClipboard() {
  const tries = WIN
    ? [["powershell", ["-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw"]]]
    : MAC
      ? [["pbpaste", []]]
      : [["xclip", ["-o", "-selection", "clipboard"]], ["xsel", ["--clipboard", "--output"]]];
  for (const [cmd, args] of tries) {
    const r = spawnSync(cmd, args, { encoding: "utf8", timeout: 10_000 });
    if (r.status === 0) return r.stdout;
  }
  return null;
}

const norm = (s) => s.replace(/\r\n/g, "\n").replace(/\s+$/g, "");

// -------------------------------------------------------------- the run

const lib = makeLibrary(libRoot, { seed: cfg.seed });
const before = libraryHashes();
const scan = cli("scan", libRoot, "--out", join(work, "cli-scan.qfo.json"));
const cliSort = cli("sort", join(work, "cli-scan.qfo.json"), "--by", "auto", "--out", join(work, "cli-sorted.qfo.json"));
const expectedCount = scan.code === 0 ? JSON.parse(readFileSync(join(work, "cli-scan.qfo.json"), "utf8")).tracks.length : -1;
const expectedSorted = cliSort.code === 0 ? queuePaths(join(work, "cli-sorted.qfo.json")) : null;
let sorted = null;
let reordered = null;
let finalOrder = null;

const METHODS = [
  { id: "numbered_prefix", title: "Numbered file names", names: true, times: false },
  { id: "sequential_timestamps", title: "Keep names, copy in order", names: false, times: true },
  { id: "both", title: "Both", names: true, times: true },
];

if (cfg.only.includes("journey")) {
  await step(
    "Launch QFO",
    async () => {
      await startApp();
      const title = await d.title();
      if (title !== "QFO") throw new Error(`window title is ${JSON.stringify(title)}`);
      const q = await queue();
      if (q.order.length) throw new Error(`a fresh install starts with ${q.order.length} tracks`);
      return `window "${title}", empty queue, library of ${lib.audio} audio files ready (CLI scan finds ${expectedCount})`;
    },
    { critical: true },
  );

  await step(
    "Add a messy library (Add folder)",
    async () => {
      answer(libRoot);
      await click("Add folder");
      const q = await until(async () => {
        const s = await queue();
        return s.order.length === expectedCount && s;
      }, { ms: 60_000, what: `${expectedCount} tracks in the queue` });
      return `${q.order.length} tracks added (same as the qfo CLI scan); junk and empty files left out`;
    },
    { critical: true },
  );

  await step("Auto-sort", async () => {
    await click("Auto-sort");
    await until(async () => (await queue()).can_undo, { what: "the sort to finish" });
    sorted = await saveQueue("sorted");
    if (!expectedSorted) throw blocked(`the qfo CLI could not sort: ${cliSort.err}`);
    const same = JSON.stringify(sorted) === JSON.stringify(expectedSorted);
    if (!same) throw new Error(`app order differs from \`qfo sort --by auto\`: first app ${relative(libRoot, sorted[0])}, cli ${relative(libRoot, expectedSorted[0])}`);
    return `order matches \`qfo sort --by auto\` (${sorted.length} tracks; disc 1 before disc 2, track 2 before track 10)`;
  });

  await step("Reorder with the keyboard (Alt+Down twice)", async () => {
    const q0 = await queue();
    const row = await d.waitFor('[role=row][data-index="0"] .title');
    await d.click(row);
    await d.keys(KEY.Alt, KEY.ArrowDown);
    await d.keys(KEY.Alt, KEY.ArrowDown);
    const want = [...q0.order];
    want.splice(2, 0, want.shift());
    const q = await until(async () => {
      const s = await queue();
      return JSON.stringify(s.order) === JSON.stringify(want) && s;
    }, { what: "the first track to move to position 3" });
    const shown = await d.exec('return document.querySelector(\'[role=row][data-index="2"] .title\')?.textContent');
    reordered = q.order;
    return `the first track moved to position 3 (now shows "${shown}")`;
  });

  await step("Undo and redo (keyboard)", async () => {
    if (!reordered) throw blocked("needs the reorder step");
    const q0 = await queue();
    const sortedIds = [...q0.order];
    sortedIds.splice(0, 0, sortedIds.splice(2, 1)[0]);
    const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    await d.keys(MOD, "z");
    await d.keys(MOD, "z");
    await until(async () => eq((await queue()).order, sortedIds), { what: "two undos to restore the sorted order" });
    await d.keys(MOD, KEY.Shift, "z");
    await d.keys(MOD, KEY.Shift, "z");
    await until(async () => eq((await queue()).order, reordered), { what: "two redos to bring the move back" });
    // Undo three times goes back past the sort; redo (Ctrl+Y on Windows/Linux) three times returns.
    for (let i = 0; i < 3; i++) await d.keys(MOD, "z");
    const unsorted = await until(async () => {
      const s = await queue();
      return !eq(s.order, sortedIds) && !eq(s.order, reordered) && s;
    }, { what: "undo past the sort" });
    for (let i = 0; i < 3; i++) await (MAC ? d.keys(MOD, KEY.Shift, "z") : d.keys(MOD, "y"));
    await until(async () => eq((await queue()).order, reordered), { what: "redo back to the reordered queue" });
    finalOrder = await saveQueue("before-transfer");
    return `undo x2, redo x2, undo x3 (back to the order added, ${unsorted.order.length} tracks), redo x3: all as expected`;
  });

  await step("Choose the destination (Transfer, folder dialog)", async () => {
    const dest = join(destRoot, METHODS[0].id);
    mkdirSync(dest, { recursive: true });
    answer(dest);
    await click("Transfer", { exact: true });
    await d.waitFor('[role=dialog][aria-labelledby="xfer-title"]');
    const dst = await d.invoke("destination");
    if (!dst || !JSON.stringify(dst).includes(METHODS[0].id)) throw new Error(`destination is ${JSON.stringify(dst)}`);
    return `destination ${dst.volume_name} › ${dst.folder}; the Transfer dialog is open`;
  });

  for (const [i, m] of METHODS.entries()) {
    await step(`Transfer: ${m.title}, then check order and checksums on disk`, async () => {
      if (!finalOrder) throw blocked("needs the saved queue order");
      const dest = join(destRoot, m.id);
      mkdirSync(dest, { recursive: true });
      if (i > 0) {
        await click("Transfer", { exact: true });
        await d.waitFor('[role=dialog][aria-labelledby="xfer-title"]');
        answer(dest);
        await click("Change", { within: "[role=dialog]" });
        await until(async () => JSON.stringify(await d.invoke("destination")).includes(m.id), { what: "the new destination" });
      }
      await click(m.title, { within: "[role=dialog]", exact: false });
      await until(() => d.exec(`return [...document.querySelectorAll("[role=dialog] [role=radio][aria-checked=true]")].some((b) => b.textContent.includes(arguments[0]))`, m.title), { what: `${m.title} selected` });
      await click("Start transfer", { within: "[role=dialog]" });
      await d.waitFor(`//button[normalize-space(.)='Done']`, { xpath: true, ms: 180_000 });
      const banner = await d.exec('return document.querySelector(".alert.good b")?.textContent?.trim()');
      await screenshot(`transfer-${m.id}-done.png`);
      await click("Done", { exact: true });
      // On disk: every track, byte-identical, in the queue's order.
      const files = audioFiles(dest);
      const want = finalOrder.map((p) => sha256(readFileSync(p)));
      if (files.length !== want.length) throw new Error(`${files.length} audio files on disk, expected ${want.length}`);
      const byName = [...files].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0)).map((f) => f.hash);
      const byTime = [...files].sort((a, b) => a.mtime - b.mtime).map((f) => f.hash);
      const problems = [];
      if (m.names && JSON.stringify(byName) !== JSON.stringify(want)) problems.push("file names do not sort into the queue order");
      if (m.times && JSON.stringify(byTime) !== JSON.stringify(want)) problems.push("file dates do not sort into the queue order");
      if (!m.names) {
        const names = new Set(files.map((f) => f.name));
        const kept = finalOrder.filter((p) => names.has(basename(p))).length;
        if (kept < finalOrder.length - 1) problems.push(`only ${kept} original names kept`);
      }
      if (JSON.stringify([...want].sort()) !== JSON.stringify(files.map((f) => f.hash).sort())) problems.push("checksums differ from the sources");
      if (leftovers(dest).length) problems.push(`partial files left: ${leftovers(dest).join(", ")}`);
      const v = cli("verify", "--journal-dir", join(hooks, "data", "journals"), "--dest", dest, "--json");
      if (v.code !== 0) problems.push(`qfo verify failed (${v.code}): ${(v.out + v.err).slice(0, 300)}`);
      if (problems.length) throw new Error(problems.join("; "));
      return `"${banner}"; ${files.length} files byte-identical (SHA-256) and in order; \`qfo verify\` agrees`;
    });
  }

  // C1-M4: sending again to the folder that has the numbered set, keeping
  // names, must not leave two interleaved sets behind a "verified in order".
  await step("Send again to the same folder with Keep names (earlier set replaced by default)", async () => {
    if (!finalOrder) throw blocked("needs the saved queue order");
    const dest = join(destRoot, METHODS[0].id);
    const keep = METHODS[1];
    await click("Transfer", { exact: true });
    await d.waitFor('[role=dialog][aria-labelledby="xfer-title"]');
    answer(dest);
    await click("Change", { within: "[role=dialog]" });
    await until(async () => JSON.stringify(await d.invoke("destination")).includes(METHODS[0].id), { what: "the first destination again" });
    await click(keep.title, { within: "[role=dialog]", exact: false });
    const replace = await until(
      () => d.exec('return document.querySelector("[role=dialog] [aria-labelledby=re-label]")?.getAttribute("aria-checked")'),
      { what: "the Replace earlier files option" },
    );
    if (replace !== "true") throw new Error(`"Replace files from an earlier QFO transfer" is ${replace}, expected on by default`);
    await click("Start transfer", { within: "[role=dialog]" });
    await d.waitFor(`//button[normalize-space(.)='Done']`, { xpath: true, ms: 180_000 });
    const banner = await d.exec('return document.querySelector(".alert.good b")?.textContent?.trim()');
    await click("Done", { exact: true });
    const files = audioFiles(dest);
    const want = finalOrder.map((p) => sha256(readFileSync(p)));
    const byTime = [...files].sort((a, b) => a.mtime - b.mtime).map((f) => f.hash);
    const problems = [];
    if (files.length !== want.length) problems.push(`${files.length} audio files in the folder, expected ${want.length} (earlier set not replaced)`);
    else if (JSON.stringify(byTime) !== JSON.stringify(want)) problems.push("file dates do not sort into the queue order");
    if (/mixed in/.test(banner ?? "")) problems.push(`banner says "${banner}"`);
    if (problems.length) throw new Error(problems.join("; "));
    return `Replace was on by default; "${banner}"; the folder holds exactly ${files.length} files, dated in order`;
  });

  // C1-L5: a queued file swapped for a link to somewhere else. The check is
  // refused; the dialog says which track, offers to remove it, and Esc closes
  // it wherever the focus is.
  await step("A queued file replaced by a link: the dialog names it and offers removal", async () => {
    if (WIN) throw skipped("making a symbolic link needs extra rights on Windows");
    const dir = join(work, "swapped");
    mkdirSync(dir, { recursive: true });
    const file = join(dir, "zz swapped.mp3");
    createFile(file, readFileSync(finalOrder?.[0] ?? join(libRoot, "missing")));
    const n0 = (await queue()).order.length;
    answer(file);
    await click("Add files");
    await until(async () => (await queue()).order.length === n0 + 1, { what: "the new track" });
    const outside = join(work, "outside.mp3");
    createFile(outside, readFileSync(file));
    rmSync(file);
    symlinkSync(outside, file);
    await click("Transfer", { exact: true });
    await d.waitFor('[role=dialog][aria-labelledby="xfer-title"]');
    const shown = await until(
      () => d.exec('return [...document.querySelectorAll("[role=dialog] [role=alert]")].map((e) => e.textContent).join(" ")'),
      { what: "the refused check in the dialog" },
    );
    if (!/QFO-E107/.test(shown) || !shown.includes("zz swapped.mp3") || !shown.includes(`track ${n0 + 1}`)) throw new Error(`the dialog says: ${shown.slice(0, 300)}`);
    await click("Remove from queue", { within: "[role=dialog]" });
    await until(async () => (await queue()).order.length === n0, { what: "the track to be removed" });
    await until(() => d.exec('return !document.querySelector("[role=dialog] [role=alert]") && !document.querySelector("[role=dialog] .btn.primary").disabled'), { what: "a passing check" });
    // Focus outside the dialog, then Esc.
    await d.exec("document.activeElement?.blur(); document.body.focus();");
    await d.keys(KEY.Escape);
    await until(() => d.exec('return !document.querySelector("[role=dialog][aria-labelledby=xfer-title]")'), { what: "Esc to close the dialog" });
    return `"${shown.trim().slice(0, 120)}…"; removed from the queue, the check passed, Esc closed the dialog`;
  });

  await step("Troubleshooting panel shows the activity", async () => {
    await click("Settings", { exact: true });
    await click("Troubleshooting", { exact: true });
    // The list is virtual (only the rows in view exist): the panel says how many entries there are.
    const n = await until(
      () => d.exec('const m = /([0-9][0-9,]*) entries/.exec(document.querySelector("main")?.textContent || ""); const n = m ? Number(m[1].replace(/,/g, "")) : 0; return n >= 5 && n;'),
      { what: "at least 5 log entries" },
    ).catch(() => 0);
    const text = await d.exec('return document.querySelector("[role=log]").textContent');
    const leaks = [libRoot, destRoot, basename(work)].filter((s) => text.includes(s));
    if (n < 5) throw new Error(`only ${n} entries`);
    if (leaks.length) throw new Error(`the log shows private paths: ${leaks.join(", ")}`);
    return `${n} entries shown, no private paths in them`;
  });

  await step("Preview the log and copy it (clipboard checked with the OS)", async () => {
    await click("Copy log", { exact: true });
    const pre = await until(() => d.exec('const p = document.querySelector("[aria-label=\'Text to copy\']"); return p && p.textContent.length > 20 && p.textContent;'), { what: "the preview" });
    await click("Copy to clipboard");
    if (readClipboard() === null) {
      await d.keys(KEY.Escape).catch(() => {});
      throw blocked("no clipboard tool on this system (xclip, Get-Clipboard, pbpaste)");
    }
    // Poll rather than sleep a fixed time: the copy is asynchronous (finding P-L5).
    let clip = "";
    try {
      await until(() => {
        clip = readClipboard() ?? "";
        return norm(clip) === norm(pre);
      }, { what: "the clipboard to hold the preview" });
    } finally {
      await d.keys(KEY.Escape).catch(() => {});
    }
    // Anything that names this computer, its user or the library (finding P-L3).
    const needles = privateNeedles({
      paths: [libRoot, destRoot, work, hooks],
      names: [...new Set(lib.files.flatMap((f) => f.rel.split("/")))],
      user: userInfo().username,
      home: homedir(),
    });
    const leaks = leaksIn(clip, needles);
    if (leaks.length) throw new Error(`the copied log holds private text: ${leaks.join(", ")}`);
    return `clipboard holds exactly the previewed text (${pre.split("\n").length} lines), scrubbed`;
  });

  let beforeClose = null;
  await step("Close the window", async () => {
    beforeClose = { q: await queue(), dest: await d.invoke("destination") };
    await click("Arrange").catch(() => {});
    replaceFile(join(hooks, "close.request"), "");
    if (!(await waitForExit())) throw new Error("the app was still running 30 s after its window was closed");
    await stopDriver();
    const s = join(hooks, "data", "session", "session.json");
    if (!existsSync(s)) throw new Error("no session saved on close");
    return "closed cleanly; session saved";
  });

  await step("Restart: queue, order and destination restored", async () => {
    if (!beforeClose) throw blocked("needs the close step");
    await startApp();
    const q = await until(async () => {
      const s = await queue();
      return s.order.length && s;
    }, { what: "the restored queue" });
    const dst = await d.invoke("destination");
    const problems = [];
    if (JSON.stringify(q.order) !== JSON.stringify(beforeClose.q.order)) problems.push(`order differs (${q.order.length} vs ${beforeClose.q.order.length} tracks)`);
    if (JSON.stringify(dst) !== JSON.stringify(beforeClose.dest)) problems.push(`destination ${JSON.stringify(dst)} vs ${JSON.stringify(beforeClose.dest)}`);
    if (problems.length) throw new Error(problems.join("; "));
    return `${q.order.length} tracks in the same order, destination ${dst?.folder}`;
  });

  await step("No console errors during the journey", async () => {
    const errs = await takeConsoleErrors();
    if (errs.length || consoleErrors.length) throw new Error(`${consoleErrors.length} error(s), first: ${consoleErrors[0]}`);
    return "none";
  });

  // C2-M1: a click during start-up (Add folder while a big saved queue is
  // still being read) must not drop the restored queue, and the window says
  // it is restoring instead of showing an empty Welcome page.
  await step("Add a folder while a big saved queue is being restored", async () => {
    if (!beforeClose || !finalOrder) throw blocked("needs the restored queue");
    const MANY = 2000;
    const tiny = readFileSync(finalOrder[0]);
    const many = join(work, "restore-many");
    const late = join(work, "restore-late");
    for (const dir of [many, late]) mkdirSync(dir);
    for (let i = 0; i < MANY; i++) createFile(join(many, `m${String(i).padStart(4, "0")}.mp3`), Buffer.concat([tiny, Buffer.from(`many ${i}`)]));
    for (let i = 0; i < 3; i++) createFile(join(late, `late ${i}.mp3`), Buffer.concat([tiny, Buffer.from(`late ${i}`)]));
    const n0 = (await queue()).order.length;
    answer(many);
    await click("Add folder");
    const saved = await until(async () => {
      const q = await queue();
      return q.order.length === n0 + MANY && q;
    }, { ms: 120_000, what: `${MANY} more tracks` });
    replaceFile(join(hooks, "close.request"), "");
    if (!(await waitForExit())) throw new Error("the app did not close");
    await stopDriver();

    answer(late);
    await startApp();
    // Click Add folder as soon as it can be clicked; note what the window showed meanwhile.
    let sawRestoring = false;
    await until(async () => {
      const shown = await d.exec(`
        const t = document.querySelector("#page-title")?.textContent ?? "";
        const b = [...document.querySelectorAll("button")].find((x) => /Add folder/.test(x.textContent + (x.getAttribute("aria-label") ?? "")) && x.getBoundingClientRect().width > 0);
        return { title: t, ready: !!(b && !b.disabled) };`);
      if (/Restoring/.test(shown.title)) sawRestoring = true;
      if (/Welcome/.test(shown.title) && !shown.ready) throw new Error("an empty Welcome page was shown while the queue was being restored");
      return shown.ready;
    }, { ms: 60_000, what: "Add folder to be clickable" });
    await click("Add folder");
    const q = await until(async () => {
      const s = await queue();
      return s.order.length === saved.order.length + 3 && s;
    }, { ms: 60_000, what: "the restored queue plus the added folder" });
    const problems = [];
    if (JSON.stringify(q.order.slice(0, saved.order.length)) !== JSON.stringify(saved.order)) problems.push("the restored part of the queue changed");
    if (!q.can_undo) problems.push("the addition cannot be undone");
    // Put the queue back as it was for the next steps (and check undo only takes back the addition).
    const undone = await d.invoke("queue_undo");
    if (undone.order.length !== saved.order.length) problems.push(`undo left ${undone.order.length} tracks, not ${saved.order.length}`);
    const back = await d.invoke("queue_remove", { ids: saved.order.slice(n0) });
    if (JSON.stringify(back.order) !== JSON.stringify(beforeClose.q.order)) problems.push("the queue could not be put back");
    if (problems.length) throw new Error(problems.join("; "));
    const errs = await takeConsoleErrors();
    if (errs.length) throw new Error(errs[0]);
    return `${saved.order.length} tracks restored intact, 3 added on top${sawRestoring ? ' ("Restoring your queue…" was shown)' : ""}; undo takes back only the addition`;
  });

  // C1-M3: the window's web content process stops (out of memory, crash)
  // mid-transfer. QFO reloads the interface, which finds the transfer again.
  // WebKitWebDriver ends its session when the page crashes, so the reloaded
  // interface is checked through the test hooks' log (it notes what it got
  // when it asked for the last transfer), then the app is closed.
  if (!WIN && !MAC) {
    await step("The window's content stops mid-transfer: it reloads and finds the transfer (Linux)", async () => {
      if (!finalOrder) throw blocked("needs the saved queue order");
      const dest = join(destRoot, "content-stopped");
      mkdirSync(dest, { recursive: true });
      await click("Transfer", { exact: true });
      await d.waitFor('[role=dialog][aria-labelledby="xfer-title"]');
      answer(dest);
      await click("Change", { within: "[role=dialog]" });
      await until(async () => JSON.stringify(await d.invoke("destination")).includes("content-stopped"), { what: "the new destination" });
      const log = join(hooks, "dialogs.log");
      const seen = () => (existsSync(log) ? readFileSync(log, "utf8").split("\n").filter((l) => l.startsWith("transfer snapshot:")) : []);
      const before = seen().length;
      await click("Start transfer", { within: "[role=dialog]" });
      const ps = () =>
        spawnSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" })
          .stdout.split("\n")
          .map((l) => l.trim().split(/\s+/))
          .filter((f) => f.length >= 3);
      const app = ps().find((f) => f[2] === "qfo-app" && f.slice(3).join(" ").includes(cfg.app));
      if (!app) throw new Error("the app process was not found");
      const web = ps().filter((f) => f[1] === app[0] && f[2].startsWith("WebKitWebProc"));
      if (!web.length) throw blocked("no WebKitWebProcess under the app (a different WebKit process model)");
      for (const f of web) process.kill(Number(f[0]), "SIGKILL");
      const got = await until(() => seen().length > before && seen().slice(-1)[0], { ms: 30_000, what: "the reloaded interface to ask for the transfer" });
      const alive = () => ps().some((f) => f[0] === app[0]);
      if (!alive()) throw new Error("the app exited when its web content stopped");
      if (!/running|paused|ended/.test(got)) throw new Error(`the reloaded interface found no transfer (${got})`);
      // Let the transfer finish, then close the window (the session is kept).
      await until(() => audioFiles(dest).length === finalOrder.length && !leftovers(dest).length, { ms: 120_000, what: "the transfer to finish" });
      // Closing while the read-back still runs would ask first: ask again until it closes.
      let asked = 0;
      await until(() => {
        if (asked++ % 10 === 0) replaceFile(join(hooks, "close.request"), "");
        return !alive();
      }, { ms: 60_000, what: "the app to close" });
      await stopDriver();
      return `web process ${web.map((f) => f[0]).join(", ")} killed; the interface reloaded (${got}); all ${finalOrder.length} files arrived; the app closed cleanly`;
    });
  }
}

// -------------------------------------------------- the difficult user

// (The right-to-left override is built from its code point: no literal bidi
// control characters anywhere in the repository.)
const JUNK = ["", " ", "😀🎵", "日本語のタイトル", "<b>bold</b>", "' OR 1=1 --", "../../etc/passwd", String.fromCodePoint(0x202e) + "gnp.exe", "x".repeat(600), "%s%s%s", "{}", "null"];

if (cfg.only.includes("chaos")) {
  if (!driverProc && !blockedBy) {
    await step("Launch QFO (for the difficult user)", async () => {
      await startApp();
      answer(libRoot);
      await click("Add folder");
      await until(async () => (await queue()).order.length > 0, { ms: 60_000, what: "tracks" });
      return "launched with the library added";
    }, { critical: true });
  }

  let lastState = null;
  await step(
    `Difficult user: ${cfg.actions} random actions (seed ${cfg.seed})`,
    async () => {
      const r = rng(cfg.seed ^ 0x5eed);
      const sub = readdirSync(join(libRoot, "Music")).map((n) => join(libRoot, "Music", n));
      const someFile = join(libRoot, "Music", "Garden Party", "Untitled sessions", "Moss.mp3");
      const bad = join(hooks, "not-a-queue.qfo.json");
      replaceFile(bad, "{ this is not json");
      const chaosDest = join(destRoot, "chaos");
      mkdirSync(chaosDest, { recursive: true });
      const done = { clicks: 0, keys: 0, typed: 0, resizes: 0, dialogs: 0 };
      const keyCombos = [
        [KEY.Alt, KEY.ArrowUp], [KEY.Alt, KEY.ArrowDown], [KEY.ArrowUp], [KEY.ArrowDown], [KEY.Shift, KEY.ArrowDown],
        [KEY.Shift, KEY.ArrowUp], [KEY.Home], [KEY.End], [KEY.PageUp], [KEY.PageDown], [KEY.Space], [KEY.Delete],
        [MOD, "a"], [MOD, "z"], [MOD, KEY.Shift, "z"], [MOD, "y"], [MOD, "f"], [KEY.Escape], [KEY.Tab], [KEY.Enter],
      ];
      const shots = [];
      const actionLog = [];
      const did = (what) => actionLog.push(`${String(actionLog.length + 1).padStart(3)} ${what}`);
      for (let i = 0; i < cfg.actions; i++) {
        stopIfCancelled();
        const roll = r.next();
        if (i % 25 === 0) writeReportFile(cfg.out, "chaos-actions.txt", actionLog.join("\n") + "\n");
        try {
          if (roll < 0.45) {
            // Click any visible, enabled button, menu item or switch.
            const els = await d.exec(`
              return [...document.querySelectorAll("button, [role=menuitem], [role=radio], [role=switch], [role=checkbox], [role=row]")].filter((b) => {
                const r = b.getBoundingClientRect();
                return r.width > 0 && r.height > 0 && !b.disabled && !/Stop and close/.test(b.textContent || "");
              }).map((b) => [b, (b.textContent || b.getAttribute("aria-label") || "").trim().slice(0, 40)]);`);
            if (!els?.length) continue;
            const [el, label] = r.pick(els);
            // Whatever dialog that button opens gets a random (sometimes silly) answer.
            const save = /save/i.test(label);
            const opts = save
              ? [[join(hooks, `chaos-${i}.txt`)], [join(hooks, `chaos-${i}.qfo.json`)], []]
              : [[r.pick(sub)], [someFile], [], [join(work, "does-not-exist")], [bad], [chaosDest], [libRoot]];
            answer(...r.pick(opts));
            replaceFile(join(hooks, "confirm.txt"), r.next() < 0.5 ? "ok" : "cancel");
            did(`click "${label}"`);
            await d.click(Object.values(el)[0]).catch(() => {});
            done.clicks += 1;
            if (/Add|Open|Change|Save|Send|Another|Browse/i.test(label)) done.dialogs += 1;
          } else if (roll < 0.8) {
            const grid = await d.exec('return document.querySelector("[role=grid]")');
            if (grid && r.next() < 0.7) await d.click(Object.values(grid)[0]).catch(() => {});
            const combo = r.pick(keyCombos);
            did(`keys ${combo.map((k) => Object.keys(KEY).find((n) => KEY[n] === k) ?? k).join("+")}`);
            await d.keys(...combo);
            done.keys += 1;
          } else if (roll < 0.9) {
            const input = await d.exec('return [...document.querySelectorAll("input")].find((e) => e.getBoundingClientRect().width > 0) || null');
            if (input) {
              const el = Object.values(input)[0];
              await d.clear(el).catch(() => {});
              const junk = r.pick(JUNK);
              did(`type ${JSON.stringify(junk.slice(0, 30))}`);
              // Typing nothing is clearing the field (WebDriver refuses empty text).
              if (junk) await d.type(el, junk);
              done.typed += 1;
            }
          } else if (roll < 0.95) {
            const tiny = r.next() < 0.3;
            did(tiny ? "resize to 120x90" : "resize");
            await d.setRect(tiny ? { width: 120, height: 90 } : { width: 700 + r.int(900), height: 500 + r.int(500) }).catch(() => {});
            done.resizes += 1;
          } else {
            await sleep(r.int(400));
          }
        } catch (e) {
          // A stale element or a click on something that just closed is normal for this user.
          if (!/stale|no such element|not interactable|intercepted|invalid element/i.test(e.message)) throw new Error(`action ${i + 1}: ${e.message}`);
        }
        // Never frozen: the page answers within 10 s after every action.
        const t0 = Date.now();
        await Promise.race([d.exec("return 1"), sleep(10_000).then(() => Promise.reject(new Error(`no answer 10 s after action ${i + 1} (hang)`)))]);
        if (Date.now() - t0 > 3000) consoleErrors.push(`slow: the page took ${Date.now() - t0} ms to answer after action ${i + 1}`);
        if ((i + 1) % 50 === 0) {
          const q = await queue();
          if (new Set(q.order).size !== q.order.length) throw new Error(`after action ${i + 1}: a track id appears twice`);
          if (shots.length < 8) shots.push(await screenshot(`chaos-${String(i + 1).padStart(3, "0")}.png`));
          const errs = await takeConsoleErrors();
          if (errs.length) throw new Error(`after action ${i + 1}: ${errs[0]}`);
        }
      }
      writeReportFile(cfg.out, "chaos-actions.txt", actionLog.join("\n") + "\n");
      await d.setRect({ width: 1180, height: 780 }).catch(() => {});
      await d.keys(KEY.Escape).catch(() => {});
      return `${done.clicks} clicks (${done.dialogs} opening dialogs), ${done.keys} key presses, ${done.typed} junk texts, ${done.resizes} resizes; no hang, no console error`;
    },
    { timeoutMs: 1_800_000 },
  );

  await step("After the difficult user: nothing lost", async () => {
    // A transfer started by the random clicks is allowed to finish first.
    await until(async () => !(await d.invoke("transfer_status")).running, { ms: 180_000, what: "transfers to finish" });
    await click("Arrange").catch(() => {});
    const now = libraryHashes();
    const changed = Object.keys(before).filter((k) => now[k] !== before[k]);
    if (changed.length) throw new Error(`source files changed or vanished: ${changed.slice(0, 5).join(", ")}`);
    const dests = readdirSync(destRoot).map((n) => join(destRoot, n));
    const parts = dests.flatMap((dd) => leftovers(dd).map((f) => join(basename(dd), f)));
    if (parts.length) throw new Error(`partial files left behind: ${parts.join(", ")}`);
    lastState = { q: await queue(), dest: await d.invoke("destination") };
    return `all ${Object.keys(before).length} library files unchanged; no partial files; queue has ${lastState.q.order.length} tracks`;
  });

  await step("Close and restart after the difficult user", async () => {
    if (!lastState) throw blocked("needs the previous step");
    await d.keys(KEY.Escape).catch(() => {});
    replaceFile(join(hooks, "close.request"), "");
    if (!(await waitForExit())) throw new Error("the app did not close");
    await stopDriver();
    await startApp();
    const q = await until(async () => {
      const s = await queue();
      return (s.order.length || !lastState.q.order.length) && s;
    }, { what: "the restored queue" });
    if (JSON.stringify(q.order) !== JSON.stringify(lastState.q.order)) throw new Error(`queue after restart differs: ${q.order.length} vs ${lastState.q.order.length} tracks`);
    const errs = await takeConsoleErrors();
    if (errs.length) throw new Error(errs[0]);
    return `${q.order.length} tracks restored in the same order`;
  });
}

// ---------------------------------------------------------------- finish

try {
  if (d.session) {
    replaceFile(join(hooks, "close.request"), "");
    await waitForExit(15_000);
  }
} finally {
  await stopDriver();
}
writeReport();
if (existsSync(join(hooks, "dialogs.log"))) writeReportFile(cfg.out, "dialogs.log", readFileSync(join(hooks, "dialogs.log")));
const outcome = runOutcome(steps, { strict: cfg.strict, mayBlock: MAY_BLOCK });
console.log(`\n${steps.filter((s) => s.status === "pass").length} passed, ${outcome.failed.length} failed, ${outcome.blocked.length} blocked, ${steps.filter((s) => s.status === "skipped").length} skipped. Report: ${join(cfg.out, "report.md")}`);
if (outcome.blockedFails.length) console.log(`Strict mode: the run fails because ${outcome.blockedFails.length} step(s) were blocked: ${outcome.blockedFails.join("; ")}`);
if (!env.QFO_E2E_KEEP) rmSync(work, { recursive: true, force: true });
process.exit(outcome.exitCode);
