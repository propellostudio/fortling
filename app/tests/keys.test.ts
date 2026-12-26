import assert from "node:assert/strict";
import test from "node:test";
import { isShiftEnter, type Key } from "../src/lib/keys.ts";

const enter: Key = { key: "Enter", shiftKey: false, ctrlKey: false, altKey: false, metaKey: false, isComposing: false };

test("only Shift+Enter is a new line", () => {
  assert.ok(isShiftEnter({ ...enter, shiftKey: true }));
  assert.ok(!isShiftEnter(enter));
  for (const extra of ["ctrlKey", "altKey", "metaKey", "isComposing"] as const) {
    assert.ok(!isShiftEnter({ ...enter, shiftKey: true, [extra]: true }), extra);
  }
  assert.ok(!isShiftEnter({ ...enter, key: "a", shiftKey: true }));
});
