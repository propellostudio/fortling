// The draft of a new agent.yaml: the dialog's choices, plus the edits made in
// Customize. The backend renders the file from these; the UI never sends YAML.
// Pure, so it is unit-tested (tests/initDraft.test.ts).
import type { FieldChange } from "./settingsForm";

export interface InitChoices {
  agent: string;
  preset: string;
  image: string;
  /** network.egress.allow */
  allow: string[];
  /** Name the repo's github.com repository under `github:`. */
  github: boolean;
  /** Customize's edits, applied in order after the choices above. */
  changes: FieldChange[];
}

/** What the dialog itself lets the person choose. */
export type InitChoice = Partial<Omit<InitChoices, "changes">>;

// The fields each choice decides. Another agent has its own command, version
// and env, so edits made for the previous one go too.
const decides: Record<keyof InitChoice, string[]> = {
  agent: ["agent"],
  preset: ["preset"],
  image: ["runtime", "image"],
  allow: ["network", "egress", "allow"],
  github: ["github", "repository"],
};

/** `choice` made in the dialog: it replaces Customize's edits of the same field. */
export function choose(c: InitChoices, choice: InitChoice): InitChoices {
  const paths = (Object.keys(choice) as (keyof InitChoice)[]).map((k) => decides[k]);
  const replaced = (e: FieldChange) => paths.some((p) => p.every((seg, i) => e.path[i] === seg));
  return { ...c, ...choice, changes: c.changes.filter((e) => !replaced(e)) };
}

/** Edits made in Customize, on top of the draft as it was shown there. */
export function customize(c: InitChoices, changes: FieldChange[]): InitChoices {
  return { ...c, changes: [...c.changes, ...changes] };
}
