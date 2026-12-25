// What the transfer screen says in each phase, kept out of the component
// so it can be tested (findings Q7, Q9).
import { eta } from "./format";

export type Phase = "idle" | "running" | "paused" | "finished" | "failed" | "cancelled";

/** A transfer is under way (running or paused): no second one may start. */
export function isActive(phase: Phase): boolean {
  return phase === "running" || phase === "paused";
}

/** The page title. A stopped transfer never says "Sending". */
export function transferTitle(phase: Phase, dest: string): string {
  switch (phase) {
    case "running":
      return `Sending to ${dest}`;
    case "paused":
      return `Paused: sending to ${dest}`;
    case "finished":
      return `Sent to ${dest}`;
    case "failed":
      return `Transfer to ${dest} stopped`;
    case "cancelled":
      return `Transfer to ${dest} cancelled`;
    default:
      return "No transfer running";
  }
}

/** The "Time left" figure: only a running transfer has an estimate. */
export function timeLeftText(phase: Phase, seconds: number): string {
  switch (phase) {
    case "running":
      return eta(seconds);
    case "paused":
      return "Paused";
    case "finished":
      return "Done";
    default:
      return "—";
  }
}
