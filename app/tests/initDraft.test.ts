// Tests for the new-agent.yaml draft: `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { choose, customize, type InitChoices } from "../src/lib/initDraft.ts";

const base: InitChoices = {
  agent: "claude-code",
  preset: "standard",
  image: "base/node-24",
  allow: ["registry.npmjs.org"],
  github: false,
  changes: [],
};
const memory = { path: ["runtime", "resources", "memory"], value: "8Gi" };
const image = { path: ["runtime", "image"], value: "ghcr.io/me/dev:1" };
const allow = { path: ["network", "egress", "allow"], value: ["a.com"] };
const command = { path: ["agent", "command"], value: ["claude", "--verbose"] };
const env = { path: ["agent", "env"], value: { A: "1" } };

test("Customize adds its edits after the earlier ones", () => {
  const once = customize(base, [memory]);
  assert.deepEqual(once.changes, [memory]);
  const later = { path: memory.path, value: null };
  assert.deepEqual(customize(once, [later, image]).changes, [memory, later, image]);
  assert.deepEqual(base.changes, [], "the draft shown is not modified");
});

test("a choice in the dialog replaces Customize's edit of the same field, and only that", () => {
  const c = { ...base, changes: [memory, image, allow, command] };
  const byImage = choose(c, { image: "base/go-1.25" });
  assert.equal(byImage.image, "base/go-1.25");
  assert.deepEqual(byImage.changes, [memory, allow, command]);
  assert.deepEqual(choose(c, { allow: ["b.com"] }).changes, [memory, image, command]);
  assert.deepEqual(choose(c, { preset: "strict" }).changes, c.changes);
  const preset = { path: ["preset"], value: "open" };
  assert.deepEqual(choose({ ...base, changes: [preset, memory] }, { preset: "strict" }).changes, [memory]);
});

test("another agent starts from its own command, version and env", () => {
  const c = choose({ ...base, changes: [command, env, memory] }, { agent: "codex" });
  assert.equal(c.agent, "codex");
  assert.deepEqual(c.changes, [memory]);
});

test("the same name inside a profile is another field", () => {
  const inProfile = { path: ["profiles", "ci", "runtime", "image"], value: "base/go-1.25" };
  assert.deepEqual(choose({ ...base, changes: [inProfile] }, { image: "base/node-24" }).changes, [inProfile]);
});
