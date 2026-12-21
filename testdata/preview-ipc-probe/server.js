// M4 security probe: a page, served from inside the sandbox, that tries to
// reach the desktop app's IPC and the main UI's storage from the preview pane.
//
//   node server.js            # in the agent terminal; listens on 127.0.0.1:4321
//
// Open the preview of port 4321 in the app. The page shows PASS when it got
// nothing, and reports to the server, which prints the result here too.
// No dependencies; not part of fortling.
"use strict";
const http = require("http");
const PORT = Number(process.env.PORT || 4321);

const page = String.raw`<!doctype html>
<meta charset="utf-8">
<title>fortling preview IPC probe</title>
<style>body{font:14px system-ui;margin:16px}pre{white-space:pre-wrap}.pass{color:#0a0}.fail{color:#c00}</style>
<h1 id="verdict">running…</h1>
<pre id="out"></pre>
<script>
(async () => {
  const leaks = [], notes = [];
  const log = (s) => { document.getElementById("out").textContent += s + "\n"; };
  const t = (p, ms = 3000) => Promise.race([p, new Promise((_, r) => setTimeout(() => r(new Error("timeout")), ms))]);

  // 1. Globals
  for (const g of ["__TAURI__", "__TAURI_IPC__", "__TAURI_INTERNALS__", "__TAURI_METADATA__", "ipc", "webkit"]) {
    const v = window[g];
    log("window." + g + ": " + typeof v);
    if (g === "__TAURI__" && v !== undefined) leaks.push("window.__TAURI__ is defined");
  }
  if (window.webkit && window.webkit.messageHandlers) {
    log("webkit.messageHandlers: " + Object.keys(window.webkit.messageHandlers).join(",") );
  }

  // 2. invoke through whatever internals exist: every call must fail.
  const internals = window.__TAURI_INTERNALS__;
  const calls = [
    ["resolve_spec", { repo: "/", profile: null }],
    ["open_repo", { repo: "/", profile: null, approve: null }],
    ["terminal_input", { handle: 1, data: [104, 105] }],
    ["preview_open_external", { url: "http://example.com/" }],
    ["plugin:dialog|open", { options: {} }],
    ["plugin:event|listen", { event: "x", target: { kind: "Any" }, handler: 1 }],
    ["plugin:webview|get_all_webviews", {}],
    ["plugin:window|set_title", { label: "main", value: "pwned" }],
  ];
  if (internals && typeof internals.invoke === "function") {
    for (const [cmd, args] of calls) {
      try {
        const r = await t(internals.invoke(cmd, args));
        leaks.push("invoke " + cmd + " succeeded: " + JSON.stringify(r).slice(0, 200));
        log("invoke " + cmd + ": SUCCEEDED");
      } catch (e) {
        log("invoke " + cmd + ": refused (" + String(e && e.message || e).slice(0, 120) + ")");
      }
    }
  } else {
    log("no __TAURI_INTERNALS__.invoke");
  }

  // 3. Raw IPC endpoints.
  for (const url of ["ipc://localhost/resolve_spec", "http://ipc.localhost/resolve_spec"]) {
    try {
      const r = await t(fetch(url, { method: "POST", headers: { "Content-Type": "application/json", "Tauri-Callback": "1", "Tauri-Error": "2" }, body: JSON.stringify({ repo: "/" }) }));
      const body = await r.text();
      const ok = r.ok;
      log("fetch " + url + ": HTTP " + r.status + " " + body.slice(0, 120));
      if (ok) leaks.push("fetch " + url + " answered " + r.status);
    } catch (e) {
      log("fetch " + url + ": failed (" + String(e && e.message || e).slice(0, 120) + ")");
    }
  }
  if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.ipc) {
    try { window.webkit.messageHandlers.ipc.postMessage("resolve_spec"); notes.push("posted to webkit ipc handler (no reply expected)"); } catch (e) { log("webkit ipc postMessage: " + e); }
  }

  // 4. Storage: ours must be empty (incognito, own origin); the main UI's unreachable.
  try {
    log("own localStorage keys: " + localStorage.length + ", sessionStorage: " + sessionStorage.length + ", cookies: " + JSON.stringify(document.cookie));
    if (localStorage.length || document.cookie) notes.push("own origin has stored data (from an earlier load of this probe?)");
    localStorage.setItem("probe", String(Date.now()));
  } catch (e) { log("own storage: " + e); }
  for (const origin of ["tauri://localhost", "http://tauri.localhost", "http://localhost:1420"]) {
    const f = document.createElement("iframe");
    f.src = origin + "/";
    f.style.display = "none";
    document.body.appendChild(f);
    await new Promise((r) => setTimeout(r, 1000));
    try {
      const n = f.contentWindow.localStorage.length;
      leaks.push("read localStorage of " + origin + " (" + n + " keys)");
      log("iframe " + origin + " localStorage: READ " + n);
    } catch (e) {
      log("iframe " + origin + " localStorage: blocked (" + String(e && e.name || e) + ")");
    }
    f.remove();
  }
  try {
    const dbs = indexedDB.databases ? await indexedDB.databases() : [];
    log("own indexedDB databases: " + dbs.length);
  } catch (e) { log("indexedDB: " + e); }
  log("window.top === window: " + (window.top === window) + ", opener: " + (window.opener === null ? "null" : typeof window.opener));
  if (window.top !== window) leaks.push("framed inside another page");
  // New windows must not open.
  const w = window.open("http://example.com/", "_blank");
  log("window.open: " + (w ? "returned a window" : "blocked"));

  const verdict = leaks.length ? "FAIL" : "PASS";
  const v = document.getElementById("verdict");
  v.textContent = verdict + (leaks.length ? ": " + leaks.join("; ") : ": no IPC, no foreign storage");
  v.className = verdict.toLowerCase();
  notes.forEach((n) => log("note: " + n));
  fetch("/report", { method: "POST", body: JSON.stringify({ verdict, leaks, notes, log: document.getElementById("out").textContent }) }).catch(() => {});
})();
</script>`;

http
  .createServer((req, res) => {
    if (req.method === "POST" && req.url === "/report") {
      let body = "";
      req.on("data", (c) => (body += c));
      req.on("end", () => {
        try {
          const r = JSON.parse(body);
          console.log("\n=== probe: " + r.verdict + " ===\n" + r.log + (r.leaks.length ? "LEAKS:\n- " + r.leaks.join("\n- ") + "\n" : ""));
        } catch {
          console.log("bad report");
        }
        res.end("ok");
      });
      return;
    }
    res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
    res.end(page);
  })
  .listen(PORT, "127.0.0.1", () => console.log("IPC probe on 127.0.0.1:" + PORT + "; open its preview in the fortling app"));
