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

/**
 * Whole numbers from the environment (QFO_SEED, QFO_ACTIONS, ...): the
 * default when unset or empty, otherwise digits only; anything else is an
 * error rather than a silent NaN (which became seed 0, finding P-L4).
 *
 * @param {string} name
 * @param {string | undefined} value
 * @param {number} fallback
 */
export function wholeNumber(name, value, fallback) {
  const v = (value ?? "").trim();
  if (v === "") return fallback;
  if (!/^[0-9]+$/.test(v) || !Number.isSafeInteger(Number(v))) {
    throw new Error(`${name} must be a whole number, not ${JSON.stringify(value)}`);
  }
  return Number(v);
}

/**
 * The private strings a copied log must not contain (finding P-L3): the
 * test's folders and the user's home folder in both slash forms, the user
 * name, the library's file names and folder names. Short names (which
 * could occur by chance) are left out.
 *
 * @param {{ paths?: string[], names?: string[], user?: string, home?: string }} what
 */
export function privateNeedles({ paths = [], names = [], user = "", home = "" }) {
  const out = new Set();
  for (const p of [...paths, home].filter(Boolean)) {
    const fwd = p.replace(/\\/g, "/");
    out.add(fwd);
    out.add(fwd.replace(/\//g, "\\"));
  }
  for (const n of names) if (n.length >= 5) out.add(n);
  if (user.length >= 3) out.add(user);
  return [...out];
}

/**
 * The needles found in `text`, compared without regard to case (Windows
 * and macOS paths are case-insensitive, so a differently cased path is
 * the same path).
 *
 * @param {string} text
 * @param {string[]} needles
 */
export function leaksIn(text, needles) {
  const t = text.toLowerCase();
  return needles.filter((n) => t.includes(n.toLowerCase()));
}
