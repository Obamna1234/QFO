// R11: the interface's local move (applyMove) must agree with the core's
// Queue::move_items. Both are checked against the same shared cases.
import { describe, expect, it } from "vitest";
import { applyMove } from "../reorder";
import text from "../../../../crates/qfo-core/tests/fixtures/reorder-cases.json?raw";

interface Case {
  note: string;
  n: number;
  selected: number[];
  to: number;
  expected: number[];
}

const { cases } = JSON.parse(text) as { cases: Case[] };

describe("reorder cases shared with the core (R11)", () => {
  it("has the cases", () => {
    expect(cases.length).toBeGreaterThanOrEqual(40);
  });
  it.each(cases.map((c, i) => [i, c] as const))("case %i", (_i, c) => {
    const order = Array.from({ length: c.n }, (_, i) => i);
    expect(applyMove(order, new Set(c.selected), c.to)).toEqual(c.expected);
  });
});
