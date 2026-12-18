# Architecture

> Status: **M2**. The spec, driver interface, fake and Docker drivers, policy diff,
> daemon (socket API, reconcile, approvals, watcher, timeouts), CLI, egress proxy
> and secret broker exist. Everything marked *(planned)* is designed here but not
> built yet.

## Principles in one paragraph

`agent.yaml` in the repo is the only source of truth. A local daemon reconciles
it into sandboxes through a runtime-neutral driver interface. Sandboxes are secure
by default: egress is denied, only the workspace is mounted, and secrets never
enter. The CLI and the desktop app are both clients of the daemon and never hold
state the file does not.

## Layout

```
schema/agent.schema.json     Published JSON Schema (draft 2020-12)
crates/
  hostmatch/                 Host pattern matching (shared by spec checks and the proxy)
  spec/                      agentd-spec: parse, validate, merge+provenance, model, init
  driver/                    SandboxDriver trait, types, Registry, /proc/net/tcp parser;
                             no runtime libraries
  driver-fake/               In-memory driver for tests (records calls)
  driver-docker/             bollard-based driver, hardened containers, gVisor via runsc
  policy/                    Spec diff classified widen/tighten/neutral (approvals)
  api/                       Daemon API types + exec WebSocket protocol, session ids
  secrets/                   Secret references; keychain (macOS Keychain / Secret
                             Service) and env:// backends; placeholders
  proxy/                     agentd-proxy: allowlist DNS, SNI/Host routing, TLS
                             inspection for secret-bound hosts, substitution and
                             response scrubbing, control protocol (lib + binary)
  agentd/                    The binary + library:
    src/sandbox.rs           resolved spec → SandboxSpec (mount safety, isolation, network plan)
    src/egress.rs            session CA + trust bundle, placeholders, proxy config,
                             control connection, session log
    src/daemon.rs            sessions, up/approval, apply, watcher, timeout/drift tick
    src/server.rs            axum on the Unix socket; exec over WebSocket
    src/client.rs            CLI side of the API
    src/lifecycle.rs         up/status/stop/down/exec commands
app/                         Tauri 2 + Svelte 5 desktop app
  src/lib/backend.ts         The only module that talks to the host (IPC today,
                             daemon HTTP for the future web console)
  src-tauri/                 Tauri backend; uses agentd-spec, later a daemon client
images/proxy/Dockerfile      The proxy image (built locally, never pulled; D34)
testdata/                    Fixture repos (nextjs-sample, ...)
docs/                        DECISIONS, this file
```

Dependency rule: nothing above `driver` may depend on `bollard` or any other
runtime library. Only `agentd` wires `driver-docker` into the registry. The proxy
crate knows nothing about runtimes either: the driver only starts it and carries
its stdin/stdout.

## Egress and secrets (built, M2)

```
 sandbox (placeholders only)          proxy (agentd-proxy)                      internet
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
   events ─▶ <state>/logs/<id>.jsonl ─▶ agentd logs (M6: activity drawer)
```

Decisions: D29 (topology), D30 (secrets), D31 (CA), D32 (crypto), D33 (control
and log), D34 (image).

## The spec pipeline (built)

```
agent.yaml text
  └─ load::parse           YAML → serde_yaml_ng::Value → JSON (rejects duplicate keys, tags)
  └─ load::validate_value  JSON Schema (embedded copy of schema/agent.schema.json)
  └─ merge::resolve        preset → file → profile; `key+` appends; origins per field
  └─ ResolvedSpec          typed model + semantic checks + "weakened preset" warnings
```

`Resolved.origins` maps a JSON Pointer to a `FieldOrigin { layer, op, history }`
for every leaf, list and list element. `agentd resolve` and the app's bottom
panel render it.

## Daemon API (built)

HTTP/JSON and WebSocket on the Unix socket (0600, in a directory owned by the
user and not writable by others). See `crates/api/src/lib.rs` for the routes
and the exec protocol. `POST /v1/up` returns 409 with the list of changes and a
digest when the spec widens access. The client shows the changes, asks, and
resends the request with the digest (D19).

## Reconcile (built)

```
agentd up / file watcher ──▶ resolve spec ──▶ policy::diff(applied, new)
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
 │  agentd CLI ─┐                                                 │
 │              ├─ HTTP/JSON + WS over Unix socket ─▶ agentd daemon
 │  Tauri app ──┘                                   │  reconcile loop (notify on agent.yaml)
 │    main webview (IPC)                            │  driver registry → driver-docker
 │    preview webview (no IPC, own origin) ──▶ 127.0.0.1:7770  preview router (Host-based)
 └──────────────────────────────────────────────────┼─────────────┘
                                                    │ Docker Engine API
 ┌──────── per sandbox ───────────────────────────────────────────┐
 │  internal network (no route out)                               │
 │   sandbox container ── HTTP(S)_PROXY, DNS ──▶ proxy sidecar ───┼─▶ egress bridge ─▶ internet
 │   /workspace (rw), protected paths (ro),       allowlist, logs,│
 │   agent.yaml (ro), placeholders only           secret swap,    │
 │                                                 port streams   │
 └────────────────────────────────────────────────────────────────┘
```

- **Reconcile:** desired state (resolved spec) is compared with actual state
  (driver). CPU and memory are updated in place. Image, isolation, mount and
  network changes recreate the sandbox. The daemon enforces the timeout. Changes
  that widen access wait for approval (D11).
- **Egress (built):** the sandbox only reaches the sidecar. The sidecar decrypts
  TLS (using a per-sandbox CA) only for hosts that have a secret bound to them,
  and tunnels other allowed hosts after checking SNI. It logs every request. Real
  secret values reach it from the daemon over its stdin, held in memory only.
- **Preview:** listening ports are read from `/proc/net/tcp*` through the driver.
  The daemon opens streams through the sidecar's control port (sandboxes on
  internal networks cannot publish ports) and routes
  `<session>-<port>.localhost:7770` by Host, including WebSocket upgrades.
- **Session log:** JSONL per session. It records commands, file changes,
  `host-exec-file` events, network allow/block (with the rule that decided it) and
  secret substitutions (secret name and host, never the value).

## Testing

- `cargo test`: spec and CLI unit and integration tests, including the M0
  acceptance test (`crates/agentd/tests/init.rs`, using `testdata/nextjs-sample`).
- `npm run check && npm run build` in `app/`.
- `crates/agentd/tests/daemon.rs`: daemon core against the fake driver (approval,
  in-place vs recreate, watcher rules, timeouts, drift, persistence).
- `crates/proxy/tests/proxy.rs`: the proxy end to end in-process (real TLS both
  sides, recording upstreams): substitution only for bound hosts, scrubbing,
  tunnelling, blocking, Host/SNI mismatch, plain HTTP, opt-ins, DNS, live
  tightening, refused loopback/metadata addresses.
- `crates/agentd/tests/egress.rs`: the daemon's egress handling against the fake
  driver (placeholders, config pushes, missing secrets, live edits, proxy crash,
  daemon restart, log).
- `crates/agentd/tests/security.rs`: **the M2 security checks (release-blocking)**
  against Docker, runc and gVisor: no real key in the sandbox, example.com and
  non-allowed DNS fail by every path, nothing but the proxy is reachable, real key
  arrives only at the bound host, never leaks elsewhere, private ranges, log.
- `crates/agentd/tests/lifecycle.rs`: the M1 acceptance check through the real CLI
  and daemon processes, against the fake driver and (when reachable) Docker, plus
  the gVisor tier. `AGENTD_REQUIRE_DOCKER=1` / `AGENTD_REQUIRE_GVISOR=1` make
  missing runtimes fail instead of skip (D27).
