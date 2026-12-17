# Architecture

> Status: **M1**. The spec, driver interface, fake and Docker drivers, policy diff,
> daemon (socket API, reconcile, approvals, watcher, timeouts) and CLI exist.
> Everything marked *(planned)* is designed here but not built yet.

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
  spec/                      agentd-spec: parse, validate, merge+provenance, model, init
  driver/                    SandboxDriver trait, types, Registry, /proc/net/tcp parser;
                             no runtime libraries
  driver-fake/               In-memory driver for tests (records calls)
  driver-docker/             bollard-based driver, hardened containers, gVisor via runsc
  policy/                    Spec diff classified widen/tighten/neutral (approvals);
                             egress decisions in M2
  api/                       Daemon API types + exec WebSocket protocol, session ids
  secrets/       (planned)   SecretSource: macOS Keychain, Secret Service, env://
  proxy/         (planned)   Egress proxy, secret broker, allowlist DNS
  agentd/                    The binary + library:
    src/sandbox.rs           resolved spec → SandboxSpec (mount safety, isolation choice)
    src/daemon.rs            sessions, up/approval, apply, watcher, timeout/drift tick
    src/server.rs            axum on the Unix socket; exec over WebSocket
    src/client.rs            CLI side of the API
    src/lifecycle.rs         up/status/stop/down/exec commands
app/                         Tauri 2 + Svelte 5 desktop app
  src/lib/backend.ts         The only module that talks to the host (IPC today,
                             daemon HTTP for the future web console)
  src-tauri/                 Tauri backend; uses agentd-spec, later a daemon client
testdata/                    Fixture repos (nextjs-sample, ...)
docs/                        DECISIONS, this file
```

Dependency rule: nothing above `driver` may depend on `bollard` or any other
runtime library. Only `agentd` wires `driver-docker` into the registry.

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
- **Egress:** the sandbox only reaches the sidecar. The sidecar decrypts TLS (MITM,
  using a per-sandbox CA) only for hosts that have a secret bound to them, and
  tunnels other allowed hosts after checking CONNECT and SNI. It logs every
  request. Real secret values reach it from the daemon over a control channel,
  held in memory only.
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
- `crates/agentd/tests/lifecycle.rs`: the M1 acceptance check through the real CLI
  and daemon processes, against the fake driver and (when reachable) Docker, plus
  the gVisor tier. `AGENTD_REQUIRE_DOCKER=1` / `AGENTD_REQUIRE_GVISOR=1` make
  missing runtimes fail instead of skip (D27).
