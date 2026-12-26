import assert from "node:assert/strict";
import test from "node:test";
import { isStale, type Loaded } from "../src/lib/reload.ts";

const at = (revision: number, live_reload = false) => ({ url: "http://s-1.localhost:7770/", revision, live_reload });

test("reloads on a new revision only, and leaves live reload alone", () => {
  const loaded: Loaded = new Map();
  assert.ok(!isStale(loaded, at(3)));
  assert.ok(!isStale(loaded, at(3)));
  assert.ok(isStale(loaded, at(4)));
  assert.ok(!isStale(loaded, at(5, true)));
  // Seen while it reloaded itself: not reloaded later for the same change.
  assert.ok(!isStale(loaded, at(5)));
});
