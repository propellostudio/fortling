// Tests for the settings form model: `npm test` (node --test, no dependencies).
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  buildFields,
  collectChanges,
  initialDraft,
  keyOf,
  leaves,
  parse,
  signInSecrets,
  type Draft,
  type Field,
} from "../src/lib/settingsForm.ts";

const schema = JSON.parse(readFileSync(new URL("../../schema/agent.schema.json", import.meta.url), "utf8"));

const file = {
  version: 1,
  preset: "standard",
  agent: { name: "claude-code", command: ["claude"], env: { A: "1" } },
  runtime: { image: "base/node-24", resources: { cpus: 2, memory: "4Gi" } },
  network: { egress: { "allow+": ["github.com"] } },
  secrets: { NPM_TOKEN: { from: "keychain://fortling/npm", hosts: ["registry.npmjs.org"] } },
  preview: { ports: "auto" },
  profiles: { ci: { runtime: { isolation: "gvisor" } } },
};

const find = (fs: Field[], ...path: string[]) => {
  const f = leaves(fs).find((x) => x.key === keyOf(path));
  assert.ok(f, `no field ${path.join(".")}`);
  return f;
};

test("fields follow the schema", () => {
  const fs = buildFields(schema, file, null);
  assert.deepEqual(
    fs.map((f) => f.label),
    ["preset", "agent", "runtime", "workspace", "network", "secrets", "preview", "github"],
  );
  assert.equal(find(fs, "preset").kind, "enum");
  assert.deepEqual(find(fs, "runtime", "isolation").options, ["container", "gvisor"]);
  assert.equal(find(fs, "runtime", "isolation").value, undefined);
  assert.equal(find(fs, "runtime", "resources", "cpus").kind, "number");
  assert.equal(find(fs, "agent", "env").kind, "map");
  assert.equal(find(fs, "agent", "command").kind, "list");
  assert.equal(find(fs, "preview", "ports").kind, "ports");
  assert.equal(find(fs, "preview", "rewriteHost").kind, "bool");
  assert.equal(find(fs, "secrets", "NPM_TOKEN", "inject", "body").kind, "bool");
  // `allow+` only because the file uses it; the resolved pointer drops the `+`.
  const plus = find(fs, "network", "egress", "allow+");
  assert.equal(plus.ptr, "/network/egress/allow");
  assert.ok(find(fs, "network", "egress", "allow"));
  assert.ok(!leaves(fs).some((f) => f.key === keyOf(["workspace", "readonly+"])));
});

test("profile scope edits under profiles.<name>, resolved pointers without it", () => {
  const fs = buildFields(schema, file, "ci");
  const iso = find(fs, "profiles", "ci", "runtime", "isolation");
  assert.equal(iso.value, "gvisor");
  assert.equal(iso.ptr, "/runtime/isolation");
  assert.ok(!fs.some((f) => f.label === "preset"), "profiles cannot change the preset");
});

test("new dict entries appear once added", () => {
  const fs = buildFields(schema, file, null, { [keyOf(["secrets"])]: ["GH_TOKEN"] });
  assert.equal(find(fs, "secrets", "GH_TOKEN", "from").value, undefined);
});

test("parsing text per kind", () => {
  const fs = buildFields(schema, file, null);
  assert.deepEqual(parse(find(fs, "network", "egress", "allow"), " a.com\n\n*.b.org \n"), { value: ["a.com", "*.b.org"] });
  assert.ok("error" in parse(find(fs, "network", "egress", "allow"), "not a host!"));
  assert.deepEqual(parse(find(fs, "agent", "env"), "A=1\nB=x=y"), { value: { A: "1", B: "x=y" } });
  assert.ok("error" in parse(find(fs, "agent", "env"), "nope"));
  assert.deepEqual(parse(find(fs, "preview", "ports"), "3000, 5173"), { value: [3000, 5173] });
  assert.ok("error" in parse(find(fs, "preview", "ports"), "70000"));
  assert.ok("error" in parse(find(fs, "runtime", "resources", "memory"), "lots"));
  assert.deepEqual(parse(find(fs, "runtime", "resources", "cpus"), "1.5"), { value: 1.5 });
});

test("only changed fields become changes", () => {
  const fs = buildFields(schema, file, null);
  const drafts: Record<string, Draft> = {};
  for (const f of leaves(fs)) drafts[f.key] = initialDraft(f);
  assert.deepEqual(collectChanges(fs, drafts, new Set()).changes, []);

  drafts[keyOf(["runtime", "isolation"])] = { text: "gvisor", unset: false };
  drafts[keyOf(["runtime", "image"])] = { text: "", unset: true };
  drafts[keyOf(["agent", "env"])] = { text: "A=1\nB=2", unset: false };
  drafts[keyOf(["runtime", "resources", "memory"])] = { text: "lots", unset: false };
  const { changes, errors } = collectChanges(fs, drafts, new Set([keyOf(["secrets", "NPM_TOKEN"])]));
  assert.deepEqual(changes, [
    { path: ["agent", "env"], value: { A: "1", B: "2" } },
    { path: ["runtime", "isolation"], value: "gvisor" },
    { path: ["runtime", "image"], value: null },
    { path: ["secrets", "NPM_TOKEN"], value: null },
  ]);
  assert.deepEqual(Object.keys(errors), [keyOf(["runtime", "resources", "memory"])]);
});

test("signInSecrets lists only secrets the sign-in layer added", () => {
  const resolved = {
    value: {
      secrets: {
        NPM_TOKEN: { from: "keychain://fortling/npm", hosts: ["registry.npmjs.org"] },
        CLAUDE_CODE_OAUTH_TOKEN: { from: "keychain://fortling/claude-oauth-token", hosts: ["api.anthropic.com"] },
      },
    },
    origins: {
      "/secrets/NPM_TOKEN/from": { layer: { kind: "file" } },
      "/secrets/CLAUDE_CODE_OAUTH_TOKEN/from": { layer: { kind: "user" } },
      "/secrets/CLAUDE_CODE_OAUTH_TOKEN/hosts/0": { layer: { kind: "user" } },
    },
  };
  assert.deepEqual(signInSecrets(resolved), [
    { name: "CLAUDE_CODE_OAUTH_TOKEN", from: "keychain://fortling/claude-oauth-token", hosts: ["api.anthropic.com"] },
  ]);
  assert.deepEqual(signInSecrets(null), []);
  assert.deepEqual(signInSecrets({ value: {}, origins: {} }), []);
});
