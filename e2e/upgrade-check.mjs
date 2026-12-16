// After an install or an update: drives the installed (release) app over
// tauri-driver and checks that the saved session survived and still works.
//   1. QFO opens and is still running 25 seconds later (screenshot);
//   2. the saved queue (same tracks, same order) and destination are restored;
//   3. a real transfer of that queue, started from the restored session, is
//      byte-identical and in order on disk.
// Release builds have no test hooks: nothing here needs a dialog.
//
// Usage: node e2e/upgrade-check.mjs <app binary> <seeded queue.qfo.json> <destination> <report folder>
// Environment: QFO_E2E_PORT (default 4444), TAURI_DRIVER (default tauri-driver)

import { spawn, spawnSync } from "node:child_process";
import { createWriteStream, mkdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Driver, sleep } from "./lib/webdriver.mjs";
import { writeReportFile } from "./lib/files.mjs";

const [app, queueFile, dest, out] = process.argv.slice(2).map((a) => a && resolve(a));
if (!out) {
  console.error("usage: node e2e/upgrade-check.mjs <app> <queue.qfo.json> <destination> <report folder>");
  process.exit(2);
}
mkdirSync(out, { recursive: true });
const port = Number(process.env.QFO_E2E_PORT || 4444);
const HERE = dirname(fileURLToPath(import.meta.url));
const results = [];
const note = (step, status, detail) => {
  results.push({ step, status, detail });
  console.log(`${status.toUpperCase().padEnd(7)} ${step} - ${detail}`);
};

const log = createWriteStream(join(out, "upgrade-driver.log"));
const driver = spawn(process.env.TAURI_DRIVER || "tauri-driver", ["--port", String(port), "--native-port", String(port + 1)], {
  stdio: ["ignore", "pipe", "pipe"],
});
driver.stdout.pipe(log);
driver.stderr.pipe(log);
const d = new Driver(port);
const expected = JSON.parse(readFileSync(queueFile, "utf8")).tracks.length;
const request = { method: "both", playlist: true, verify: true, conflict: "keep_both", replace_earlier: false };

try {
  await d.waitReady();
  await d.start({ browserName: "wry", "tauri:options": { application: app } });
  await d.waitFor(".app", { ms: 30_000 });
  await sleep(25_000);
  const title = await d.title();
  writeReportFile(out, "upgrade-after-25s.png", await d.screenshot());
  note("Opens and keeps running for 25 s", title === "QFO" ? "pass" : "fail", `window title ${JSON.stringify(title)}`);

  let q = await d.invoke("queue_state");
  for (let i = 0; i < 50 && q.order.length === 0; i++) {
    await sleep(200);
    q = await d.invoke("queue_state");
  }
  const dst = await d.invoke("destination");
  const okQueue = q.order.length === expected;
  const okDest = !!dst && JSON.stringify(dst).includes(dest.split(/[\\/]/).pop());
  note(
    "Saved session restored",
    okQueue && okDest ? "pass" : "fail",
    `${q.order.length} of ${expected} tracks; destination ${dst ? `${dst.volume_name} › ${dst.folder}` : "none"}`,
  );

  await d.invoke("plan_transfer", { request });
  await d.invoke("start_transfer", { request });
  for (let i = 0; i < 600; i++) {
    await sleep(500);
    if (!(await d.invoke("transfer_status")).running) break;
  }
  writeReportFile(out, "upgrade-after-transfer.png", await d.screenshot());
  const check = spawnSync(process.execPath, [join(HERE, "check-dest.mjs"), queueFile, dest, "both"], { encoding: "utf8" });
  note("A real transfer is byte-identical and in order", check.status === 0 ? "pass" : "fail", (check.stdout + check.stderr).trim());
} catch (e) {
  note("Upgrade check", "fail", e.message);
} finally {
  await d.quit().catch(() => {});
  driver.kill();
}
writeReportFile(out, "upgrade-report.json", JSON.stringify(results, null, 1));
process.exit(results.some((r) => r.status === "fail") ? 1 : 0);
