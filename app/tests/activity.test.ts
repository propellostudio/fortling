import assert from "node:assert/strict";
import test from "node:test";
import { blockedHosts, entryText, entryType, groupEntries, searchGroups } from "../src/lib/activity.ts";
import type { LogEntry } from "../src/lib/backend.ts";

const at = (ts: number, fields: Record<string, unknown>): LogEntry => ({ ts, source: "egress", kind: "", ...fields });
const dns = (ts: number, name: string, allowed = true) =>
  at(ts, { kind: "dns", qtype: "A", name, allowed, ...(allowed ? {} : { rule: "default deny" }) });
const command = (ts: number, cmd: string) => at(ts, { kind: "command", source: "sandbox", cmd });

test("entries are typed by what happened", () => {
  assert.equal(entryType(dns(1, "a.com", false)), "blocked");
  assert.equal(entryType(at(1, { kind: "http", allowed: true, secrets: ["T"] })), "secret");
  assert.equal(entryType(at(1, { kind: "attach" })), "file");
  assert.equal(entryType(at(1, { kind: "warning" })), "warning");
});

test("requests for a host share a row until something else happens", () => {
  const groups = groupEntries([
    dns(1, "a.com."),
    dns(2, "b.com"),
    at(3, { kind: "tls", host: "a.com", allowed: true }),
    command(4, "npm test"),
    command(5, "npm test"),
    dns(6, "a.com"),
  ]);
  assert.deepEqual(
    groups.map((g) => [g.title, g.detail, g.entries.length, g.ts]),
    [
      ["a.com", "DNS · TLS", 2, 3],
      ["b.com", "DNS", 1, 2],
      ["npm test", "", 2, 5],
      ["a.com", "DNS", 1, 6],
    ],
  );
  assert.equal(new Set(groups.map((g) => g.key)).size, groups.length);
});

test("search looks at every entry in a row", () => {
  const groups = groupEntries([at(1, { kind: "http", method: "GET", host: "a.com", path: "/issues/12" }), command(2, "ls")]);
  assert.deepEqual(searchGroups(groups, "ISSUES").map((g) => g.title), ["a.com"]);
  assert.equal(searchGroups(groups, " ").length, 2);
  assert.equal(entryText(groups[1].entries[0]), "shell: ls");
});

test("blocked hosts skip the allowed, the ignored and what is not a host", () => {
  const entries = [
    dns(1, "fonts.example.com", false),
    dns(2, "fonts.example.com", false),
    dns(3, "bin.example.org", false),
    dns(4, "cdn.allowed.dev", false),
    dns(5, "ignored.dev", false),
    dns(6, "<img src=x>", false),
    dns(7, "ok.dev"),
  ];
  assert.deepEqual(
    blockedHosts(entries, ["*.allowed.dev"], new Set(["ignored.dev"])).map((h) => [h.host, h.count]),
    [
      ["bin.example.org", 1],
      ["fonts.example.com", 2],
    ],
  );
});
