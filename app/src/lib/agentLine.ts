// What the header says about the agent in a running sandbox.
import type { SessionStatus } from "./backend";

type Agent = Pick<SessionStatus, "agent_version" | "agent_cli" | "agent_pinned" | "image">;

/** `signIn`: the label of the stored credential, if there is one. */
export function agentLine(label: string, s: Agent, signIn: string | null): string {
  // The sign-in is beside the point when nothing can use it.
  if (s.agent_cli === "missing") return `${label} is not installed in ${s.image}`;
  let line = label;
  if (s.agent_version) line += ` ${s.agent_version}`;
  // agent.version applies only to a CLI fortling installs.
  if (s.agent_cli === "image") line += s.agent_version ? " (from the image)" : " (from the image, version unknown)";
  else if (s.agent_pinned) line += " (pinned)";
  return signIn ? `${line} · signed in with ${signIn.toLowerCase()}` : line;
}

/** Whether fortling can update the agent: not one the image brings, or a pinned one. */
export function updatable(s: Agent): boolean {
  return !!s.agent_version && !s.agent_pinned && s.agent_cli !== "image";
}
