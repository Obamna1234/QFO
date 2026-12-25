// What the transfer screen says in each phase, kept out of the component
// so it can be tested (findings Q7, Q9).
import type { CmdError, Issue, PlanSummary, TransferEnd, VerifyResult } from "./api";
import { eta, plural } from "./format";

export type Phase = "idle" | "running" | "paused" | "finished" | "failed" | "cancelled";

/** A transfer is under way (running or paused): no second one may start. */
/**
 * What a stopped transfer can offer besides Resume / Retry / Stop:
 * `skipIndex`, the file "Skip this file" takes out of the queue, and
 * `removeUnusable`, whether "Remove missing files from the queue" helps.
 * A file that is missing, changed, unusable (E101, E102, E115 with a file)
 * or no longer the one the user added (E107 with a file: replaced by a
 * link, finding C2-L2) gets both, so the transfer is never a dead end.
 */
export function stoppedActions(err: CmdError | null | undefined): { skipIndex: number | null; removeUnusable: boolean } {
  if (!err) return { skipIndex: null, removeUnusable: false };
  const withFile = err.index != null;
  const removeUnusable =
    err.code === "QFO-E101" || err.code === "QFO-E102" || ((err.code === "QFO-E115" || err.code === "QFO-E107") && withFile);
  const skipIndex = (removeUnusable || err.code === "QFO-E106") && withFile ? err.index! : null;
  return { skipIndex, removeUnusable };
}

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

/**
 * Warnings about other audio files in the destination folder: players play
 * a folder as a whole, so they mix those into the order (finding C1-M4).
 * `replacing`: the earlier QFO files will be replaced.
 */
export function mixWarnings(
  plan: Pick<PlanSummary, "earlier_files" | "other_audio_files">,
  replacing: boolean,
): Issue[] {
  const out: Issue[] = [];
  if (plan.earlier_files > 0 && !replacing) {
    out.push({
      severity: "warning",
      code: "QFO-E117",
      message: `${plural(plan.earlier_files, "file")} from an earlier QFO transfer will stay in this folder, and players will mix them into your order.`,
      fix: "Tick Replace to remove them once the new files are verified, or choose an empty folder.",
    });
  }
  if (plan.other_audio_files > 0) {
    out.push({
      severity: "warning",
      code: "QFO-E117",
      message: `${plural(plan.other_audio_files, "other audio file")} ${plan.other_audio_files === 1 ? "is" : "are"} in this folder; players will mix ${plan.other_audio_files === 1 ? "it" : "them"} into your order.`,
      fix: "To keep the order exact, choose an empty folder or make a new one.",
    });
  }
  return out;
}

/** How a finished transfer's files ended up, each counted once (C2-L4). */
export type EndCounts = Pick<TransferEnd, "copied" | "already_there" | "done_before" | "skipped">;

/** "0 copied now, 190 already there": copied now always, the others when there are any. */
export function countsText(c: EndCounts): string {
  const parts = [`${c.copied} copied now`];
  if (c.already_there) parts.push(`${c.already_there} already there`);
  if (c.done_before) parts.push(`${c.done_before} copied before the resume`);
  if (c.skipped) parts.push(`${c.skipped} skipped`);
  return parts.join(", ");
}

/**
 * The headline of a finished transfer. With the end's counts: when not
 * every file was copied by this run, it says where each one came from,
 * e.g. "All 190 tracks are on the drive: 0 copied now, 190 already there".
 */
export function finishedTitle(tracks: number, verify: VerifyResult | null | undefined, counts?: EndCounts | null): string {
  if (verify && !verify.ok) return "Copied, but the read-back found a problem";
  if (verify && verify.other_audio > 0)
    return `${tracks === 1 ? "Your track is" : `Your ${plural(tracks, "track")} are`} in order, but ${plural(verify.other_audio, "other file")} in this folder ${verify.other_audio === 1 ? "is" : "are"} mixed in`;
  if (counts && (counts.already_there || counts.done_before || counts.skipped)) {
    const on = counts.copied + counts.already_there + counts.done_before;
    const head = counts.skipped
      ? `${on} of ${plural(on + counts.skipped, "track")} are on the drive`
      : `All ${plural(on, "track")} ${on === 1 ? "is" : "are"} on the drive`;
    return `${head}: ${countsText(counts)}`;
  }
  const all = `All ${plural(tracks, "track")}`;
  return verify ? `${all} copied and verified in order` : `${all} copied in order`;
}
