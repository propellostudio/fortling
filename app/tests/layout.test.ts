import assert from "node:assert/strict";
import test from "node:test";
import { clampPanel, DEFAULT_LAYOUT, parseLayout, shortcut, shortcutLabel } from "../src/lib/layout.ts";

test("a saved layout is read back, and anything else gives the defaults", () => {
  const saved = { theme: "light", panelOpen: false, panel: 0.5 } as const;
  assert.deepEqual(parseLayout(JSON.stringify(saved)), saved);
  for (const bad of [null, "", "nonsense", "null", '{"theme":"pink","panel":7,"panelOpen":"yes"}']) {
    assert.deepEqual(parseLayout(bad), DEFAULT_LAYOUT);
  }
});

test("neither pane is squeezed away", () => {
  assert.equal(clampPanel(0.4, 1280), 0.4);
  assert.equal(clampPanel(0.01, 1000), 0.34);
  assert.equal(clampPanel(0.99, 1000), 0.62);
  // Too narrow for both: the panel keeps its minimum.
  assert.equal(clampPanel(0.9, 680), 0.5);
});

const key = (code: string, mods: Partial<Record<"metaKey" | "ctrlKey" | "shiftKey" | "altKey", boolean>>) => ({
  code,
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...mods,
});

test("shortcuts leave the agent's keys alone", () => {
  assert.equal(shortcut(key("KeyP", { metaKey: true, shiftKey: true }), true), "palette");
  assert.equal(shortcut(key("Digit3", { metaKey: true }), true), "access");
  assert.equal(shortcut(key("Digit3", { metaKey: true, shiftKey: true }), true), null);
  assert.equal(shortcut(key("Digit1", { ctrlKey: true, shiftKey: true }), false), "preview");
  assert.equal(shortcut(key("KeyB", { ctrlKey: true }), false), null);
  assert.equal(shortcut(key("KeyP", { ctrlKey: true }), true), null);
  assert.equal(shortcut(key("KeyC", { ctrlKey: true, shiftKey: true }), false), null);
  assert.equal(shortcut(key("KeyP", { ctrlKey: true, shiftKey: true, altKey: true }), false), null);
});

test("shortcut labels", () => {
  assert.equal(shortcutLabel("panel", true), "⇧⌘B");
  assert.equal(shortcutLabel("activity", true), "⌘2");
  assert.equal(shortcutLabel("activity", false), "Ctrl+Shift+2");
});
