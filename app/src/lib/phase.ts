// How the app words a session that is not running.
import type { SessionStatus } from "./backend";

export function phaseLabel(phase: SessionStatus["phase"] | undefined): string {
  if (phase === "stopped") return "Stopped";
  if (phase === "expired") return "Time limit reached";
  return "Not started";
}

/** `5400` as "1h 30m". */
export function duration(secs: number): string {
  const units: [string, number][] = [["d", 86400], ["h", 3600], ["m", 60], ["s", 1]];
  const parts: string[] = [];
  for (const [unit, size] of units) {
    const n = Math.floor(secs / size);
    if (n) parts.push(`${n}${unit}`);
    secs -= n * size;
  }
  return parts.join(" ");
}
