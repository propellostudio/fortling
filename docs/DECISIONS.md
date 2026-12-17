# Decisions

One entry per significant choice. Newest last. Each says what we chose, why, and
what would make us revisit it.

---

## D1. Rust workspace, Tauri 2, Svelte 5

Tauri is pinned to **2.x**: 3.0 is in alpha. TypeScript
is pinned to **5.9** because the current svelte-check does not yet accept TS 7.0.

## D2. One binary, `agentd`; Tauri backend is a daemon client

`agentd daemon` runs the daemon and the other subcommands are clients. From M1 the
Tauri backend talks to the same Unix socket as the CLI, so both paths share one API
and the app holds no state that `agent.yaml` does not. Spec-only commands (`init`,
`validate`, `resolve`, `schema`) run in-process and need no daemon.

**Socket path:** `$XDG_RUNTIME_DIR/agentd.sock` on Linux;
`~/Library/Application Support/agentd/agentd.sock` on macOS.

## D3. The app crate is a workspace member but not a default member

`app/src-tauri` needs system webview libraries (WebKitGTK on Linux) to compile.
Plain `cargo build` / `cargo test` cover `crates/*` only; `cargo test --workspace`
or `-p agentd-app` builds the app. CI builds it on macOS and Ubuntu.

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

## D6. `agentd init` writes only repo-specific values

The starter file pins the agent, image, CPU/memory, egress allow list, secret
reference and preview mode. Fields the preset owns (isolation, egress default,
timeout, mount, protected paths) are written as **comments** showing the preset's
value. Otherwise switching to `preset: strict` would do nothing, because the file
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
through the placeholder broker, API key first. No interactive OAuth inside the
sandbox.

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
They are logged as a distinct `host-exec-file` event, which the activity drawer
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

## D17. Development and test environment

**Development tools and tests never use the host's Docker socket**, because access
to it amounts to root on the host. Docker- and
gVisor-backed tests skip with a clear message when no engine is reachable. They will
run against a dedicated OrbStack Linux VM reached through `DOCKER_HOST`. Once
that VM exists, the M2 security tests must run and pass there before a milestone
counts as done, as must the gVisor tier tests. gVisor on macOS degrades to
`container` isolation with a clear warning.

## D18. License hygiene

The project is Apache-2.0. `deny.toml` (cargo-deny) and
`scripts/check-npm-licenses.mjs` allow only licenses compatible with distribution
under Apache-2.0, and CI runs both. MPL-2.0 is allowed as an unmodified
dependency.
