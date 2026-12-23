import { test } from "node:test";
import assert from "node:assert/strict";
import { duration, memory, presetLine, summarize } from "../src/lib/access.ts";

test("summarizes a standard starter", () => {
  const s = summarize({
    runtime: { isolation: "container", image: "base/node-24", resources: { cpus: 2, memory: "4Gi", timeout: "4h" } },
    workspace: { readonly: [], protected: [".git/hooks", ".git/config"] },
    network: { egress: { default: "deny", privateNetworks: "deny", allow: ["registry.npmjs.org"] } },
    secrets: { CLAUDE_CODE_OAUTH_TOKEN: { from: "keychain://fortling/x", hosts: ["api.anthropic.com"] } },
    preview: { ports: "auto" },
  });
  assert.equal(s.files, "This folder, read-write. 2 paths read-only.");
  assert.deepEqual(s.hosts, ["registry.npmjs.org", "api.anthropic.com"]);
  assert.equal(s.network, "Blocked, except 2 hosts.");
  assert.equal(s.localNetwork, false);
  assert.equal(s.machine, "Docker container, base/node-24, 2 CPUs, 4 GB, stops after 4 hours.");
  assert.deepEqual(s.secrets, [{ name: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"] }]);
});

test("open network, no hosts, no previews", () => {
  const s = summarize({ network: { egress: { default: "allow" } }, preview: { ports: [] } });
  assert.equal(s.network, "Open to the internet.");
  assert.equal(s.previews, "Off.");
  assert.equal(summarize({}).network, "Blocked entirely.");
});

test("a preset in one line", () => {
  const strict = { name: "strict", open: false, isolation: "gvisor", timeout: "2h" };
  assert.equal(presetLine(strict, true), "Reaches only the hosts you allow. gVisor sandbox. Stops after 2 hours.");
  assert.match(presetLine(strict, false), /Docker container, as macOS has no gVisor/);
  const open = { name: "open", open: true, isolation: "container", timeout: "8h" };
  assert.equal(presetLine(open, true), "Reaches any internet host. Docker container. Stops after 8 hours.");
});

test("units", () => {
  assert.equal(memory("512Mi"), "512 MB");
  assert.equal(memory("odd"), "odd");
  assert.equal(duration("1h"), "1 hour");
  assert.equal(duration("30m"), "30 minutes");
});
