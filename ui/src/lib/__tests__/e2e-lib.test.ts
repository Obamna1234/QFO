// The end-to-end runner's own logic (e2e/lib), tested here with vitest.
import { describe, expect, it } from "vitest";
import { leaksIn, privateNeedles, runOutcome, wholeNumber } from "../../../../e2e/lib/outcome.mjs";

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

describe("e2e settings (P-L4)", () => {
  it("rejects a seed that is not a whole number instead of using 0", () => {
    expect(wholeNumber("QFO_SEED", undefined, 7)).toBe(7);
    expect(wholeNumber("QFO_SEED", "", 7)).toBe(7);
    expect(wholeNumber("QFO_SEED", " 42 ", 7)).toBe(42);
    for (const bad of ["abc", "1e3", "-5", "4.2", "0x10", "99999999999999999999"]) {
      expect(() => wholeNumber("QFO_SEED", bad, 7)).toThrow(/QFO_SEED must be a whole number/);
    }
  });
});

describe("copied-log privacy check (P-L3)", () => {
  const needles = privateNeedles({
    paths: ["C:\\Users\\Bob\\AppData\\Local\\Temp\\qfo-e2e-1\\library"],
    names: ["Night Drive", "Moss.mp3", "CD1"],
    user: "Bob",
    home: "/home/bobby",
  });
  it("finds paths in either slash form and any case, names, user and home", () => {
    expect(leaksIn("scrubbed <folder> only", needles)).toEqual([]);
    expect(leaksIn("at c:/users/bob/appdata/local/temp/qfo-e2e-1/library/x", needles)).toContain(
      "C:/Users/Bob/AppData/Local/Temp/qfo-e2e-1/library",
    );
    expect(leaksIn("at C:\\Users\\Bob\\AppData\\Local\\Temp\\qfo-e2e-1\\library", needles)).toContain(
      "C:\\Users\\Bob\\AppData\\Local\\Temp\\qfo-e2e-1\\library",
    );
    expect(leaksIn("album night drive", needles)).toEqual(["Night Drive"]);
    expect(leaksIn("file Moss.mp3", needles)).toEqual(["Moss.mp3"]);
    expect(leaksIn("\\home\\bobby\\x", needles)).toContain("\\home\\bobby");
    expect(leaksIn("user bob", needles)).toEqual(["Bob"]);
    expect(needles).not.toContain("CD1"); // too short to be telling
  });
});
