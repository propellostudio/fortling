# The MVP: principles, scope and milestones

This project runs AI coding agents (Claude Code, Codex, Gemini CLI, opencode) in
sandboxes on the developer's own machine, with security best practices
enforced by default. Think "Docker Desktop + Kubernetes, for coding agents": a
declarative spec (`agent.yaml`) in the repo, a local daemon that reconciles it,
pluggable sandbox runtimes underneath, and a desktop app on top.

This document is the plan the MVP was built from: the principles it must keep,
what the spec must express, and each milestone with its acceptance checks.
Where the build departed from it, [DECISIONS.md](DECISIONS.md) says why.

## Product principles

- **The spec is the source of truth.** `agent.yaml` in the repo defines everything. The CLI and desktop app both read and write it, and never hold state the file doesn't. UI edits write to the file; hand or agent edits to the file show up in the UI.
- **Secure by default, opt out explicitly.** Default-deny network egress, no real secrets inside the sandbox, only the workspace mounted.
- **Agent-neutral.** We host the user's chosen agent; we do not build a coding agent.
- **Runtime-neutral.** Sandboxes are created through a driver interface (like Kubernetes CRI). The MVP ships one driver, but nothing above the interface may depend on that driver.
- **UI previews must just work.** A dev server started by the agent inside the sandbox must show up in the app's preview pane and the host browser, hot reload included.

## Stack

The stack the MVP was planned with. It was built this way; [DECISIONS.md](DECISIONS.md) records the details and the few changes.

- Language: Rust everywhere on the backend, as one Cargo workspace. Shared crates for the spec (parse, validate, merge), the driver interface, and policy evaluation, used by the daemon, the CLI and the Tauri backend alike.
- Daemon + CLI: one binary, `fortling`. `fortling daemon` runs the daemon; the CLI subcommands talk to it over a local Unix socket (HTTP/JSON + WebSocket). Suggested crates: `tokio`, `axum`, `hyper` + `rustls` (egress proxy), `bollard` (Docker API), `portable-pty`, `notify`, `serde`, `jsonschema`, `clap`.
- Desktop app: Tauri 2 with Svelte 5 + TypeScript in the webview, xterm.js for the terminal. No React. Keep frontend dependencies minimal; the same UI code should later serve a web console.
- First runtime driver: Docker Engine API (containers), with optional gVisor (`runsc`) as a stronger isolation tier when installed.
- Config: YAML parsed against a published JSON Schema (`schema/agent.schema.json`). Writes from the UI keep comments and ordering, through targeted text edits that are checked by re-parsing (D56, D57).

## The spec: `agent.yaml`

The schema had to express at least this. The published [schema](../schema/agent.schema.json) is the reference; it differs in details (for example, base images are `base/node-24`, and the agent's own credential comes from the user's sign-in rather than the file, M5.5).

```yaml
version: 1
agent:
  name: claude-code            # which agent CLI to run in the terminal
  command: ["claude"]
runtime:
  driver: docker               # driver name, resolved via the driver registry
  isolation: container         # container | gvisor (microvm reserved for later)
  image: base/node-20          # from the base image catalog
  resources: { cpus: 2, memory: 4Gi, timeout: 4h }
workspace:
  mount: .                     # repo mounted read-write at /workspace
  readonly: []                 # extra host paths, read-only
network:
  egress:
    default: deny
    allow:
      - registry.npmjs.org
      - api.anthropic.com
secrets:
  ANTHROPIC_API_KEY:
    from: keychain://agent-platform/anthropic   # a reference, never a value
    hosts: [api.anthropic.com]                    # only ever sent to these hosts
preview:
  ports: auto                  # detect listening ports, or a list
profiles:
  local-dev: {}                # overrides merged on top of the base spec
  ci:
    network: { egress: { allow: [registry.npmjs.org] } }
preset: standard               # strict | standard | open, applied before this file
```

Merge order: preset, then the base file, then the selected profile. Expose a resolved view that shows, for every field, which layer set it.

## Driver interface

A trait in its own crate (`crates/driver`); no crate above it depends on `bollard` or any other runtime library. Minimum operations: `Create(spec) → sandbox`, `Start`, `Stop`, `Destroy`, `Exec(cmd, pty) → stream`, `ListListeningPorts`, `PortForward(port) → host addr`, `AttachNetwork(proxy)`, `Snapshot` (may return "unsupported"). A fake driver (`crates/driver-fake`) backs the tests.

## Milestones and acceptance checks

All milestones are built. Each check is an automated test where it can be (the Docker and gVisor suites in `crates/fortling/tests/`), and the milestone's known limits are listed in [DECISIONS.md](DECISIONS.md).

**M0: Skeleton.** Repo layout, Cargo workspace, Tauri + Svelte app shell, JSON Schema, `fortling init` that writes a starter `agent.yaml` by inspecting the repo (detect Node/Python/Go and pick an image). CI that runs unit tests.
- Check: `fortling init` in a sample Next.js repo produces a valid file that passes schema validation.

**M1: Sandbox lifecycle.** Daemon, driver registry, Docker driver, reconcile loop (desired state from spec → actual sandboxes). Only the workspace is mounted. CPU, memory and timeout limits applied. Optional gVisor tier.
- Check: `fortling up` starts a sandbox; `fortling exec -- ls /` shows no host paths beyond `/workspace`; editing `resources` in `agent.yaml` and running `fortling up` again reconciles the change.

**M2: Egress control and secret broker.** All sandbox traffic leaves through a per-sandbox proxy (sandbox on an internal network with no other route out). The proxy enforces the allowlist, logs every request, and swaps placeholder secrets for real values only on requests to that secret's allowed hosts. The sandbox only ever sees placeholders such as `ANTHROPIC_API_KEY=agp_placeholder_…`. Real values come from the OS keychain.
- Check (automated tests, release-blocking): `env` inside the sandbox shows no real key; `curl https://example.com` fails; a request to an allowed host carrying the placeholder reaches it with the real key; sending the placeholder to a non-allowed host does not leak the real value; DNS to non-allowed domains fails.

**M3: Agent terminal.** The daemon runs the configured agent CLI inside the sandbox in a PTY and streams it over WebSocket. The desktop app shows it in xterm.js with resize and copy/paste working. Agent CLIs are installed per agent and version, in a layer over the base image (D46).
- Check: open the app, pick a repo, and Claude Code starts inside the sandbox and can edit files in `/workspace` that appear on the host.

**M4: UI preview.** Detect ports the agent's processes start listening on, forward each to a host port, and expose it as `http://<session>-<port>.localhost:<daemon-port>`. Support WebSockets so HMR works. The desktop app shows a preview pane beside the terminal, with an "open in browser" button. The previewed app is untrusted code: render it in a separate Tauri child webview on its own origin with no IPC access, never as an iframe inside the main UI webview.
- Check: ask the agent to run `npm run dev` in a Vite or Next.js app; the preview appears without manual config, and a code change hot-reloads in the pane.
- Check (security): a test page served from the sandbox that tries to call Tauri IPC (`window.__TAURI__`, `invoke`) or read the main UI's storage gets nothing.

**M5: Images, caches, profiles.** A small base image catalog (node, python, go), with agent CLIs layered on top (see M3). Shared named volumes for package caches (npm, pip, go mod) so a second session installs faster. `--profile` support with the merge order above.
- Check: a second `npm install` in a fresh sandbox installs entirely from the cache (`npm install --offline`); `fortling up --profile ci` applies the stricter egress list.

**M5.5: Agent sign-in, managed by fortling.** The credential an agent needs to reach its own API belongs to the user, not the repo, so it no longer has to be written in `agent.yaml`.
- Each built-in agent has a default credential bound to its API host. `claude-code`: a subscription token (`CLAUDE_CODE_OAUTH_TOKEN`) or an API key (`ANTHROPIC_API_KEY`), sent only to `api.anthropic.com`. `codex`: `OPENAI_API_KEY` to `api.openai.com`. `gemini-cli`: `GEMINI_API_KEY` to `generativelanguage.googleapis.com`. `opencode`: `ANTHROPIC_API_KEY` to `api.anthropic.com`.
- Which credential to use (e.g. Claude subscription vs API key) is a per-user setting stored outside any repo. The daemon adds that secret and its API host to the resolved spec as a "user" layer applied after the repo's file and profile, which appends the agent's hosts and adds the secret only if the repo does not define it; the resolved view shows it (D49). A `secrets` entry in `agent.yaml` with the same name still overrides it, and goes through the usual approval rules.
- The real value stays in the OS keychain and is injected only by the proxy, only on requests to that host; the sandbox sees a placeholder, as in M2.
- The desktop app has a per-agent "Connect" flow: the user runs `claude setup-token` in their own terminal (never in the sandbox) and pastes the token, which the daemon stores in the keychain (running the command from the app was cut: D50). An API key is pasted the same way. The user never types `fortling secrets set`.
- Before Start, the app checks that the credential exists. If not, it shows "Connect <agent>" instead of a "missing secrets" error.
- `fortling init` no longer writes a `secrets` entry for the agent's own credential. Existing files that have one keep working.
- Check: in a repo initialized with `fortling init` (no `secrets` section), after Connect with a subscription token, Start launches Claude Code signed in, and `env` in the sandbox shows only a placeholder. Switching the setting to API key changes the injected secret at the next `up`. A repo's `agent.yaml` cannot send the user's credential to any host other than the agent's API host without the approval prompt.

**M5.6: Agent catalog as data.** What fortling knows about each agent moves out of the code into one catalog file, so a new agent, a new sign-in method or a changed host needs no fortling release.
- Today these definitions are hard-coded in three places: `fortling init` (command, env), the agent CLI layers (npm package, binary), and sign-in (credentials, keychain items, hosts). One catalog entry per agent replaces all three, with the same fields.
- fortling ships a default catalog and can update it separately from fortling releases, like agent CLI versions in M5. Updates are signed or pinned by hash; an unsigned or tampered catalog is refused and the last good one is kept.
- A local catalog file in fortling's state directory can override an agent or add one.
- The catalog decides where a user's credential may be sent, so a catalog change that adds a host to a credential is shown and needs the user's approval before it applies (in the app, and in the CLI's `fortling up` prompt). Hosts an agent only needs to start, without the credential, apply like any other egress change from the user layer.
- Check: adding an agent, or a startup host for an existing one, through a catalog update works without rebuilding fortling; a catalog update that adds a host to a credential's `hosts` is held for approval; a tampered catalog is rejected and the previous one stays in use.

**M6: Session log and activity drawer.** Per-session JSONL log of terminal commands, file changes in the workspace, network requests (allowed and blocked), and secret substitutions (host and secret name, never the value). The desktop app shows it in a bottom drawer, filterable by type. Blocked requests show which rule blocked them and offer "allow this host", which edits `agent.yaml` (shown as a diff before saving).
- Check: run a session, then confirm the log shows each category, and that "allow this host" produces the expected one-line change in `agent.yaml`.

**M7: Settings UI.** Forms generated from the JSON Schema, a YAML diff shown before every save, comment-preserving writes, and the resolved view marking which layer set each value.

## Not in the MVP

Cloud sandboxes, a team web console, SSO, microVM and Mac/GPU runners,
attestations, a registry, a platform chat assistant, and Windows support. The
interfaces leave room for them.
