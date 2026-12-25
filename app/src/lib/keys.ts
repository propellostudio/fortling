// Keys xterm.js does not tell apart, encoded the way agent CLIs expect.

/** ESC CR (Alt+Enter): a new line in Claude Code's prompt, not a submit. */
export const NEWLINE = "\x1b\r";

export interface Key {
  key: string;
  shiftKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  isComposing: boolean;
}

/** Shift+Enter alone. xterm.js sends a plain CR for it, which submits. */
export function isShiftEnter(k: Key): boolean {
  return k.key === "Enter" && k.shiftKey && !k.ctrlKey && !k.altKey && !k.metaKey && !k.isComposing;
}
