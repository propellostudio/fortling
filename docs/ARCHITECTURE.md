# Architecture

> Status: **M0**. The spec crate, `agentd` CLI (spec commands) and the app shell
> exist. Everything marked *(planned)* is designed here but not built yet.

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
  driver/        (planned)   SandboxDriver trait + types; no runtime libraries
  driver-fake/   (planned)   In-memory driver for tests
  driver-docker/ (planned)   bollard-based driver; gVisor tier via runsc
  policy/        (planned)   Egress decisions, secret↔host binding, block reasons
  secrets/       (planned)   SecretSource: macOS Keychain, Secret Service, env://
  proxy/         (planned)   Egress proxy, secret broker, allowlist DNS
  api/           (planned)   Daemon API types shared by CLI, daemon, Tauri
  agentd/                    The binary: CLI today; `daemon` and `proxy` modes later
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

## Processes *(planned from M1)*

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
- Docker and gVisor suites *(M1+)* skip without an engine and run against the
  dedicated VM (D17).
