// A Tauri command works only if it is registered in four places: the handler
// (lib.rs), the app manifest (build.rs), the main webview's capability, and
// the call in backend.ts. Missing one fails only at run time ("not allowed.
// Command not found"), so compare them here.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (p: string) => readFileSync(new URL(`../${p}`, import.meta.url), "utf8");
const section = (text: string, re: RegExp) => {
  const m = re.exec(text);
  assert.ok(m, `no match for ${re}`);
  return m[1];
};
const all = (text: string, re: RegExp) => [...new Set([...text.matchAll(re)].map((m) => m[1]))].sort();

const handler = all(section(read("src-tauri/src/lib.rs"), /generate_handler!\[([^\]]*)\]/), /(\w+)/g);

test("build.rs lists every command", () => {
  assert.ok(handler.length > 20);
  assert.deepEqual(all(section(read("src-tauri/build.rs"), /\.commands\(&\[([^\]]*)\]/), /"(\w+)"/g), handler);
});

test("the main webview may call every command", () => {
  const permissions: string[] = JSON.parse(read("src-tauri/capabilities/default.json")).permissions;
  const granted = permissions.filter((p) => p.startsWith("allow-")).map((p) => p.slice(6).replaceAll("-", "_"));
  assert.deepEqual(granted.sort(), handler);
});

test("the UI calls only commands that exist", () => {
  const called = all(read("src/lib/backend.ts"), /invoke(?:<.*?>)?\(\s*"(\w+)"/g);
  assert.ok(called.length > 20);
  assert.deepEqual(called.filter((c) => !handler.includes(c)), []);
});
