// agent.yaml edits the daemon has not applied to a running session.
import type { SessionStatus } from "./backend";

export interface PendingNotice {
  text: string;
  /** The button that runs `up`; none when the file has to be fixed first. */
  action: string | null;
}

export function pendingNotice(s: Pick<SessionStatus, "pending" | "last_error">): PendingNotice | null {
  switch (s.pending?.reason) {
    case "needs-approval":
      return { text: "agent.yaml asks for more access than you approved.", action: "Review…" };
    case "needs-restart":
      return { text: "agent.yaml changed. Applying it restarts the agent.", action: "Apply now" };
    case "invalid":
      return { text: `agent.yaml is not applied: ${s.last_error ?? "it is not valid"}`, action: null };
    default:
      return null;
  }
}
