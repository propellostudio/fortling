import assert from "node:assert/strict";
import { test } from "node:test";
import { githubView } from "../src/lib/githubState.ts";

const status = { repository: "octo/demo", connected: true, stored: true };

test("an undeclared project is offered its own origin", () => {
  assert.deepEqual(githubView(null, "octo/demo", null), { kind: "offer", repository: "octo/demo" });
  assert.deepEqual(githubView(null, null, null), { kind: "noRemote" });
});

test("a declared repository is connected only with this person's token for it", () => {
  const connected = (s: typeof status | null) => {
    const v = githubView("Octo/Demo", "octo/demo", s);
    assert.equal(v.kind, "declared");
    return v.kind === "declared" && v.connected;
  };
  assert.equal(connected(status), true);
  assert.equal(connected(null), false);
  assert.equal(connected({ ...status, connected: false }), false);
  assert.equal(connected({ ...status, stored: false }), false);
  assert.equal(connected({ ...status, repository: "octo/other" }), false);
});

test("an origin that differs from agent.yaml is pointed out", () => {
  const v = githubView("octo/demo", "fork/demo", status);
  assert.deepEqual(v, { kind: "declared", repository: "octo/demo", connected: true, other: "fork/demo" });
});
