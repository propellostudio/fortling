import assert from "node:assert/strict";
import test from "node:test";
import { duration, phaseLabel } from "../src/lib/phase.ts";

test("an expired session says why it stopped", () => {
  assert.equal(phaseLabel("expired"), "Time limit reached");
  assert.equal(phaseLabel("stopped"), "Stopped");
  for (const p of ["missing", "unknown", undefined] as const) assert.equal(phaseLabel(p), "Not started");
});

test("durations", () => {
  assert.equal(duration(14400), "4h");
  assert.equal(duration(1800), "30m");
  assert.equal(duration(5400), "1h 30m");
  assert.equal(duration(86400), "1d");
  assert.equal(duration(45), "45s");
});
