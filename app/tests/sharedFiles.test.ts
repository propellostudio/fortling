import { test } from "node:test";
import assert from "node:assert/strict";
import { addPaths, entriesOf, moveEntry, removeEntry, setIncluded, sharedNames } from "../src/lib/sharedFiles.ts";

const two = addPaths([], ["/a", "/b"], "reference");

test("a path is listed once", () => {
  assert.deepEqual(addPaths(two, ["/b", " /c ", "", "/c"], "instructions"), [
    ...two,
    { path: "/c", kind: "instructions" },
  ]);
});

test("entries move and are removed", () => {
  assert.deepEqual(moveEntry(two, 1, -1).map((f) => f.path), ["/b", "/a"]);
  assert.equal(moveEntry(two, 0, -1), two);
  assert.deepEqual(removeEntry(two, 0).map((f) => f.path), ["/b"]);
});

test("moving passes over entries of the other kind", () => {
  const mixed = addPaths(addPaths(addPaths([], ["/i"], "instructions"), ["/r"], "reference"), ["/j"], "instructions");
  assert.deepEqual(moveEntry(mixed, 2, -1).map((f) => f.path), ["/j", "/r", "/i"]);
  assert.equal(moveEntry(mixed, 1, 1), mixed);
});

test("including a flagged file is per entry, and can be undone", () => {
  const on = setIncluded(two, 0, ".env", true);
  assert.deepEqual(on[0].include, [".env"]);
  assert.equal(on[1].include, undefined);
  assert.deepEqual(setIncluded(on, 0, ".env", false), two);
});

test("a report gives back the entries and the files to be shared", () => {
  const entry = {
    path: "/a",
    kind: "reference" as const,
    error: null,
    notes: [],
    files: [
      { path: "keys/", bytes: 0, flagged: "its name suggests credentials", shared: true },
      { path: "keys/a.md", bytes: 1, flagged: null, shared: true },
      { path: ".env", bytes: 1, flagged: "its name suggests credentials", shared: false },
    ],
  };
  assert.deepEqual(entriesOf({ entries: [entry] }), [{ path: "/a", kind: "reference" }]);
  assert.deepEqual(sharedNames(entry), ["keys/a.md"]);
});
