// What a run of the end-to-end UI test adds up to, kept apart from the
// driver code so it can be tested (ui/src/lib/__tests__/e2e-lib.test.ts).

/**
 * Whether the run fails. A failed step always fails it. A BLOCKED step (it
 * could not run: a tool is missing, a step it needs failed) fails it too in
 * strict mode, unless the step is in `mayBlock`; CI and the release gate run
 * strict, so a run that checked less can never pass as green (finding P-M1).
 *
 * @param {{ step: string, status: string }[]} steps
 * @param {{ strict?: boolean, mayBlock?: string[] }} [options]
 */
export function runOutcome(steps, { strict = false, mayBlock = [] } = {}) {
  const failed = steps.filter((s) => s.status === "fail").map((s) => s.step);
  const blocked = steps.filter((s) => s.status === "blocked").map((s) => s.step);
  const counted = strict ? blocked.filter((name) => !mayBlock.includes(name)) : [];
  return { failed, blocked, blockedFails: counted, exitCode: failed.length || counted.length ? 1 : 0 };
}
