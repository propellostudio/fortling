import assert from "node:assert/strict";
import test from "node:test";
import { agentLine, updatable } from "../src/lib/agentLine.ts";

const installed = { agent_version: "2.1.4", agent_cli: "installed", agent_pinned: false, image: "fortling-agent-claude-code:2.1.4" } as const;
const missing = { agent_version: null, agent_cli: "missing", agent_pinned: false, image: "rust:latest" } as const;
const own = { ...installed, agent_cli: "image", image: "ghcr.io/me/dev:1" } as const;

test("a missing CLI is named, not shown as signed in", () => {
  assert.equal(agentLine("Claude Code", missing, "Claude subscription"), "Claude Code is not installed in rust:latest");
});

test("the version and the sign-in", () => {
  assert.equal(agentLine("Claude Code", installed, "Claude subscription"), "Claude Code 2.1.4 · signed in with claude subscription");
  assert.equal(agentLine("Claude Code", installed, null), "Claude Code 2.1.4");
  assert.equal(agentLine("Claude Code", { ...installed, agent_pinned: true }, null), "Claude Code 2.1.4 (pinned)");
});

test("a CLI the image brings", () => {
  assert.equal(agentLine("Claude Code", own, null), "Claude Code 2.1.4 (from the image)");
  assert.equal(agentLine("Claude Code", { ...own, agent_pinned: true }, null), "Claude Code 2.1.4 (from the image)");
  assert.equal(agentLine("Claude Code", { ...own, agent_version: null }, null), "Claude Code (from the image, version unknown)");
});

test("a daemon that does not report where the CLI comes from", () => {
  const { agent_cli: _, ...old } = installed;
  assert.equal(agentLine("Claude Code", old, null), "Claude Code 2.1.4");
  assert.equal(agentLine("bash", { ...old, agent_version: null }, null), "bash");
  assert.ok(updatable(old));
});

test("updates are offered only for a CLI fortling installs and may change", () => {
  assert.ok(updatable(installed));
  for (const s of [missing, own, { ...installed, agent_pinned: true }]) assert.ok(!updatable(s));
});
