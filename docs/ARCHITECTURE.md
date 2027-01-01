# Architecture

How fortling is built today. Codes like M2 are the milestones in
[MVP.md](MVP.md); codes like D29 are entries in [DECISIONS.md](DECISIONS.md).
What's next is in [ROADMAP.md](ROADMAP.md).

## Principles in one paragraph

`agent.yaml` in the repo is the only source of truth. A local daemon reconciles
it into sandboxes through a runtime-neutral driver interface. Sandboxes are secure
by default: egress is denied, only the workspace is mounted, and secrets never
enter. The CLI and the desktop app are both clients of the daemon and never hold
state the file does not.

## Layout

```
schema/agent.schema.json     Published JSON Schema (draft 2020-12)
catalog/agents.json          The built-in agent catalog (compiled into fortling)
crates/
  hostmatch/                 Host pattern matching (shared by spec checks and the proxy)
  catalog/                   fortling-catalog: the agent catalog (format, validation,
                             Ed25519 signatures, built-in + update + local; D51)
  spec/                      fortling-spec: parse, validate, merge+provenance, model, init
  driver/                    SandboxDriver trait, types, Registry, /proc/net/tcp parser;
                             no runtime libraries
  driver-fake/               In-memory driver for tests (records calls)
  driver-docker/             bollard-based driver, hardened containers, gVisor via runsc
  policy/                    Spec diff classified widen/tighten/neutral (approvals)
  api/                       Daemon API types, exec and agent-terminal WebSocket
                             protocols, session ids
  client/                    fortling-client: the socket client and paths, shared by
                             the CLI and the desktop app
  secrets/                   Secret references; keychain (macOS Keychain / Secret
                             Service) and env:// backends; placeholders
  proxy/                     fortling-proxy: allowlist DNS, SNI/Host routing, TLS
                             inspection for secret-bound hosts, substitution and
                             response scrubbing, control protocol (lib + binary)
  relay/                     fortling-relay: static, dependency-free stdin/stdout ⇄
                             sandbox-loopback TCP pipe, copied into sandboxes (D42)
  fortling/                  The binary + library:
    src/sandbox.rs           resolved spec → SandboxSpec (mount safety, isolation, network plan)
    src/egress.rs            session CA + trust bundle, placeholders, proxy config,
                             control connection, session log
    src/daemon.rs            sessions, up/approval, apply, watcher, timeout/drift tick
    src/server.rs            axum on the Unix socket; exec and agent terminal over WebSocket
    src/terminal.rs          the agent terminal: PTY exec, scrollback, attachments (D36)
    src/preview.rs           port selection, the Host-routed preview server on
                             127.0.0.1:7770, host rewrite, WebSocket pass-through (D43)
    src/lifecycle.rs         up/status/stop/down/exec/attach/logs commands
    src/fetch.rs             HTTPS GET for `fortling catalog update <url>`
    (clients start the daemon through crates/client/src/launch.rs; D71)
    src/helpers.rs           the helper image, made on first Start: from compiled-in
                             static binaries (releases) or from source (D66)
    build.rs                 compiles in the helper binaries named by
                             FORTLING_HELPER_BINARIES (scripts/build-helpers.sh)
    src/attach.rs            attachments: checks a client's archive, unpacks it in the
                             sandbox (D74)
    src/user_files.rs        the user's shared files and the note about fortling:
                             checks, copies, what is mounted where (D80)
    src/activity.rs          the session log: append/tail/categories, workspace
                             watchers, the in-sandbox command hook and collector
app/                         Tauri 2 + Svelte 5 desktop app
  src/lib/backend.ts         The only module that talks to the host (IPC today,
                             daemon HTTP for the future web console)
  src/lib/Terminal.svelte    xterm.js agent terminal (untrusted output; D38)
  src/lib/Header.svelte      the top bar: project, profile, agent with Start/Stop, window buttons
  src/lib/StatusBar.svelte   what the sandbox may reach and runs on
  src/lib/Palette.svelte     command and project palette
  src/lib/layout.ts          theme, side panel and shortcuts (D65)
  src/lib/Preview.svelte     preview tab: the dev server picker, the box the preview webview covers
  src/lib/Activity.svelte    activity tab: blocked hosts ("Allow"), the session log, filters, search
  src/lib/activity.ts        the log's wording and grouping
  src/lib/Settings.svelte    settings view: agent.yaml form per scope (base / profile), diff, save
  src/lib/SharedFiles.svelte Settings → Personal files; its list edits are in sharedFiles.ts
  src/lib/settingsForm.ts    the form's model: fields from the JSON Schema, text ⇄ values, changes
  tests/settingsForm.test.ts its tests (`npm test`, node --test)
  src-tauri/                 Tauri backend: a daemon client over the Unix socket;
                             commands allowlisted in build.rs + capabilities (D37)
    src/preview.rs           the IPC-less preview child webviews (D44)
    src/windows.rs           the windows and the project each shows (D73)
    src/clipboard.rs         the clipboard's image, for pasting screenshots (D74)
images/proxy/Dockerfile      The helper image: static proxy + relay on `scratch` (never pulled; D34, D66)
images/{node-24,python-3.13,go-1.25}/
                             The base images: toolchains only; the daemon builds them
                             and adds each agent's CLI as a layer (D46)
testdata/                    Fixture repos (nextjs-sample, ...); preview-ipc-probe/
                             (the M4 manual security check)
docs/                        MVP (principles, milestones), ROADMAP, DECISIONS, this file
```

Dependency rule: nothing above `driver` may depend on `bollard` or any other
runtime library. Only `fortling` wires `driver-docker` into the registry. The proxy
crate knows nothing about runtimes either: the driver only starts it and carries
its stdin/stdout.

## Egress and secrets

```
 sandbox (placeholders only)          proxy (fortling-proxy)                      internet
   resolv.conf → proxy ──DNS──▶  allowed name? A = proxy : NXDOMAIN
   connect name:443    ──TLS──▶  SNI allowed? ─no─▶ close (logged)
                                   │ yes, no secret bound ─▶ tunnel, not decrypted ──▶ host:443
                                   │ yes, secret bound ─▶ terminate (sandbox CA),
                                   │    Host == SNI, placeholders → values (headers;
                                   │    query/body opt-in), verify upstream ──────────▶ host:443
                                   │    response: values → placeholders
   connect name:80     ──HTTP─▶  Host allowed? forward, never substitute ───────────▶ host:80
                                 upstream IP loopback/link-local? refuse; private? per spec
 daemon ◀──JSON lines over attached stdin/stdout──▶ proxy: hello, config, ready, events
   events ─▶ <state>/logs/<id>.jsonl ─▶ fortling logs (M6: activity tab)
```

Decisions: D29 (topology), D30 (secrets), D31 (CA), D32 (crypto), D33 (control
and log), D34 (image).

## Agent terminal

```
 xterm.js ─Channel/commands─▶ Tauri backend ─┐
 fortling attach (CLI) ──────────────────────┼─ WS /v1/sessions/{id}/agent ─▶ daemon
                                             ┘   one AgentTerm per session:
                                                 256 KiB scrollback, fan-out, last resize wins
                                                     │ docker exec -t (sh wrapper → agent.command)
                                                     ▼
                                                 sandbox: claude in /workspace, placeholders only
```

The agent starts on first attach and outlives every window. It stays exited
until someone restarts it (D36).

Files for the agent (D74):

```
 app: pasted image (PNG), dropped paths ───┐
 fortling send <path>... ──────────────────┴─ tar ─▶ POST /v1/sessions/{id}/attachments
                                                      │ daemon: check, rebuild, exec `tar -x`
                                                      ▼
 path pasted into the terminal / printed ◀── /tmp/fortling-attachments/<time>/<name>
```

## Previews

```
 preview webview (child of each window, label "preview-<window>", incognito, no capability)
   │ http://<session>-<port>.localhost:7770/   (browsers resolve *.localhost to loopback)
   ▼
 daemon preview server 127.0.0.1:7770 ── Host → (session, port); unknown Host → 404
   │ port must be listening now (/proc/net/tcp*, 1 s cache) and allowed by preview.ports
   │ host rewrite (default on, per-preview toggle): Host/Origin/Referer → localhost:<port>,
   │ Location localhost:<port> → preview URL
   │ one upstream connection per browser connection; 101 → bidirectional copy (HMR)
   ▼
 driver.connect_port: docker exec -i /opt/fortling/fortling-relay <port>
   ▼
 sandbox loopback :<port>  (dev server; no published ports, works with network: none)
```

The pane in the main UI is an empty box; the host lays the preview webview over
it and moves it when the layout changes. "Open in browser" hands the validated
URL to the system browser, which reaches the same server (D42–D44).

## Images, agent CLIs and caches

```
 agent.yaml runtime.image: base/node-24        agent: { name: claude-code, version?: 2.1.4 }
   │                                                     │
   ▼ images.rs (Dockerfiles compiled in)                 ▼ version: pinned › agents.json › npm view
 fortling-base-node-24:<dockerfile hash>   ──FROM──▶  fortling-agent-claude-code:<ver>-node-24-<hash>
   built by the daemon via driver.build_image          npm install -g @anthropic-ai/claude-code@<ver>
                                                           │
 sandbox ◀────────────────────────────────────────────────┘
   /home/agent        ← volume <id>-home   (kept across down/up; down --purge removes)
   /var/cache/fortling  ← volume <id>-cache  (npm, pip, go mod/build, yarn)
```

`fortling agents update <agent>` / `POST /v1/agents/{name}/update` builds the
layer for the bases in use and records the version as the default. Sessions
switch at their next `up`. The session status carries `agent_version`, so the
app can offer "Update to X" and "Restart agent to use X" (D46–D48).

On an image outside the catalog, `up` probes it and, if the agent CLI is absent,
builds `fortling-custom-<agent>:<ver>-<hash>` on it, with the CLI and its own
Node under `/opt/fortling`. It then looks for `agent.command` in the running
sandbox (`agent_cli.rs`), and `agent_cli` in the session status says whether it
is `installed` by fortling, from the `image`, or `missing` (D78).

## Agent sign-in

```
 <state>/settings.json  { "auth": { "claude-code": "subscription" } }     (per user)
        │                                   keychain://fortling/claude-oauth-token
        ▼                                                ▲ stored by the daemon
 resolve_for(file, profile, settings)                    │ PUT /v1/auth/{agent}
   preset → file → profile → user layer:                 │ (app Connect / fortling auth connect)
     network.egress.allow+  [api.anthropic.com, platform.claude.com]
     secrets.CLAUDE_CODE_OAUTH_TOKEN { hosts: [api.anthropic.com] }  (unless the repo has its own)
        │
 approval: diff(last approved, repo-only spec)   runtime: the full spec
```

The proxy swaps the placeholder for the real value only on requests to
`api.anthropic.com`, as for any secret (D49, D50).

## The user's files and the fortling note

```
 <state>/settings.json  { "files": [{ "path": "/home/me/notes", "kind": "reference" }] }
        │ at each `up`: checked, copied
        ▼
 <state>/sessions/<id>/user/          mounted read-only at
   files/                             /mnt/ro/user
   instructions.md (note + own)       where the agent reads instructions
   docs/ (schema, README, this file)  /usr/share/fortling
```

`GET`/`PUT /v1/files` and `POST /v1/files/check` report what each entry would
share (D80).

## Agent catalog

```
 catalog/agents.json (compiled in, trusted)
   └─ replaced by <state>/catalog/update.json   if signed by a trusted key and serial is higher
        └─ plus <state>/catalog/local.json        whole agents, the user's own
             = effective catalog  ── read afresh by: fortling init · images (npm, bin)
                                                     · sign-in user layer · GET /v1/auth · the app
 fortling catalog update <file|url>: verify → validate → serial newer? → one atomic write
```

Each agent: `label`, `command`, `env` (for `init`), `npm`, `bin` (the CLI
layer), `egress` (start-up hosts, no credential), `credentials[]` (`id`,
`env`, `keychain`, `hosts`, ...). A credential host not in the built-in
catalog is held until the user approves it for that keychain item: the secret
is bound to approved hosts only, and `up` asks (D51–D53, docs/CATALOG.md).

## Session log and activity tab

```
 proxy events (dns/tls/http, secret names) ──────────────┐ source egress
 daemon: fortling exec, agent started/exited ────────────┤ source fortling
 host watcher on the workspace (1 s batches) ────────────┤ source workspace
 bash in sandbox → BASH_ENV hook → /tmp/.fortling-commands
                                                         │
    └─ daemon collects every 2 s (sh script via exec) ───┤ source sandbox (untrusted)
                                                         ▼
                         <state>/logs/<id>.jsonl  ── GET /v1/sessions/{id}/log?tail&type
                                                         │
             fortling logs [--type …]          app: Activity tab (polls 2 s, filters)
                                                         │ blocked request: "Allow this host"
                     spec::edit::allow_host (text edit, verified) → diff → write if unchanged
                                                         │ widening → approval at up / Start
```

(D54–D56.)

## The spec pipeline

```
agent.yaml text
  └─ load::parse           YAML → serde_yaml_ng::Value → JSON (rejects duplicate keys, tags)
  └─ load::validate_value  JSON Schema (embedded copy of schema/agent.schema.json)
  └─ merge::resolve        preset → file → profile; `key+` appends; origins per field
  └─ ResolvedSpec          typed model + semantic checks + "weakened preset" warnings
```

`Resolved.origins` maps a JSON Pointer to a `FieldOrigin { layer, op, history }`
for every leaf, list and list element. `fortling resolve` and the app's Settings
view render it.

## Daemon API

HTTP/JSON and WebSocket on the Unix socket (0600, in a directory owned by the
user and not writable by others). See `crates/api/src/lib.rs` for the routes
and the exec protocol. `POST /v1/up` returns 409 with the list of changes and a
digest when the spec widens access. The client shows the changes, asks, and
resends the request with the digest (D19).

## Reconcile

```
fortling up / file watcher ──▶ resolve spec ──▶ policy::diff(applied, new)
                                   │ widen? ──▶ hold (needs approval)
                                   ▼
                         sandbox::build ──▶ SandboxSpec + create-digest label
                                   ▼
                     apply: none → create+start
                            digest differs → destroy+create+start
                            resources differ → update in place
                            stopped → start
tick (10s): timeout → stop (expired); missing/stopped while desired → apply
```

## Processes

```
 ┌───────────── host ─────────────────────────────────────────────┐
 │  fortling CLI ─┐                                               │
 │                ├─ HTTP/JSON + WS over Unix socket ─▶ fortling daemon
 │  Tauri app ────┘                                 │  reconcile loop (notify on agent.yaml)
 │    UI webview per window (IPC)                   │  driver registry → driver-docker
 │    preview webviews (no IPC, own origin) ─▶ 127.0.0.1:7770  preview router (Host-based)
 └──────────────────────────────────────────────────┼─────────────┘
                                                    │ Docker Engine API
 ┌──────── per sandbox ───────────────────────────────────────────┐
 │  internal network (no route out)                               │
 │   sandbox container ── DNS, :80, :443 ──────▶ proxy sidecar ───┼─▶ egress bridge ─▶ internet
 │   /workspace (rw), protected paths (ro),       allowlist, logs,│
 │   agent.yaml (ro), placeholders only,          secret swap     │
 │   /opt/fortling/fortling-relay (root, ro) ◀── docker exec per preview connection
 └────────────────────────────────────────────────────────────────┘
```

- **Reconcile:** desired state (resolved spec) is compared with actual state
  (driver). CPU and memory are updated in place. Image, isolation, mount and
  network changes recreate the sandbox. The daemon enforces the timeout. Changes
  that widen access wait for approval (D11).
- **Egress:** the sandbox only reaches the sidecar. The sidecar decrypts
  TLS (using a per-sandbox CA) only for hosts that have a secret bound to them,
  and tunnels other allowed hosts after checking SNI. It logs every request. Real
  secret values reach it from the daemon over its stdin, held in memory only.
- **Preview:** listening ports are read from `/proc/net/tcp*` through the
  driver. Each browser connection becomes one `docker exec` of the in-sandbox
  relay (sandboxes publish no ports, and many have no network at all; D42). The
  daemon routes `<session>-<port>.localhost:7770` by Host, including WebSocket
  upgrades.
- **Session log:** JSONL per session. It records commands, file changes,
  `host-exec-file` events, network allow/block (with the rule that decided it) and
  secret substitutions (secret name and host, never the value).

## Testing

- `cargo test`: spec and CLI unit and integration tests, including the M0
  acceptance test (`crates/fortling/tests/init.rs`, using `testdata/nextjs-sample`).
- `npm run check && npm run build` in `app/`.
- `crates/fortling/tests/daemon.rs`: daemon core against the fake driver (approval,
  in-place vs recreate, watcher rules, timeouts, drift, persistence).
- `crates/proxy/tests/proxy.rs`: the proxy end to end in-process (real TLS both
  sides, recording upstreams): substitution only for bound hosts, scrubbing,
  tunnelling, blocking, Host/SNI mismatch, plain HTTP, opt-ins, DNS, live
  tightening, refused loopback/metadata addresses.
- `crates/fortling/tests/helper.rs`: Start makes the helper image once, only
  when a session needs the proxy or previews, for the engine's architecture (D66).
- `crates/fortling/tests/egress.rs`: the daemon's egress handling against the fake
  driver (placeholders, config pushes, missing secrets, live edits, proxy crash,
  daemon restart, log).
- `crates/fortling/tests/security.rs`: **the M2 security checks (release-blocking)**
  against Docker, runc and gVisor: no real key in the sandbox, example.com and
  non-allowed DNS fail by every path, nothing but the proxy is reachable, real key
  arrives only at the bound host, never leaks elsewhere, private ranges, log.
- `crates/fortling/tests/terminal.rs`: the agent terminal over the real socket
  against the fake driver (lazy start, shared attach, replay, detach, exit and
  restart, errors).
- `crates/fortling/tests/agent.rs`: **M3 acceptance** against Docker, runc and
  gVisor: a real PTY that follows resizes, agent writes in /workspace appear on
  the host as the user, detach/reattach, exit/restart, and Claude Code starting
  from base/node-24.
- `crates/fortling/tests/user_files.rs`: shared files against the fake driver:
  copied at `up` only, the sandbox kept. The Docker check that the agent's home
  stays writable around the mounted note is in `agent.rs`.
- `crates/fortling/tests/preview.rs`: previews against the fake driver with a real
  HTTP/WebSocket server (rewrite on/off, redirects, keep-alive reuse, WebSockets,
  unknown hosts and ports, explicit port lists, stopped sandboxes).
- `crates/fortling/tests/preview_docker.rs`: **M4 acceptance** against Docker, runc
  and gVisor: a dev server the agent starts on the sandbox's loopback is listed
  without config and served (HTTP, redirects, WebSocket echo, toggle); the relay
  is root-owned and not writable by the agent.
- `testdata/preview-ipc-probe/`: the manual M4 security check in the desktop app.
- `scripts/test-vm/check-app.sh`: clippy and tests for the Tauri backend in a
  throwaway Linux build container on the test VM.
- `crates/catalog` unit tests and `crates/fortling/tests/catalog.rs`: **M5.6**
  against the fake driver: a signed update adds an agent (CLI layer, sign-in)
  and a start-up host; a new credential host waits for approval at `up`; a
  tampered, foreign-key or older catalog is refused and the last good one
  stays; an installed file edited on disk is ignored with a warning.
- `crates/fortling/tests/activity.rs`: **M6** against the fake driver: every
  log category (exec, agent start/exit, collected shell commands, workspace
  files, blocked/allowed requests, secret names), and "allow this host" as a
  one-line edit applied after approval. `crates/spec/src/edit.rs` covers the
  edit on block, flow, empty and missing lists.
- `crates/spec/src/settings.rs`: **M7** comment-preserving field edits: scalars
  keep their line and comment, block lists keep the items that stay, commented
  template lines are uncommented in place, flow sections become blocks; every
  schema field set and removed on three file layouts, each result re-parsed
  and compared. `app/tests/settingsForm.test.ts`: the generated form (fields
  per schema type, profile scope, `+` keys, parsing, change collection).
- `crates/fortling/tests/activity_docker.rs`: **M6 acceptance** against Docker,
  runc and gVisor: a real `bash -c` in the sandbox shows up as exec + shell
  command + file + blocked + allowed request; `fortling allow` writes exactly
  one line, `up` asks, and the host is reachable after approval.
- `crates/fortling/tests/lifecycle.rs`: the M1 acceptance check through the real CLI
  and daemon processes, against the fake driver and (when reachable) Docker, plus
  the gVisor tier. `FORTLING_REQUIRE_DOCKER=1` / `FORTLING_REQUIRE_GVISOR=1` make
  missing runtimes fail instead of skip (D27).
