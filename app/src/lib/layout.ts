// How the window is arranged: theme, side panel and keyboard shortcuts. The
// choices are kept per computer. Pure apart from the load/save/apply helpers,
// so it is unit-tested (tests/layout.test.ts).

export type Theme = "dark" | "light" | "system";

export interface Layout {
  theme: Theme;
  panelOpen: boolean;
  /** The side panel's share of the window's width. */
  panel: number;
}

export const DEFAULT_LAYOUT: Layout = { theme: "dark", panelOpen: true, panel: 0.4 };
const KEY = "fortling.layout";

export function parseLayout(text: string | null): Layout {
  let v: Partial<Layout> = {};
  try {
    v = JSON.parse(text ?? "{}") ?? {};
  } catch {
    // Unreadable: the defaults.
  }
  return {
    theme: v.theme === "light" || v.theme === "system" || v.theme === "dark" ? v.theme : DEFAULT_LAYOUT.theme,
    panelOpen: typeof v.panelOpen === "boolean" ? v.panelOpen : DEFAULT_LAYOUT.panelOpen,
    panel: typeof v.panel === "number" && v.panel > 0 && v.panel < 1 ? v.panel : DEFAULT_LAYOUT.panel,
  };
}

export function loadLayout(): Layout {
  try {
    return parseLayout(localStorage.getItem(KEY));
  } catch {
    return { ...DEFAULT_LAYOUT };
  }
}

export function saveLayout(layout: Layout) {
  try {
    localStorage.setItem(KEY, JSON.stringify(layout));
  } catch {
    // Not kept: the window still works.
  }
}

/** Sets `data-theme` on the document; returns what stops following the system. */
export function applyTheme(theme: Theme): () => void {
  const light = window.matchMedia("(prefers-color-scheme: light)");
  const set = () => {
    document.documentElement.dataset.theme = theme === "system" ? (light.matches ? "light" : "dark") : theme;
  };
  set();
  if (theme !== "system") return () => {};
  light.addEventListener("change", set);
  return () => light.removeEventListener("change", set);
}

/** The panel's share, leaving the panel 340px and the terminal 380px if both fit. */
export function clampPanel(share: number, width: number): number {
  const min = 340 / width;
  const max = Math.max(min, 1 - 380 / width);
  return Math.min(max, Math.max(min, share));
}

export type Shortcut = "palette" | "panel" | "preview" | "activity" | "access";

const KEYS: Record<Shortcut, { code: string; key: string }> = {
  palette: { code: "KeyP", key: "P" },
  panel: { code: "KeyB", key: "B" },
  preview: { code: "Digit1", key: "1" },
  activity: { code: "Digit2", key: "2" },
  access: { code: "Digit3", key: "3" },
};

// macOS takes ⇧⌘3 and ⇧⌘4 for screenshots, so its tab shortcuts have no ⇧.
// Elsewhere Ctrl alone belongs to the agent.
const shifted = (s: Shortcut, mac: boolean) => !mac || s === "palette" || s === "panel";

export function shortcut(
  e: Pick<KeyboardEvent, "code" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey">,
  mac: boolean,
): Shortcut | null {
  if (e.altKey || (mac ? !e.metaKey || e.ctrlKey : !e.ctrlKey || e.metaKey)) return null;
  const found = (Object.keys(KEYS) as Shortcut[]).find((s) => KEYS[s].code === e.code);
  return found && e.shiftKey === shifted(found, mac) ? found : null;
}

export function shortcutLabel(s: Shortcut, mac: boolean): string {
  const shift = shifted(s, mac);
  return mac ? `${shift ? "⇧" : ""}⌘${KEYS[s].key}` : `Ctrl+${shift ? "Shift+" : ""}${KEYS[s].key}`;
}
