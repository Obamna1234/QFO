// Types for outcome.mjs (used by the vitest tests).
export interface StepResult {
  step: string;
  status: string;
}
export function runOutcome(
  steps: StepResult[],
  options?: { strict?: boolean; mayBlock?: string[] },
): { failed: string[]; blocked: string[]; blockedFails: string[]; exitCode: 0 | 1 };
