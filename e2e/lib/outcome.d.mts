// Types for outcome.mjs (used by the vitest tests).
export interface StepResult {
  step: string;
  status: string;
}
export function runOutcome(
  steps: StepResult[],
  options?: { strict?: boolean; mayBlock?: string[] },
): { failed: string[]; blocked: string[]; blockedFails: string[]; exitCode: 0 | 1 };
export function wholeNumber(name: string, value: string | undefined, fallback: number): number;
export function privateNeedles(what: { paths?: string[]; names?: string[]; user?: string; home?: string }): string[];
export function leaksIn(text: string, needles: string[]): string[];
