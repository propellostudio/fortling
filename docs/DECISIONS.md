# Decisions

One entry per significant choice. Newest last. Each says what we chose, why, and
what would make us revisit it. Entries are numbered D1, D2, ... and the code
refers to them by number; M0 to M7 are the milestones in [MVP.md](MVP.md). An
entry describes the design when it was made; if two disagree, the later one
applies.

---

## D1. Rust workspace, Tauri 2, Svelte 5

Tauri is pinned to **2.x**: 3.0 is in alpha. TypeScript
is pinned to **5.9** because the current svelte-check does not yet accept TS 7.0.

## D2. One binary, `fortling`; Tauri backend is a daemon client

`fortling daemon` runs the daemon and the other subcommands are clients. From M1 the
Tauri backend talks to the same Unix socket as the CLI, so both paths share one API
and the app holds no state that `agent.yaml` does not. Spec-only commands (`init`,
`validate`, `resolve`, `schema`) run in-process and need no daemon.

**Socket path:** `$XDG_RUNTIME_DIR/fortling.sock` on Linux;
`~/Library/Application Support/fortling/fortling.sock` on macOS.

## D3. The app crate is a workspace member but not a default member

`app/src-tauri` needs system webview libraries (WebKitGTK on Linux) to compile.
Plain `cargo build` / `cargo test` cover `crates/*` only; `cargo test --workspace`
or `-p fortling-app` builds the app. CI builds it on macOS and Ubuntu.

## D4. Merge semantics: lists replace, `key+` appends

Merge order: preset → file → profile. Objects merge key by key; scalars and lists
replace. Any list field also accepts `<field>+` (`allow+`, `readonly+`,
`protected+`, `hosts+`), which appends to the list from earlier layers without
duplicating items. In one layer, the plain key is applied before the `+` key.
Profiles cannot set `version` or `preset`, and cannot nest `profiles`.

The resolved view records an origin for every leaf, every list and every list
element, with the full history of replace/append operations on each list (e.g.
`file replace → profile:ci append`).

## D5. Presets carry the built-in defaults

There are three layers in the spec, so the built-in defaults live in the preset
layer; every resolved field therefore has an origin. Defaults that are per map
entry (secret `inject` flags, a missing secret `hosts`) are filled after merging
and attributed to a `builtin` layer.

| | strict | standard | open |
|---|---|---|---|
| isolation | gvisor | container | container |
| egress default | deny | deny | allow |
| timeout | 2h | 4h | 8h |
| `.git/hooks`, `.git/config` read-only | yes | yes | yes |

## D6. `fortling init` writes only repo-specific values

The starter file pins the agent, image, egress allow list and preview mode.
Fields the preset owns (isolation, egress default, CPU/memory, timeout, mount,
protected paths) are written as **comments** showing the preset's value (CPU and
memory were pinned until D68). Otherwise switching to `preset: strict` would do nothing, because the file
would pin `isolation: container` over it.

Related guard: if the file or a profile sets `runtime.isolation: container` or
`network.egress.default: allow` over a preset that chose otherwise, or drops a
preset's protected path, validation warns and names the layer.

## D7. YAML parsing: `serde_yaml_ng`, via its value type

`serde_yaml` is deprecated and `serde_yml` has known soundness problems.
`serde_yaml_ng` (MIT/Apache-2.0) is a maintained fork.

We parse into `serde_yaml_ng::Value` and convert to JSON ourselves rather than
deserializing into `serde_json::Value` directly, because the direct route silently
keeps the **last** of duplicate keys. A policy file must have only one reading, so
duplicate keys, non-string keys and YAML tags are errors.

Comment-preserving **writes** (M6/M7) will be targeted text edits located by a
span-aware parse, then re-parsed to confirm the result has the intended meaning. No
Rust YAML crate reliably round-trips comments.

## D8. JSON Schema draft 2020-12; no remote `$ref` resolution

`schema/agent.schema.json` is the published contract and the CLI embeds it. The
`jsonschema` crate is built without default features, so validation never fetches
over the network and pulls in no TLS stack. Checks JSON Schema cannot express run
on the typed model: memory and duration ranges, a secret also listed in
`agent.env`, and warnings for secrets bound to hosts that egress does not allow.

## D9. Secrets are references; `env://` exists for CI

`from:` accepts only `keychain://<service>/<account>` or `env://<VAR>`, so a literal
key in the file is a schema error. `env://` reads the host environment and is
weaker; it exists for CI and tests. The macOS Keychain backend comes
first, and Linux Secret Service sits behind the same trait.

Agent auth: both `ANTHROPIC_API_KEY` and `CLAUDE_CODE_OAUTH_TOKEN` go
through the placeholder broker. No interactive OAuth inside the sandbox.
**Changed in M3** (2026-12-18): subscription login
(`CLAUDE_CODE_OAUTH_TOKEN`) comes first. See D40.

## D10. Secret substitution: headers by default

`secrets.<NAME>.inject: { headers: true, query: false, body: false }`. Query-string
and body substitution are separate opt-ins per secret.

## D11. Policy files are read-only inside the sandbox

`agent.yaml`, and any policy or preset file it references, is mounted read-only in
the sandbox. Changes that **widen** access (egress, secrets, mounts, isolation,
preset) wait for human approval in the CLI or app, whoever made the edit. Changes
that **tighten** access apply immediately. (Implemented in M1/M2.)

## D12. Files the host may execute

`.git/hooks` and `.git/config` are read-only by default through
`workspace.protected` in every preset. `protected: []` opts out and triggers a
warning. Changes to other files the host commonly runs (`.envrc`,
`.vscode/tasks.json`, `.devcontainer/*`, `package.json` scripts) are not blocked.
They are logged as a distinct `host-exec-file` event, which the Activity tab
highlights. (M6)

## D13. Preview Host rewrite: on by default, per-preview toggle

Dev servers (Vite `server.allowedHosts`, Next.js) reject unknown Host headers, so
the preview router rewrites `Host` to `localhost:<port>` by default. It can be
turned off with `preview.rewriteHost` or per port (`{ port, rewriteHost }`), and
toggled per preview in the app, because rewriting breaks apps that build absolute
URLs or scope cookies to the host.

## D14. Host patterns

An exact hostname, or `*.suffix`, which matches subdomains at any depth but not
the apex. Matching is case-insensitive and ignores a trailing dot. There is no bare
`*`: allowing everything is `egress.default: allow`, which is explicit and visible.

## D15. Base image names

`init` picks `base/node-24`, `base/python-3.13` or `base/go-1.25`. It uses Node 24
rather than the spec example's `node-20`, because Node 20 reached end of life in
April 2026. The catalog is built in M5, and these names may change then. A repo
with no recognised stack gets the Node image, because every supported agent CLI
runs on Node.

## D16. Agent CLIs are installed at image build time, not redistributed

Claude Code is not open source. We publish Dockerfiles; users build images locally,
and the CLIs are installed during that build. We do not publish images with the
CLIs baked in.

## D17. Development and test environment (revised 2026-12-17)

**Development tools and tests never use the host's Docker socket**, because access
to it amounts to root on the host. Docker- and
gVisor-backed tests skip with a clear message when no engine is reachable.

They run for real in a **dedicated UTM VM** (see `docs/TEST_VM.md`), not
against a remote engine. Two reasons:

- A Docker engine can only bind-mount folders on its own machine, so the tests
  must run where the engine is.
- Whoever writes the tests controls the engine, so the protection has to be the
  **environment**, not the API used to reach it.

The VM has no shared folders, no clipboard, no credentials and a key-only `agent`
user. A clean clone serves as the reset point. The test scripts reach it over SSH
with a dedicated key in the git-ignored `.dev/test-vm/`, copy the working tree there
and run the suites. The M2 security tests and the gVisor tier
must pass there before a milestone counts as done. CI runs the same suites on
ephemeral GitHub runners. gVisor on macOS hosts degrades to `container` isolation
with a clear warning (D25).

We considered and rejected:
- an OrbStack machine with default settings, which shares the Mac's files and
  integrates with the host;
- Docker inside a development container, which needs a privileged container;
- forwarding a remote Docker socket.

## D18. License hygiene

The project is Apache-2.0. `deny.toml` (cargo-deny) and
`scripts/check-npm-licenses.mjs` allow only licenses compatible with distribution
under Apache-2.0, and CI runs both. MPL-2.0 is allowed as an unmodified
dependency.

---

## M1 decisions

## D19. First `up` is compared against a baseline

A new session has no applied spec to compare with, so `fortling up` compares the
repo's spec with a **baseline**: the `standard` preset and an otherwise empty
file. Anything beyond the baseline (allowed hosts, secrets, read-only host paths,
a looser preset or isolation tier) needs approval on first `up`. That way a cloned
repo cannot widen its own sandbox silently. After that, changes are compared with
the last applied spec.

An approval is a digest of the exact resolved spec and profile that was shown. If
the file changes between the prompt and the confirmation, the approval no longer
matches and `up` asks again. `--yes` approves without a prompt. Without a terminal
and without `--yes`, `up` refuses.

## D20. The daemon keeps "applied", not configuration

For each session the daemon persists the last spec it applied (mode 0600, under
the state dir), like Kubernetes' last-applied configuration. That record is
status, so it does not break "the spec is the source of truth": the daemon never
invents configuration, it only remembers what it acted on, so that edits can be
classified and drift repaired.

## D21. Sandbox hardening defaults (Docker driver)

- **User:** the host user's `uid:gid`, so files written to `/workspace` have the
  right owner. Never root: if the daemon itself runs as root, the sandbox runs as
  `1000:1000`.
- **Kernel privileges:** `cap_drop: ALL`, `no-new-privileges`, `privileged:
  false`, a private IPC namespace, and a 4096-process limit.
- **Memory:** `memory_swap = memory`, so no swap on top of the limit.
- **Network:** `network_mode: none` unless the spec allows egress or has
  secrets; then only the per-sandbox proxy network (D29).
- **Process model:** the container's main process is `sleep infinity` under
  Docker's init. Agents and commands run through `exec`, so the agent never owns
  PID 1.
- **Scratch space:** `HOME=/home/agent` and `/tmp` are tmpfs (1 GiB each, mode
  1777), so nothing outside `/workspace` persists or touches the host. (`HOME`
  became a per-repo volume in D47.)
- **Root filesystem:** writable (not read-only), so package managers keep working.
  Revisit for `strict`.

## D22. Mount safety

- **Canonical paths:** every host path is canonicalized before use, so symlinks
  cannot point a mount somewhere else.
- **Workspace:** `workspace.mount` is mounted read-write at `/workspace`. It must
  not be `/`, your home directory or any directory containing it, or fortling's
  state dir.
- **Protected paths:** these must be relative and must resolve **inside** the
  workspace; a symlink that escapes it is an error. Each is mounted read-only on
  top of the workspace. `.git/hooks` is created if `.git` exists but the hooks dir
  does not, so the agent cannot create it. Other missing protected paths produce
  a warning.
- **`agent.yaml`:** always mounted read-only (D11).
- **Extra read-only paths:** `workspace.readonly` entries are mounted at
  `/mnt/ro/<name>`, with a `-2`, `-3`… suffix on name clashes. They are refused
  if they are, are inside, or contain credential stores: `~/.ssh`, `~/.aws`,
  `~/.gnupg`, `~/.kube`, `~/.docker`, `~/.config/gcloud`, `~/.config/gh`,
  `~/.netrc`, `~/.git-credentials`, `~/.npmrc`, `~/.pypirc`, `~/.azure`, the
  keychains, `~/.claude`, `~/.codex` and `~/.gemini`.

## D23. How edits to agent.yaml are applied

The daemon watches the directory of each session's `agent.yaml`, debounced by
200 ms because editors write in bursts. Each edit is diffed against the applied
spec:

| Edit | Applied |
|---|---|
| Widens anything | No. Held as "needs approval"; `fortling up` shows and asks |
| Tightens (no widening) | Immediately, even if it recreates the sandbox |
| Neutral, possible in place (resources, timeout) | Immediately |
| Neutral, needs a recreate (image, env, driver) | No. Held as "needs restart" until `fortling up`, so the agent isn't killed by surprise |
| File no longer validates | No. The last good spec stays applied; the error is shown in status |

An edit that both widens and tightens is held as a whole: we never apply part of
a spec.

## D24. Timeouts and drift

The daemon enforces `runtime.resources.timeout` by **stopping** the sandbox (not
destroying it) once that much time has passed since it started. An expired
sandbox is not revived by the drift loop; `fortling up` starts it again and resets
the clock. Separately, every tick (10 s), a running session whose sandbox has
disappeared or stopped behind the daemon's back is reconciled back to the applied
spec. Sessions stopped with `fortling stop` stay stopped.

## D25. gVisor availability

`isolation: gvisor` uses the engine's `runsc` runtime. If the engine lacks it, the
daemon **degrades to container isolation with a warning on macOS**, and
**refuses with an install hint on Linux**, where gVisor is installable.
Silently weakening a requested isolation tier on a platform that supports it would
break "secure by default".

## D26. Image catalog in M1 (superseded by D46)

`base/node-24`, `base/python-3.13` and `base/go-1.25` map to the upstream
`node:24-bookworm-slim`, `python:3.13-slim-bookworm` and `golang:1.25-bookworm`
images, with a warning that agent CLIs are not installed yet. M5 replaces them with
locally built images (D16). Any other image reference is used as given.

## D27. Testing without and with Docker

- **Fake driver:** `driver-fake` is an in-memory driver. It is registered only
  when `FORTLING_ENABLE_FAKE_DRIVER=1`, so end-to-end CLI tests can run without a
  runtime.
- **Docker and gVisor tests:** these skip with a printed reason when no engine
  (or no `runsc`) is reachable.
- **Forcing a real run:** `FORTLING_REQUIRE_DOCKER=1` and `FORTLING_REQUIRE_GVISOR=1`
  turn those skips into failures. CI sets them, and the test VM should too.

## D28. Reaching a Docker engine (superseded by D17)

The daemon talks to a local engine: the default socket, or `DOCKER_HOST` pointing
at a Unix socket. bollard is built without TLS or SSH support. Tests never use a
remote engine (D17). If remote engines are ever supported, they go over TLS or
SSH, never plain TCP, which is unauthenticated root.

## M2 decisions

## D29. Egress topology: a proxy sidecar per sandbox, transparent by DNS

```
sandbox ──(<id>-net: internal, no host address)── <id>-proxy ──(fortling-egress)── internet
```

- **No network unless needed.** A spec with no allowed host and no secret gets
  `NetworkSpec::None` (only loopback), as in M1. Anything else gets the proxy.
- **The sandbox's only peer is its proxy.** `<id>-net` is a Docker `internal`
  network with `inhibit_ipv4` (the host side of the bridge has no address), so
  the sandbox cannot reach the internet, the host, or other containers.
- **Transparent, not proxy settings.** The proxy is the sandbox's resolver.
  Allowed names resolve to the proxy itself and every other name is NXDOMAIN. The
  proxy listens on 443 (it routes by TLS SNI) and 80 (by `Host`). No
  `HTTP(S)_PROXY` variables are needed, so tools that ignore them (Node's
  `fetch`, Go, git over HTTPS) work unchanged. Only HTTP and HTTPS on the standard
  ports leave the sandbox. SSH, other ports and raw TCP are not supported in the
  MVP.
- **Every DNS path ends at the proxy.** `/etc/resolv.conf` is a read-only file
  naming the proxy. Docker's embedded resolver (127.0.0.11) is also configured to
  forward to the proxy, so querying it directly cannot reach the host's
  resolvers. A proxy that is not up yet means `nameserver 127.0.0.1`, which
  fails closed.
- **Proxies cannot reach each other.** `fortling-egress` has inter-container
  traffic disabled.
- **The proxy runs on runc, even for gVisor sandboxes.** It is our code (Rust, no
  `unsafe` in its own crate) and runs as uid 65532, with all capabilities
  dropped, `no-new-privileges`, a read-only root filesystem and tight limits. It
  binds 53/80/443 through the namespaced `ip_unprivileged_port_start` sysctl
  rather than a capability. Running it under gVisor too is a later hardening
  step.
- **Upstream addresses are checked after DNS.** Loopback, link-local (including
  169.254.169.254, cloud metadata), unspecified, multicast and reserved addresses
  are always refused. Private ranges (RFC 1918, ULA, CGNAT) are refused unless
  `network.egress.privateNetworks: allow` (new field, `deny` in every preset; a
  widening change). This stops an allowed name that resolves to an internal
  address from turning the proxy into a way into the host's network.
- **Policy updates are live.** The allow list, `privateNetworks` and secret
  bindings live in the proxy's config, not in the container definition. Edits
  are pushed without recreating the sandbox, and the proxy re-checks policy for
  every request, including on connections that are already open. Adding or
  removing a secret changes the sandbox's environment, so it recreates.

## D30. Secrets: placeholders in the sandbox, values only in the proxy

- **Placeholders:** the sandbox sees `NAME=agp_placeholder_<32 hex>` (128
  random bits). It is minted once per session and persisted in the session record
  (it is not secret), so the environment stays stable across restarts.
- **Substitution, only where the spec allows it:** in requests to the secret's
  `hosts`, over TLS that the proxy verified against public roots. Headers are
  substituted by default, including inside `Authorization: Basic` (git over
  HTTPS). Query and body substitution are per-secret opt-ins (D10). A body is
  buffered (16 MiB at most) only when body substitution is on.
- **Never over plain HTTP.** On port 80 nothing is substituted.
- **Unbound hosts are not decrypted.** An allowed host with no secret bound to it
  is tunnelled after the SNI check. The proxy never sees its traffic, and a
  placeholder sent there stays a placeholder.
- **Responses are scrubbed.** Real values in response headers and bodies are
  replaced with the placeholder, so a server that echoes a key cannot hand it to
  the sandbox. To make bodies readable, the proxy asks inspected hosts for
  `identity` encoding. If a server compresses anyway, the response passes through
  unscrubbed with a warning in the log. Values shorter than 8 bytes are not
  scrubbed.
- **Domain fronting:** on inspected hosts the `Host` header must match the SNI
  (421 otherwise). On tunnelled hosts the proxy cannot see `Host`: SNI filtering
  has the usual CDN domain-fronting limitation.
- **Where values live:** the OS keychain (macOS Keychain, or Secret Service on
  Linux, through the `keyring` crate) or the daemon's environment for `env://`.
  The daemon reads them when it configures a proxy and writes them once to the
  proxy's stdin. They are not kept in the daemon, written to disk, put in
  container definitions or environment, or logged. A missing secret fails
  `fortling up` with the exact `fortling secrets set …` command.
- **CLI:** `fortling secrets set <keychain://…>` reads a value without echo (or
  from stdin). `fortling secrets check` reports which references resolve. It never
  prints values.

## D31. The per-sandbox CA and trust bundle

- **When:** only for sandboxes with secrets, to decrypt the hosts those secrets
  are bound to.
- **Where it lives:** the CA is generated per session and stored in
  `<state>/sessions/<id>/` (key mode 0600). It is sent to that sandbox's proxy
  over the control stream. It is never mounted, and it is deleted on `fortling
  down`. Only that one sandbox trusts it.
- **What the sandbox gets:** a read-only trust bundle (Mozilla's roots, from
  `webpki-root-certs`, plus the sandbox CA) mounted over
  `/etc/ssl/certs/ca-certificates.crt`, and the CA certificate alone at
  `/etc/fortling/ca.pem`. It also gets `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
  `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO` and `PIP_CERT`, so
  Node, curl, git, Python and Go trust inspected hosts. Clients that pin
  certificates or carry their own roots fail only on inspected hosts, and fail
  closed.

## D32. TLS crypto provider: *ring* for now

rustls deprecates its *ring* provider because *ring* has no post-quantum key
exchange. The alternative, aws-lc-rs, includes OpenSSL-licensed code, which we
have not cleared under D18. The proxy uses *ring* explicitly, and only for
connections it decrypts (secret-bound hosts). Tunnelled TLS stays end to end
between the sandbox's client and the real server. To revisit: move to aws-lc-rs
once its license is reviewed.

## D33. Daemon ↔ proxy control over the attached stdin/stdout

The daemon talks to the proxy in JSON lines over the container's stdin and stdout
(Docker attach): hello and version check, config, ready, events. So:

- no control port is published;
- nothing about the policy or secrets is in the container definition (`docker
  inspect` shows none of it);
- a restarted daemon reattaches and resends the config.

A proxy that restarts has no config, and refuses everything until the daemon
(which notices within one tick) configures it again. Events go to the session
log `<state>/logs/<id>.jsonl` (0600) as `{"ts", "source": "egress", "kind":
"dns"|"tls"|"http"|"warning", …}`. They record host, rule, status and secret
*names*; paths are logged without query strings. `fortling logs` shows them. M6
builds the activity view on this log.

The driver interface gains `NetworkSpec::Proxied { image, scratch_dir }`,
`SandboxInfo.proxy` and `proxy_channel()`. These replace the never-implemented
`attach_network` stub: the proxy is attached at creation, so it is part of the
sandbox's definition, not a later mutation.

## D34. The proxy image is built locally and never pulled (build revised in D66)

`fortling-proxy:<version>` is built from this repository by
`scripts/build-images.sh`: Rust stage, then distroless `cc-debian12:nonroot`.
The Docker driver refuses to pull it, because a registry name could be squatted.
A missing image fails `fortling up` with the build command. M5's image catalog will
build it alongside the base images. Base images are referenced by tag for now;
pinning them by digest is a follow-up.

## D35. MSRV 1.88

RustSec advisories (`time` < 0.3.47 via rcgen/x509-parser; `quick-xml` < 0.41 via
Tauri's `plist`) needed releases that require Rust 1.88. The MSRV-aware resolver
held them back at `rust-version = 1.85`. We now declare 1.88; CI builds on
stable.

## M3 decisions

## D36. The agent terminal lives in the daemon

The daemon runs `agent.command` in a PTY in the sandbox (`docker exec` with a
TTY, in `/workspace`, with `agent.env`, `TERM=xterm-256color` and
`COLORTERM=truecolor`), and clients attach to it over
`GET /v1/sessions/{id}/agent` (WebSocket; protocol in `fortling_api::agent`).

- **Lifetime:** it starts on the first attach, not on `fortling up`. Closing a
  window or `fortling attach` (Ctrl-]) only detaches; the agent keeps working. When
  it exits it stays exited until a client asks for a restart (Enter in the
  terminal, or the Restart button), so a crash loop cannot run unattended.
- **Sharing:** several clients may attach at once and see the same output. Input
  from any of them goes to the agent. The last resize wins.
- **Replay:** the last 256 KiB of output is kept in memory and replayed to clients
  that attach later. A client that falls more than 1024 chunks behind is told and
  dropped; reattaching replays.
- **One agent per session:** a daemon restart loses the connection to a running
  agent (Docker cannot reattach to an exec). The agent runs under a small `sh`
  wrapper that records its pid in the sandbox's tmpfs `/tmp`, and the next start
  stops the previous one (HUP, then KILL), so two agents never edit the same
  workspace. The agent can rewrite that file, but it can only signal its own
  processes with it.
- **Sessions:** `fortling down` forgets the terminal. Stopping or recreating the
  sandbox ends the agent like any process, and clients see it exit.

An agent that exits by itself stays exited until someone restarts it. One that
fortling took down (Stop, the timeout, or a recreated or restarted sandbox)
starts again with the sandbox: at once for attached clients, else at the next
attach.

## D37. Desktop app ↔ daemon: the same Unix socket, no port

The Tauri backend is a thin client of the daemon's socket through the new
`fortling-client` crate (shared with the CLI). Nothing listens on TCP, and the
webview's CSP still allows only `ipc:`. Terminal output reaches the webview over
a Tauri `Channel`; input, resize, restart and detach are commands.

Every command is declared in `build.rs` (Tauri's app manifest), so a command is
denied unless a capability grants it. `capabilities/default.json` grants them
and `dialog:allow-open` (the folder picker) to the main webview only. Preview
webviews (M4) get no capability. Widening changes are shown in the app for
approval; the app passes back the daemon's digest exactly as `fortling up` does.

## D38. Terminal content is untrusted

Everything the terminal shows comes from the sandbox. xterm.js renders it as text
(no HTML), and we configure it so that the stream cannot act outside the
terminal:

- links (OSC 8 or detected URLs) do nothing on click;
- no clipboard addon, so OSC 52 cannot write the clipboard;
- window-manipulation reports stay off (xterm's default);
- the proposed API is off.

Copy and paste are user actions only. On macOS that is Cmd+C/Cmd+V through the
Edit menu. On Linux it is Ctrl+Shift+C/V, because Ctrl+C belongs to the agent.

## D39. `base/node-24`: a local image with the agent CLIs (superseded by D46)

`images/node-24` is `node:24-bookworm-slim` plus git, ripgrep, curl and the
common agent CLIs (Claude Code, Codex, Gemini CLI, OpenCode), installed globally
from npm. It is built by `scripts/build-images.sh` as `fortling-node-24:<version>`.
Like the proxy, it is never pulled (`SandboxSpec.local_image`), and a missing
image fails `fortling up` with the build command.

- **Updates:** the CLIs are root-owned and cannot update themselves
  (`DISABLE_AUTOUPDATER=1`); rebuild the image instead.
- **Versions:** the npm versions are whatever is current at build time. Pin them
  with `--build-arg AGENT_CLIS="pkg@x.y.z ..."`. Pinning by default, and
  `base/python-3.13` and `base/go-1.25` with the CLIs, come with M5's catalog.
- **Size:** about 2 GB.

## D40. Claude subscription login first (where it is configured: D49)

`fortling init` now writes `CLAUDE_CODE_OAUTH_TOKEN` from
`keychain://fortling/claude-oauth-token`, bound to `api.anthropic.com`. The token
comes from `claude setup-token`, run on the host. The API-key form is a comment
in the template.

Checked against the real CLI with a placeholder value: Claude Code accepts a
placeholder token, treats it as a subscription token (`oauth-2025-04-20` beta)
and sends `Authorization: Bearer <placeholder>` to `/v1/messages`, which the
proxy's header substitution covers. With
`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` it contacts nothing else. That also
stops it fetching feature flags, without which prompt suggestions stay off, so
the Claude Code image layer sets `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true`.
Suggestions are short requests to `api.anthropic.com` that count toward the
plan's usage; `agent.env` can set it to `false`. Rejected: allowing the other
traffic again. Without
`api.anthropic.com` allowed, Claude Code exits at startup ("Unable to connect to
Anthropic services").

## D41. Terminal size under gVisor

runsc ignores the console size given when an exec is created (the PTY starts at
0x0). The Docker driver therefore resizes right after starting a TTY exec, and
again at 100 ms and 500 ms, each time applying the latest requested size so
that a resize made meanwhile is never undone. The Docker CLI does the same.

## M3 known limits

- The replay is raw output. A full-screen agent redraws on its next update or
  resize, so a reattach can briefly show stale frames.

## M4 decisions

## D42. Previews reach sandbox ports through an in-sandbox relay, one exec per connection

Sandboxes publish no ports. Many have no network at all, and the rest sit on an
internal network the host cannot route to. Dev servers often bind to 127.0.0.1
only. So the daemon reaches them from inside: at creation the Docker driver
copies a small static binary, `fortling-relay`, from the local helper image to
`/opt/fortling/fortling-relay` (root-owned, 0755). Each preview connection is one
`docker exec -i fortling-relay <port>`, which pipes stdin/stdout to the port on the
sandbox's loopback.

- *Rejected:* routing through the proxy sidecar's control channel. That only
  exists for proxied sandboxes, and the sidecar cannot reach the sandbox's
  loopback.
- *Rejected:* one multiplexed exec per sandbox. It is fewer execs, but adds a
  framing protocol and a long-lived process for little gain at dev-server
  request rates. Browsers keep connections alive, and the daemon reuses the
  upstream connection for each browser connection's keep-alive requests.
- The relay runs as the sandbox user with the sandbox's own privileges, so it
  grants nothing the agent could not already do. It is copied before the first
  start, so gVisor sees it too, and works with any image, glibc or musl.
- The proxy image doubles as the helper image (`/fortling-relay` next to
  `/fortling-proxy`). It is built locally and never pulled (D34).
- `SandboxSpec.helper_image` is set only when `preview.ports` is non-empty.
  `preview: { ports: [] }` turns previews off and copies nothing.

## D43. The preview server: 127.0.0.1:7770, routed by Host only

- It listens on 127.0.0.1 only. `FORTLING_PREVIEW_PORT` overrides the port (`0`
  picks a free one, `off` disables previews). If the port is taken, previews are
  disabled with a warning and the daemon still starts. `GET /v1/version` reports
  the port.
- `Host` must be exactly `<session>-<port>.localhost:<preview port>`, and the
  port must be listening now (scan cached 1 s) and allowed by `preview.ports`.
  Anything else gets 404 or 502 before any exec. A DNS-rebinding page carries its
  own name in Host and gets 404. Each preview has its own origin, so cookies and
  storage are not shared between sessions or ports, or with the main UI.
- Host rewrite defaults to on. Requests carry `Host: localhost:<port>`, and
  `Origin`/`Referer` are mapped too, but only when they are the preview's own
  origin, so foreign origins pass through for the dev server's CORS checks.
  `Location` redirects to `localhost`/`127.0.0.1`/`[::1]:<port>` map back to the
  preview URL. Vite and Next.js check Host and Origin on HMR WebSockets, which is
  why the default is on. The toggle (app checkbox; `POST
  .../previews/{port}`) is per session and port, and held in memory. It is for
  apps that build absolute URLs or scope cookies to their real host.
- A `101 Switching Protocols` response upgrades both sides and copies bytes
  both ways (HMR).

## D44. The previewed app runs in an IPC-less child webview, never an iframe

- It is a child webview of the main window (`Window::add_child`, which needs
  Tauri's `unstable` feature), labelled `preview`, over a placeholder box in the
  pane. Its URL is an external `http://…localhost:7770` URL, so its origin
  differs from the UI's (`tauri://localhost`, or `localhost:1420` in dev).
- The capability now grants by webview label (`webviews: ["main"]`) and no longer
  by window. Tauri matches a capability if the webview *or* its window matches,
  so `windows: ["main"]` would have handed the main UI's commands to the
  preview. There is no `remote` section. A unit test pins all of this. Tauri also
  treats the preview's origin as remote, never as the app's own.
- The preview webview is incognito: no persistent cookies or storage, and none
  shared with the UI. It can navigate only to preview URLs (`on_navigation`).
  New windows and downloads are refused. The main UI's CSP adds
  `frame-ancestors 'none'`, so the preview cannot frame the UI.
- "Open in browser" accepts only a URL that passes the same validation, then
  hands it to `open` or `xdg-open`.
- Preview commands are `async`, because `add_child` waits on the main thread.

## D45. Object.prototype is frozen after the UI loads, not by Tauri

Tauri's `freezePrototype` freezes `Object.prototype` before any page script
runs. xterm.js (M3) assigns `toString` on a plain object while loading, and
under a frozen prototype that assignment throws. The bundle then fails and the
window stays blank. This happened on macOS from M3 until here, and a test that
loaded the built bundle under jsdom reproduced it. The main UI now freezes
`Object.prototype` itself, at the end of `src/main.ts`, after its own modules
have loaded and the UI has mounted. Startup code is our own bundle; the freeze
still covers everything processed at runtime (terminal output, daemon replies).

`src/boot.ts` reports UI errors, and "page script started" / "UI mounted", to
the app's stderr (`[fortling ui] ...`) through the `ui_log` command (main webview
only), so a page that fails to start is no longer a silent blank window.

## M4 known limits

- The preview webview is drawn on top of the main webview. HTML overlays in the
  main UI (menus, dialogs) cannot cover the preview area.
- Ports are detected by polling (every 2 s in the app, at most once a second per
  session in the daemon), so a new dev server takes a moment to appear.
- The host-rewrite toggle is not persisted. It resets when the daemon restarts or
  the session is removed. A persistent setting belongs in `preview.ports[].rewriteHost`.
- A page with no live reload of its own (a static file server) is reloaded by
  the app when page source files change or its server comes back. An open
  WebSocket is taken to mean it reloads itself, so hot module reload keeps the
  page's state. Rejected: injecting a script into served pages.
- Dev servers that pin an absolute HMR URL (e.g. `server.hmr.clientPort`) or
  build absolute links to `localhost:<port>` need host rewrite off, or need to
  be configured for the preview URL.
- Only the Docker driver implements `connect_port`.

## M5 decisions

## D46. Base images hold toolchains; agent CLIs are per-agent, per-version layers

The catalog (`base/node-24`, `base/python-3.13`, `base/go-1.25`) is a set of
Dockerfiles compiled into `fortling` (`crates/fortling/src/images.rs`). The daemon
builds them through the driver on first use (`build_image`, Docker's classic
builder, so nothing needs BuildKit) and tags them `fortling-base-<name>:<hash>`,
where the hash is over the Dockerfile. A changed Dockerfile is a new tag, so
upgrades never reuse a stale image, and no registry is involved (a registry name
could be squatted).

Agent CLIs are not in the base. On `up`, the daemon adds a layer for the repo's
`agent.name` at one exact version:
`fortling-agent-<agent>:<version>-<base>-<basehash>`, `npm install -g pkg@version`
then `<bin> --version` as a check. The version is `agent.version` from
agent.yaml if set (exact semver only; it ends up in a Dockerfile, so ranges and
anything else are rejected). Otherwise it is the version recorded in
`<state>/agents.json`; on first use, the latest from `npm view` (run in a
throwaway, unprivileged container from the base image) is recorded there.

So a new CLI release needs no fortling release: `fortling agents update <agent>` (or
the app's Update button) installs it outside any sandbox and makes it the
default. Running sessions keep their version until the next `up` ("Restart agent
to use X"), and repos that pin `agent.version` keep theirs. npm verifies each
tarball against the integrity hash in the registry's metadata (there is no
lockfile for a global install, so trust is in registry.npmjs.org over TLS). The install runs in
a build container with the registry's network, never in a sandbox with the
user's secrets.

`custom` agents get the plain base image. Other images get the CLI added if they
lack it (D78).

## D47. Per-repo volumes for the agent's home and package caches

Each session gets two named volumes, `<id>-home` at `/home/agent` (replacing
M1's tmpfs) and `<id>-cache` at `/var/cache/fortling`. npm, pip, Go and Yarn are
pointed at the cache with environment variables. They are labelled with the
session, survive `fortling down` and are removed by `fortling down --purge`. Before
first use a one-shot container chowns each new volume to the sandbox user; it
has only CAP_CHOWN and no network. Where a file is mounted inside the home volume
(D80), another one-shot container, running as the sandbox user with no
capabilities, first creates the file and its folders: the runtime would create
them as root.

Volumes are per repo, not shared: a cache shared between repos would let one
repo's agent plant a poisoned package or a credential helper for another's. A
persistent home also means Claude's first-run screens and settings stay, and so
does anything an agent writes there. That is also why the home is per repo.
`--purge` is the reset.

## D48. `agent.version` changes wait for `up`

A file edit that changes the image or agent version is reported as "needs
restart" and is applied at the next `fortling up`. Building can take minutes, and
replacing the agent's CLI mid-session would kill its terminal. The diff shows
these changes as neutral: they do not widen access.

## M5 known limits

- Upstream images (`node:24-bookworm-slim`, `python:3.13-slim-bookworm`,
  `golang:1.25-bookworm`) are pinned by tag, not digest. A release should pin
  digests.
- The first `up` of a repo builds the base and the agent layer, which takes 1–3
  minutes. The app shows a spinner, not build progress.
- Old agent layers are not garbage-collected. `docker image prune` with the
  `dev.fortling.agent` label removes them.
- `fortling agents --latest` and the app's update hint ask npm through a container
  on the Docker host, so they need network there.

## M5.5 decisions

## D49. The agent's own credential is per user, layered after the repo

Until M5.5 every repo's `agent.yaml` named the agent's credential (e.g.
`CLAUDE_CODE_OAUTH_TOKEN` from the keychain). That made the file decide which
account pays, which belongs to each person, not to a committed file, and
every new user hit "missing secrets" on the first Start.

Now each built-in agent knows its credential choices and hosts
(`crates/spec/src/auth.rs`): `claude-code` takes a subscription token or an
API key, sent only to `api.anthropic.com`, and needs `api.anthropic.com` and
`platform.claude.com` (checked at startup, without the credential) to start.
The user's choice lives in `<state>/settings.json`. `merge::resolve_for` adds
it as a `user` layer after the profile: the hosts are appended to
`network.egress.allow`, and the secret is added unless the repo defines one of
the same name. The resolved view shows `user` as the layer.

Approval compares what the repo alone grants (the spec resolved without the
user layer) against what was last approved; the session record keeps that as
`approved`. So connecting or switching a credential needs no approval, while a
repo that binds the same secret name to another host still does, because that
entry comes from the repo's file. A repo only chooses *which* agent runs; it
cannot change where the user's credential goes.

The daemon stores the value (`PUT /v1/auth/{agent}`) so it is the keychain
item's creator. On macOS that means the daemon, which reads it at every `up`,
gets no access prompt. The value crosses only the user-only daemon socket (and,
from the app, Tauri IPC in the main webview).

## D50. Connect takes a pasted token; it does not run `claude setup-token`

The plan was for the app to run `claude setup-token` on the host. That command
is interactive (browser sign-in, then a full-screen terminal UI that prints the
token), so the app would need a host terminal of its own: a shell-capable PTY on
the user's machine, next to the sandboxed one. That is a larger surface than a
paste field, so Connect shows the command to run in Terminal and a password
field for the result. `fortling auth connect` does the same in the CLI.

## M5.5 known limits

- Codex, Gemini CLI and opencode support API keys only (no ChatGPT or Google
  account sign-in yet).
- A changed credential applies at the session's next `up` ("Save and restart
  agent" in the app); running agents keep the old placeholder until then.
- Repos with their own entry for the agent's credential keep managing it
  themselves; the app does not offer to migrate them.

## M5.6 decisions

## D51. The agent catalog is one data file, signed, updated apart from fortling

Until M5.6 what fortling knew about each agent was compiled into three places:
`fortling init` (command, env), the CLI layers (npm package, binary) and sign-in
(credentials, keychain items, hosts). Adding an agent or changing a host meant
a fortling release. Now one entry per agent in `catalog/agents.json` holds all
of it (`crates/catalog`, docs/CATALOG.md), and every user of it (init, images,
sign-in, the app) reads the effective catalog:

1. the built-in catalog compiled into fortling;
2. replaced by an installed update (`<state>/catalog/update.json`) only if it
   verifies against a trusted Ed25519 key compiled into fortling and has a
   higher `serial` than the built-in one;
3. then whole-agent entries from the user's `<state>/catalog/local.json`.

`fortling catalog update <file|https url>` verifies before it writes: an
unsigned, wrongly signed, tampered, invalid or not-newer catalog is refused and
the one in use stays. The signed bytes and their signature are stored together
in one file (one rename), and verified again at every load; a file that no
longer verifies is ignored with a warning (shown by `up`) and the built-in
catalog is used. A `serial` that must grow stops a replay of an older signed
catalog. `format` lets a later fortling change the file; this one refuses formats
it does not know rather than guessing.

Signed rather than pinned by hash: a pinned hash would have to ship in fortling,
which is the release this milestone avoids. The maintainers create the signing
key themselves and keep it offline; fortling holds only public keys. `ring` (already in the tree through rustls) verifies, so no new
dependency or license. `fortling catalog keygen` and `sign` are hidden maintainer
commands.

The update runs in the CLI, not the daemon: the daemon reads the catalog afresh
at every operation, so it needs no new endpoint and no network access of its
own. A URL is fetched over HTTPS with the public roots the proxy already
bundles; the signature, not TLS, is what makes it trustworthy.

Values that reach a Dockerfile or a starter `agent.yaml` (agent names, npm
package names, binaries, env values) are validated strictly, and checked again
where the Dockerfile is written. Hosts must be exact names (no wildcards), and
credentials can only point at `keychain://fortling/<name>` items.

## D52. A catalog cannot widen where a credential goes without the user

The catalog decides which hosts get the user's credential, so a catalog change
must not be able to send it somewhere new on its own, signed or not. Approval
is per stored value (the keychain item), in `settings.json` under
`approved_hosts`:

- hosts in the built-in catalog are approved (they shipped with the fortling the
  user installed);
- connecting or switching a credential approves the hosts shown for it (the
  CLI prints them; the app's Connect panel lists them);
- otherwise a host a catalog update or `local.json` adds to a credential is
  *held*: the user layer binds the secret to the approved hosts only and does
  not add the new host to egress. `fortling up` (CLI prompt or the app's approval
  dialog) lists it as a widening change, `agent catalog: <agent> sign-in (ENV):
  + host`, and the approval digest covers it. Approving records it.

Start-up hosts (`egress`, used without the credential) apply at the next `up`
like any other user-layer egress change, without approval. A credential whose
hosts all moved to unapproved ones is not injected at all until approved.

## D53. Agent CLI images are tagged by their Dockerfile's hash

The layer tag was `<version>-<base>-<base hash>`. The npm package now comes from
data, so the tag ends in a hash of the whole layer Dockerfile (which names the
base tag and the package), and the session's image key includes the package
and binary. A catalog that moves an agent to another package builds a new
image at the next `up` instead of reusing the old one. Existing installs
rebuild their agent layer once after upgrading.

## M5.6 known limits

- There is no default update URL yet: `fortling catalog update` takes a file or
  an https:// URL, with the signature at `<source>.sig`. Publishing a catalog
  (where, and who holds the key) is a release decision (docs/CATALOG.md).
- No trusted key yet: the maintainers create the key pair outside this
  repository and add only the public key. Until then
  `fortling catalog update` refuses every update.
- No rotation or revocation list beyond shipping a new fortling.
- The app shows held hosts in the approval dialog and Connect panel, but has no
  catalog view or update button; that is the CLI's.
- Every catalog agent is installed from npm.

## M6 decisions

## D54. One session log, with its sources labelled by how far to trust them

M2 logged only the proxy's events. M6 adds commands and file changes to the
same per-session JSONL file (`<state>/logs/<id>.jsonl`, `crates/fortling/src/activity.rs`),
each line stamped by the daemon with `ts` and `source`:

- `egress`: the proxy's DNS, TLS and HTTP events, allowed and blocked with the
  rule that decided, and the names of secrets swapped into a request (never
  values). Secret use is not a separate entry: the Activity tab's "Secrets" filter is
  the requests that carried one.
- `fortling`: what the daemon itself saw: `fortling exec` commands, and the agent
  starting and exiting (with its exit code).
- `workspace`: changes under the workspace, from a recursive watcher on the
  host (inotify / FSEvents), batched per second; `.git/` is skipped, and a burst
  of more than 50 paths (an `npm install`) is summarized per top-level entry.
  It sees every writer, the person's editor included.
- `sandbox`: shell commands reported from inside the sandbox (D55). The agent
  can turn this off or write fake entries, so the app marks them as reported
  by the sandbox, and the source cannot be forged (the daemon sets it).

Every entry, whatever its source, has the session's real secret values
replaced with `[secret NAME]` before it is written (values of 6+ characters,
held in memory only). A person may type a key into `fortling exec`, or a command
may print a file named after one; the M2 rule that the real value never
reaches the log holds for those too. (The M2 security suite caught this: its
own `grep` for the key went through `fortling exec`.)

The log is a record for people, not an enforcement point: nothing reads it to
decide anything. Files rotate once at 32 MiB (`.jsonl.1`); tails read at most
the last 4 MiB. `GET /v1/sessions/{id}/log?tail=N&type=<category>` serves it
(categories: command, file, network, secret, blocked, warning).

## D55. Agent shell commands are noted by a BASH_ENV hook in the agent layer

Agents run commands as `bash -c` / `bash -lc` subprocesses, which the daemon
does not see. Options were ptrace or audit (need privileges the sandbox must
not have), gVisor's own event stream (gVisor only, not on macOS), or polling
`ps` (misses short commands). Instead the agent CLI layer installs
`/etc/fortling/bash-env.sh` (root-owned) and sets `BASH_ENV` to it. Every
non-interactive bash reads it and writes `$PWD` and `$BASH_EXECUTION_STRING`
(the `-c` text) to a file of its own in `/tmp/.fortling-commands`, written and
then renamed. Every 2 s the daemon runs a small `sh` script (which ignores
`BASH_ENV`) through the driver to read and delete up to 200 of them.

Limits: only bash is seen (not `sh -c`, zsh, or programs started directly);
custom images (no agent layer) have no hook; commands keep their text, so a
command with a secret's placeholder shows the placeholder (never the value). The
hook adds a fork and a rename to each shell start.

## D56. "Allow this host" is a verified text edit, applied by the normal approval

From a blocked request the app (or `fortling allow <host>`) proposes adding the
host to `network.egress.allow` in the base of `agent.yaml`. The edit is made on
the text so comments and layout survive: one `- host` line after the last item
of a block list, `, host` inside a one-line `[...]` list, or an `allow+:` line
when the file has no list (so the preset's list is kept). The result is then
resolved, and the edit is refused unless the only difference is the host
appearing in the allow list, also under the session's profile (a profile with
its own list must be edited by hand). The diff is shown first; the file is
written only if it still reads what the diff was made from (temp file + rename,
same mode). The new host then applies through the usual path: the edit widens
access, so `up` (the app's Start) asks for approval before the proxy allows it.

## M7 decisions

## D57. Settings form: generated from the schema, written as line edits, checked by re-parsing

M7's form is built at run time from `schema/agent.schema.json`
(`app/src/lib/settingsForm.ts`), so a new schema field appears without UI work:
enums become selects, scalar lists and `NAME=value` maps become text areas,
objects become groups, maps of objects (secrets) get add/remove, and anything
else (a `ports` list with per-port objects) is edited as JSON. The form edits
one scope at a time, the base file or one profile, and each field shows what
the resolved spec has for that scope and the layer that set it (preset,
this file, profile, your sign-in, built-in). A field the file does not set is
shown as following the preset; "use preset" removes it from the file again.
`allow+`-style keys are shown only where the file already uses them.

Saving sends field changes (path + value, or removal), not a document.
`fortling_spec::settings::apply` edits the text line by line so comments and
layout survive (D56 did this for one list; this is the general form, with the
same rules) and then checks its own work: the result must validate, and parsed
it must equal the old file with exactly those changes. When it cannot keep the
layout (an unusual YAML construct), it refuses and says to edit by hand rather
than reformatting the file. The diff is shown before saving; the write happens
only if the file is unchanged since the form loaded it (temp file + rename).
A saved change that widens access goes through the same approval at the next
Start as a hand edit (D23); the form has no way around it.

Not used: a comment-preserving YAML library. It would be a new dependency
on the path that writes the security spec; the line editor covers what
`fortling init` writes and common hand-written styles, and the refuse-if-unsure
check covers the rest. Revisit if people hit the refusal often.

## After the MVP

## D58. Sign-in status checks that a keychain item exists; it never reads it

Choosing a repo in the app asks the daemon which agents are signed in. That
check used to read the credential, which on macOS shows "fortling wants to use
your confidential information stored in fortling in your keychain" just for
opening a repo (again after every rebuild, since the keychain's grant is tied
to the binary). `SecretStore::exists` now answers it: on macOS a keychain
search for the item's attributes only (no `kSecReturnData`), which the
keychain answers without checking the item's access list, through
`security-framework` (already in the tree via `keyring`). `fortling secrets
check` uses it too. The value is read only where it is used: at `up`, to give
it to the session's egress proxy, so that remains the one prompt. On Linux
(Secret Service) there is no portable metadata-only lookup, so `exists` still
reads the item there.

## D59. Choosing a repo in the app opens it; only Start runs anything

The app used to run Start as soon as a repo was chosen. Now choosing a repo
(or typing its path or a profile) only loads the resolved spec, the settings
form and the sign-in status (D58: no credential read). The sandbox, the agent
and the one keychain read happen when the person clicks Start, Approve and
start, or Connect and start. Saving agent.yaml from Settings or "Allow this
host" no longer re-runs `up` either: the app notes that the change applies at
the next Start, which asks for approval if it widens access. Reason: a person
should be able to look at, and change, what a repo asks for before anything of
theirs is used for it.

Changed: while the sandbox is **running**, saving from the app runs `up` again,
so nobody has to Stop and Start. The person has already started it, the save is
their action, and widening still waits for approval. For edits made outside the
app, the daemon applies what it safely can, and the app shows a button for the
rest (approval, or a restart of the agent).

## D60. Only Start reads the keychain; background work reuses that value or waits

A restarted daemon used to reconnect each running session on its own: the
next tick read the session's secrets and reconfigured its proxy. On macOS that
read is a keychain prompt nobody asked for, and if it was denied the tick
failed and asked again every 10 s, without end.

Now `prepare` reads the secret store only for `up` (Start, Approve and start).
It keeps the values in daemon memory for that session (they are already in
the proxy's memory), and background work uses them: a crashed proxy is
reconfigured, and a tightening edit is applied right away, as before (D23).
`env://` secrets are still read in the background, since that never prompts. A
keychain secret not read since the daemon started is never read in the
background. The session's proxy then stays unconfigured, and an unconfigured
proxy refuses everything (D33), so the sandbox has no network until the
person clicks Start. Status says so once, rather than logging every tick. An
agent.yaml edit in that state waits for Start too, shown as pending
(`needs restart`). This also covers tightening edits that don't touch the
network; the sandbox has no network meanwhile, which is tighter than any edit.

## D61. Docker's embedded DNS listener is not a preview

Every sandbox with egress sits on its own Docker network, and on such networks
Docker binds its embedded DNS server inside the container's network namespace
at 127.0.0.11, on a random high port, from the engine (no process in the
sandbox owns it). With `preview.ports: auto` it showed up as a preview that
only ever failed ("connection closed before message completed"). The Docker
driver drops listeners on 127.0.0.11 before reporting ports. The sandbox does
not use that resolver (its DNS is the egress proxy, D29), so nothing else
changes.

## D62. A repo without agent.yaml: the app offers the starter for review

Opening a folder with no agent.yaml used to fail at Start ("run `fortling init`
there first"). Now the app shows the starter `fortling init` would write (same
detection and template, with an agent picker from the catalog) and writes it
only when the person clicks Create agent.yaml. "Don't create" closes the
project. As with "Allow this host" (D56), the file is rendered again in the
backend rather than taken from the UI, and written only if it matches what was
shown and no agent.yaml exists yet (`create_new`).

## D63. The app reopens the last project; File has Open and Close Project

At launch the app opens (D59: opens, does not start) the last project that
opened with a valid agent.yaml, with its profile. It is kept in
`projects.json` in the app's config folder (with the recent list, D65), not in
the daemon: it is a window preference, not repo or session state. If that
folder or its agent.yaml is gone, the app starts empty and forgets it. File › Open Project… (Cmd/Ctrl+O)
and Close Project are added to Tauri's default menu, so Edit (copy, paste) and
Window keep working. Closing a project detaches, as closing the window does: an
agent that was started keeps running in the daemon. Close Project also forgets
the project for the next launch; declining to create agent.yaml does not.

## D64. The project is called fortling

Everything that said `agentd` now says `fortling`: the CLI and daemon binary,
crate names, `FORTLING_*` environment variables, the `keychain://fortling/...`
items, state and socket folders (`~/Library/Application Support/fortling`,
`~/.local/state/fortling`), Docker labels (`dev.fortling.*`) and image names
(`fortling-*`), the desktop app's name and identifier (`dev.fortling.app`), and
the docs, this log included. The schema `$id` and app identifier still use a
placeholder domain (ROADMAP, Project URL).

There is no automatic migration from `agentd`: nothing was released under that name.

## D65. App layout: terminal beside a side panel; sign-in and approvals are sheets

The window has a header with a project switcher, the agent with Start/Stop,
and buttons for commands, Settings and the side panel; the agent terminal
beside a resizable panel with Preview, Activity and Access (the resolved spec
in plain words, `lib/access.ts`); and a status bar with what the sandbox may
reach and runs on. Settings is a full view with sections and a row editor for
lists. Connect, approval and the new-agent.yaml review were text drawn in the
terminal pane; they are now sheets over the window. The preview is a separate
native webview drawn above the page (D44), so it is hidden while a sheet, a
menu or the command palette is open, while the panel is being resized, and
when another tab or Settings is showing; otherwise it would show through.

Messages above the panes are only those that need attention: errors, warnings,
and agent.yaml changes or daemon updates waiting for a restart. What Start did
shows in the status bar for a few seconds. The theme is dark unless light, or
following the system, is chosen in the command palette; the theme and panel
size are kept in the webview's local storage. Shortcuts for the panel's tabs
are ⌘1–3 on macOS, which takes ⇧⌘3 for screenshots, and Ctrl+Shift+1–3
elsewhere, where Ctrl alone belongs to the agent.

Also new: the last 8 projects opened are listed on the welcome screen and in
the project menu (with Running from the daemon's session list); a project that
is already running when opened shows its terminal without Start; Stop calls
`POST /v1/sessions/{id}/stop`; and a folder dropped on the window opens. Fonts
are the system's: the CSP allows no web fonts.

## D66. Start makes the helper image; it is static binaries on `scratch`

The helper image (`fortling-proxy`: the egress proxy that runs beside each
sandbox, and the preview relay copied into sandboxes) had to be built by hand
with `scripts/build-images.sh` before the first Start, which failed otherwise.
It still is never pulled (D34): a registry name, Docker Hub's or npm's, could
be taken by someone else, and this image holds the real secrets and enforces
the allowlist. Instead fortling makes it itself, on the first Start of a
session that needs the proxy or previews:

- **Static binaries, no OS.** The proxy and relay are built for musl, fully
  static (`rust:1-alpine`, `+crt-static`), into a `FROM scratch` image: no
  shell, libc or other files. musl resolves names itself from the
  `/etc/resolv.conf` Docker mounts, and the proxy's TLS roots are compiled in.
- **Releases** compile the Linux binaries (amd64, arm64) into `fortling`
  (`build.rs`, `FORTLING_HELPER_BINARIES`, made by `scripts/build-helpers.sh`).
  Start sends them with a four-line Dockerfile and the engine assembles the
  image offline in about a second, for the architecture the engine reports.
  The tag carries a hash of the binaries (`fortling-proxy:<version>-<hash>`),
  so an image from another build is never reused.
- **Development builds** carry no binaries and build `images/proxy/Dockerfile`
  from the checkout they were built in (Cargo manifests and `crates/`,
  `app/src-tauri/` without build output): a few minutes, once. The engine API
  runs the classic builder, so the daemon drops the BuildKit-only
  `--mount=type=cache` options. The tag is `fortling-proxy:<version>`, the
  one `scripts/build-images.sh` (CI, the test VM) also makes; after changing
  the proxy, remove that image or rerun the script.
- Only Start builds, one build at a time. Background recreation does not (from
  source it takes minutes); a missing image there is an error that says Start
  builds it. `FORTLING_PROXY_IMAGE` still names an image to use as is.

## D67. Settings › Secrets shows the sign-in's secret, read-only

The agent sign-in (M5.5) adds a secret at resolve time, so the Secrets
section, which lists only agent.yaml's entries, looked empty while the agent
did get a credential. The section now also shows each secret whose `from`
comes from the user layer: its name, the hosts it is sent to, "From your
sign-in", and a link to Connect. It is not a form field: nothing in it is
saved, since writing it would put the user's credential reference into the
repo's agent.yaml. The view is read again when the sign-in changes; unsaved
edits stay.

## D68. A new agent.yaml: four choices, the rest in Settings

The review sheet (D62) let the person pick only the agent; preset, image and
hosts were whatever detection and the template said, and changing them meant
creating the file first. The sheet now offers what is worth deciding before the
file exists: agent, preset (each with what it allows, read from the preset
itself), image (with the file that suggested it; any other image can be named)
and allowed hosts, prefilled with the detected registries. A second full form
was rejected: Settings already is one, generated from the schema.

- The choices are inputs of the template (`init::Choices`), not edits made
  afterwards, so the commented-out lines show the chosen preset's values.
- The UI sends choices, never YAML. As before, the backend renders the file
  again on Create and writes it only if it matches what was shown.
- Being chosen here approves nothing: Start still asks about access beyond the
  baseline.
- `fortling init` takes the same choices as `--preset`, `--image` and
  `--allow`. `--allow` adds to the detected registries; the sheet can also
  remove them.
- CPU and memory are no longer pinned. All presets have the same values today,
  so nothing changes, but the preset now decides. Setting one field of a
  commented-out `# resources: { ... }` in Settings replaces that line with a
  block holding only that field.

## D69. Customize edits the new agent.yaml in Settings before it is written

The create dialog's Customize (D68) opens the draft in the Settings form. Its
edits are the form's usual field changes, kept with the dialog's choices
(`InitChoices.changes`); the backend applies them to the rendered template on
every preview and again on Create, so the file written is still the one shown
and YAML never comes from the UI.

- The dialog shows what the resulting file says, not what was picked earlier.
  Picking a value there drops Customize's edits of that field; picking another
  agent drops all edits under `agent`, since command, version and env belong
  to the agent.
- There is no diff step: the dialog shows the whole file.

## D70. Start without an agent.yaml offers a new one

Deleting agent.yaml while its project was open made Start fail with "run
`fortling init` there first". Start now answers that the file is missing
(`OpenResult::NoSpec`) and the app shows the create dialog. "Not now" keeps the
project open, with a button to reopen the dialog; when a folder is first opened,
"Don't create" still closes it (D62). Creating the file does not start the
agent: the person reads the result and clicks Start (D59).

The dialog does not offer to add agent.yaml to `.gitignore`. The file is meant
to be committed: it is the project's sandbox definition, it holds secret
references rather than values, and what it grants needs approval on each
machine.

## D71. Clients start the daemon; nobody runs `fortling daemon` by hand

Users had to keep `fortling daemon &` running themselves. Now the CLI and the app
start it when nothing listens on the socket (`crates/client/src/launch.rs`): the CLI
runs its own binary, the app the `fortling` next to its own.

- **It outlives its client**, in its own process group, so agents keep running when
  the app or the terminal closes. Its output goes to `daemon.log` in the state
  directory; if it fails to start, the client shows the end of that log.
- **One daemon:** it holds a lock file next to the socket for its lifetime, taken
  before it reads any state. Clients starting at once end up sharing one daemon.
- **Environment:** the daemon has the environment of whichever client started it,
  which matters for `env://` secrets and `DOCKER_HOST`. To choose it, run
  `fortling daemon restart` from a shell that has them.
- **Updates:** the running daemon stays on the old version. Restarting it ends the
  agents' terminals (D36), so nothing does that alone: the app shows a notice with
  "Restart now", and `fortling up` and `status` warn. `fortling daemon stop` and
  `restart` use `POST /v1/shutdown`. An open app starts a stopped daemon again.
- **Docker may start later:** the Docker driver connects when first used instead of
  only at startup, and says to install or start Docker when it can't.

Rejected: a systemd user unit or launchd agent (per-platform setup, and it would run
for people who aren't using fortling); running the daemon inside the app (agents
would end with the window).

## D72. Releases: version tags, one package, drafts

Pushing `v<version>` runs `release.yml` ([RELEASING.md](RELEASING.md)); a person
publishes the draft it makes. Rejected: a production branch, which adds merges to keep
in step and still needs tags to name versions.

- **One package:** the `.deb` and `.rpm` hold the app, the CLI and the daemon, with
  the helper binaries compiled in (D66). `scripts/check-package.sh` checks each on a
  clean system before the draft exists. Docker stays separate; the `.deb` recommends
  it, so `apt` installs it unless one is there.
- **No AppImage:** it runs from a temporary mount that goes away with the app, and the
  daemon must outlive the app.
- **Built on Ubuntu 22.04** (in a container, since GitHub is retiring that runner), so
  the binaries need glibc 2.35 or newer. Tauri's webview needs WebKitGTK 4.1, which
  sets about the same floor.
- **Only GitHub's own actions, and no build cache**, in the release workflow: its
  output is what users run.

## D73. File › New Window: one project per window

To work on several projects, people had to switch projects in the one window or
start a second copy of the app. File › New Window (Cmd/Ctrl+Shift+N) opens an
empty window next to the active one. The daemon already ran several sessions;
this is all in the app (`app/src-tauri/src/windows.rs`).

- **A project is shown by one window.** Opening it in another brings the first to
  the front: two terminals on one agent is not a second agent.
- **Launch reopens the projects of all windows** (D63 reopened one). Closing a
  window forgets its project, except the last window's: closing that one quits the
  app. Quitting keeps them all. `projects.json` lists them in `open`.
- **IPC is still granted by webview label:** `main` and `main-*`, the windows' UI.
  Each window has its own preview webview, `preview-<window>`, which matches
  neither and gets nothing (D44).
- **A second copy of the app** (Linux launchers start one) opens an empty window and
  doesn't touch the list; a lock file in the config folder tells them apart. The two
  copies don't know each other's windows. Handing over to the first copy
  (`tauri-plugin-single-instance`) would fix that, for another dependency.

Rejected: project tabs, which can't show two agents side by side.

## D74. Attachments: copied in by a person, pasted as a path

An agent CLI gets only terminal input, and it cannot see the host's clipboard or
files. So a screenshot is copied into the sandbox and its path there is pasted into
the terminal; the person writes the question and presses Enter. `fortling send
<file>...` does the copying from a shell and prints the paths (`fortling attach` was
taken: it opens the terminal).

- **Only a person starts a transfer.** Nothing in the sandbox can ask for one or read
  the clipboard, so D38 stands. The app reads the clipboard in Rust, only on a paste
  without text or with files.
- **Contents, not mounts.** The client sends a tar archive to `POST
  /v1/sessions/{id}/attachments`. The daemon accepts only regular files and folders
  with plain relative paths, builds a new archive from them, and unpacks it with an
  ordinary exec of `sh` and `tar`: no driver-specific copy, and no host path in the
  sandbox. An image without `tar` cannot take attachments.
- **Where:** `/tmp/fortling-attachments/<time>/<name>`, a tmpfs: never in the repo, gone
  when the sandbox stops. At most 25 MB per file and 200 MB per sandbox.
- **Names:** top-level names keep letters, digits and `._-+=@,`; the rest becomes `_`.
  They are typed into a terminal, where a control character would be a key press. The
  daemon composes the path; the sandbox's output is never pasted.
- **Files already in the workspace** are not copied; the CLI prints their `/workspace`
  path.
- **Visible:** each copy is an `attach` entry in the session log. The agent can send what
  it is given to any host its egress policy allows, so `send` asks before files whose
  name suggests credentials (`.env`, SSH keys, ...). That is a reminder, not a filter.

- **Dropping on the app** depends only on whether a project is open. With one open,
  files are attached and never opened as a project; with none, a folder opens as one.

- **Folders** are copied as they are now; later changes on either side stay there, and the
  app and CLI say so. `.git` and `node_modules` are left out, as is the workspace itself
  if it is inside. Links are not followed: one could lead anywhere on the computer. The
  limits (also 2000 files and folders) are checked before anything is read, so a folder
  arrives whole or not at all.

- **Copied files** paste like dropped ones, although file managers also put their names on
  the clipboard as text. Text with a picture of it (spreadsheets) pastes as text. The
  Attach button opens the file picker; folders are dropped or pasted.

Not yet: copying out of the sandbox.

## D75. GitHub access: a per-repository token the user connects

`agent.yaml` may name one repository (`github: { repository: owner/name }`).
Each user connects a token for it, kept in their keychain under
`fortling/github/<owner>/<name>`, and fortling adds it as the `GH_TOKEN` secret,
bound to `github.com` and `api.github.com`. Naming or changing the repository
widens access, so it needs approval, unlike the agent's own sign-in (D49). git
is configured through the environment (`.git/config` is read-only): it uses
`gh auth git-credential` and rewrites SSH remotes to HTTPS. A `GH_TOKEN` the
repo defines itself wins.

Projects that name a repository get `gh` as an image layer: a pinned release,
checked against the SHA-256 from its checksums file, downloaded during the image
build and never inside a sandbox. Images outside the catalog get a warning
instead.

The app never asks anyone to type the repository: it offers the project's
github.com `origin` remote, and writes the line when the person connects.
Disconnecting removes only that person's use of their token; the line, which a
team shares, stays until removed from the project.

Rejected: SSH keys or agent forwarding (they reach everything the key reaches,
and the proxy does not carry SSH); taking the repository from the git remote
(approval would not be bound to it). Sign-in through a GitHub App is left for
later.

## D76. Saving replaces a keychain item this build cannot read

macOS ties permission to read an item to the program that saved it, and
development builds change with every rebuild. The `keyring` library updates an
item only after reading it and otherwise adds one, so saving over an item it was
refused failed with "already exists", leaving no way to enter a new token. On
that error the store deletes the item (which does not read it) and adds it
again. Only a person saving a value takes this path.

## D78. Any image can be used; `up` adds the agent CLI if it lacks it

The catalog images are the recommended ones, and `runtime.image` may name any
other. fortling makes no claim that either is safe. For a catalog agent, `up`
reads the image's ID (pulling it only if the engine lacks it) and looks inside a
throwaway container for `sh`, the agent's binary, the C library and `git`. An
image without `sh` is an error, and one without `git` gets a warning.

An image that has the binary is used as it is. Otherwise `up` builds a layer on
it: npm installs the CLI in a `node:24` stage (Debian or Alpine, to match the
image), and the result is copied to `/opt/fortling` with its own Node, so the
image's tools and `PATH` order stay as they are. The image's ID is part of the
Dockerfile, so a changed image is built on again. The version is chosen, pinned
and updated as for catalog images (D46), and the new one applies at the next
`up`. A failed build fails `up`. `custom` agents keep the image as it is.

`gh` (when `github` is set) is added only where `dpkg` and `curl` exist;
elsewhere there is a warning. Preparing a custom image can run programs from it
outside the sandbox's egress rules (see [ROADMAP.md](ROADMAP.md), Security).

After starting a sandbox on an image outside the catalog, `up` runs
`command -v` for `agent.command` in it, with the agent's environment. If the
command is the catalog agent's own binary, it is also asked for its
`--version`. The session status says whether the CLI was installed by fortling,
comes from the image, or is missing, and the app's header shows it. A missing
command is a warning: the sandbox itself works, and `fortling exec` can be used
to look into it. No answer within 10 seconds counts as not known. The output
comes from the image, so only an exact version is taken from it. Updates are not
offered for a CLI the image brings, since fortling cannot replace it there.

## D79. macOS releases are signed with a Developer ID and notarized

The release workflow builds macOS packages for arm64 and x86_64, signs them with
a Developer ID Application certificate and has Apple notarize them. Gatekeeper
blocks unsigned downloads, Homebrew casks included, and the keychain keeps its
"Always Allow" approval across updates only with a stable signature. The signing
secrets are in the GitHub environment `release` ([RELEASING.md](RELEASING.md)).

Rejected: the Mac App Store, since its sandbox does not suit a tool that runs a
daemon and drives Docker; stripping the quarantine attribute in a Homebrew tap,
which skips Gatekeeper for every user and leaves the keychain prompts; and
ad-hoc signing, which Gatekeeper does not accept.

## D80. A user's own files, and a note about fortling, reach the agent

Personal instructions and reference files live outside the repo,
and the agent has no way to learn how fortling works.

**Choosing files.** Settings take a list of any number of files and folders.
Each entry is either *instructions* (a text file up to 256 KiB) or *reference
files* (a file or folder). The list is kept in
`<state>/settings.json`, as the sign-in choice is (D49), and `agent.yaml` cannot
add to it, so a repo cannot ask for a user's files. Changing the list needs no
approval.

**Copies, not live mounts.** At each `up`, fortling copies the entries into its
state directory, inside a folder only the user can enter, and mounts the copies
read-only.
The agent sees only what was checked. A live mount would show a sensitive file
as soon as it was added to a shared folder, a single-file mount can go stale
when an editor saves by renaming, and a symlink leading outside a mounted folder
dangles. The cost is that edits apply at the next `up`. What is mounted is
rewritten in place, so new contents never recreate the sandbox. The daemon's
own reconciling never copies: it mounts what the last `up` wrote. Sandboxes
from an earlier version are recreated once, at their next `up`.

**What can be shared.**

- The credential locations of D22, and folders containing them, are refused.
  The exception is a fixed list of instruction files inside agent folders, such
  as `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md` and `~/.gemini/GEMINI.md`.
- Each symlink is followed only if its target passes the same checks.
- Files that look secret by name (`.env`, `*.pem`, `id_rsa`) or contain
  recognizable tokens are left out unless the user includes them.
- Before saving, Settings lists the files to be shared and marks the flagged
  ones. The check runs again at each `up`; a newly flagged file is left out,
  with a warning.

The check cannot recognize every secret, such as a password written in notes.
`.git` and `node_modules` folders are skipped, the limits of attachments (D74)
apply, and every `up` warns about each flagged file it leaves out. Files that an
instruction file imports by relative path are not followed.

**The warning in Settings.** It is shown up front, where entries are added, not
only when saving:

> The agent can read everything in the files and folders you add, including files
> you add to them later, and can send it to its model provider or any allowed
> host. Secret detection will miss some things.

Files added to a shared folder later are shared at the next `up` without a
further prompt, if they pass the checks. Holding them until the user accepts
them was rejected in favor of this warning.

**The fortling note.** fortling writes it for each session, with or without user
files. It explains how to work with fortling, not only that the agent is in a
sandbox:

- what fortling is, and the session's preset, allowed hosts and mounts;
- that secrets are placeholders, and what persists across restarts;
- how approvals work, and that the agent cannot edit `agent.yaml`, so it should
  give the user the exact lines to add;
- where to find the schema and docs, shipped read-only in the sandbox so that
  they match the installed version;
- which reference files are shared, and where.

The note guides the agent. The proxy and the mounts do the enforcing.

**Delivery.** The note and the instruction entries, in the listed order, make
one file, mounted where the agent reads instructions, so it also applies to an
agent started by hand. Reference files appear under `/mnt/ro/user/<name>`
(`notes-2.md` on a name clash), and the schema and docs under
`/usr/share/fortling`. The targets:

| Agent | Target in the sandbox |
|---|---|
| Claude Code | `/etc/claude-code/CLAUDE.md` |
| Codex | `~/.codex/AGENTS.md` |
| Gemini CLI | `~/.gemini/fortling.md`, imported by `~/.gemini/GEMINI.md`, which stays writable for saved memories |
| opencode | `~/.config/opencode/AGENTS.md` |

A mount over a file in the agent's home hides the one in the home volume (D47)
while the sandbox runs. The targets are compiled in rather than read from the
agent catalog (D51), so that a catalog update cannot place a user's files
elsewhere. A `custom` agent, or one a catalog update adds, has no target: it
gets the reference files only.

**First version.** Instruction and reference files. Skills and commands can
follow. Agent settings, hooks and MCP configuration are left out: they often
hold tokens, and real secrets do not enter the sandbox.
