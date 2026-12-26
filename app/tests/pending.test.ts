import assert from "node:assert/strict";
import test from "node:test";
import { pendingNotice } from "../src/lib/pending.ts";

test("nothing pending, nothing shown", () => {
  assert.equal(pendingNotice({ pending: null, last_error: null }), null);
  assert.equal(pendingNotice({ pending: null, last_error: "proxy" }), null);
});

test("each reason says what to do", () => {
  const of = (reason: "needs-approval" | "needs-restart" | "invalid") =>
    pendingNotice({ pending: { reason, changes: [] }, last_error: "line 3" })!;
  assert.equal(of("needs-approval").action, "Review…");
  assert.equal(of("needs-restart").action, "Apply now");
  assert.equal(of("invalid").action, null);
  assert.match(of("invalid").text, /line 3/);
});
