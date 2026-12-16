// The end-to-end runner's own logic (e2e/lib), tested here with vitest.
import { describe, expect, it } from "vitest";
import { runOutcome } from "../../../../e2e/lib/outcome.mjs";

describe("e2e run outcome (P-M1)", () => {
  const steps = [
    { step: "Launch QFO", status: "pass" },
    { step: "Preview the log and copy it", status: "blocked" },
    { step: "Auto-sort", status: "skipped" },
  ];
  it("a blocked step fails a strict run, so the release gate cannot accept it", () => {
    expect(runOutcome(steps, { strict: true }).exitCode).toBe(1);
    expect(runOutcome(steps, { strict: true }).blockedFails).toEqual(["Preview the log and copy it"]);
    expect(runOutcome(steps).exitCode).toBe(0); // a local run reports it but passes
  });
  it("only an explicitly allowed step may be blocked in a strict run", () => {
    expect(runOutcome(steps, { strict: true, mayBlock: ["Preview the log and copy it"] }).exitCode).toBe(0);
    expect(runOutcome([...steps, { step: "x", status: "fail" }], { strict: true, mayBlock: ["Preview the log and copy it"] }).exitCode).toBe(1);
  });
});
