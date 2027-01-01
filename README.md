# fortling

**Run AI coding agents in a sandbox, declared by a file in your repo.**

fortling runs Claude Code (and Codex, Gemini CLI, opencode) inside a container
on your machine, with security defaults you'd otherwise have to build yourself:

- **Nothing leaves by default.** All network traffic goes through a
  per-sandbox egress proxy that allows only the hosts you list. Every request is
  logged, allowed or blocked, with the rule that decided.
- **Real secrets never enter the sandbox.** The agent sees a random placeholder.
  The proxy swaps in the real value from your OS keychain, only on requests to
  the hosts that secret is bound to. Sent anywhere else, the placeholder is
  worthless.
- **Only your repo is mounted.** Read-write at `/workspace`, with `.git/hooks`
  and `.git/config` read-only because your host runs them. Nothing else from
  your machine, unless you share it yourself.
- **You approve anything that widens access.** An edit to `agent.yaml` that
  allows a new host, mounts a path or adds a secret waits for your approval,
  whoever made it. Narrowing edits apply right away.

It's local-first: a CLI and a desktop app (Tauri), which start a background
daemon when they need it. The app has the agent's terminal, a live preview of
the dev servers it starts, an activity log, and a settings form for `agent.yaml`.

> **Status: early release.** Claude Code is tested end to end
> on Linux (Docker and gVisor) and macOS (Docker). Codex, Gemini CLI and
> opencode are in the agent catalog but not yet tested end to end. Expect
> rough edges, and breaking changes to `agent.yaml` before 1.0.

## How it works

```
 agent.yaml (in your repo)          desktop app / CLI
        │                                  │  local Unix socket (HTTP + WebSocket)
        ▼                                  ▼
 ┌─────────────────────────── fortling daemon ──────────────────────────────┐
 │ resolve: preset → agent.yaml → profile → your sign-in, with provenance   │
 │ diff against what you approved; widening waits for you                   │
 │ reconcile through a driver interface (Docker today; gVisor optional)     │
 │ keychain read only when you click Start; values go to the proxy only     │
 └──────────────────────────────────────────────────────────────────────────┘
        │
        ▼
  ┌────────── sandbox ──────────┐      ┌──── egress proxy ────┐
  │ agent CLI in a terminal     │ ───▶ │ allowlist (DNS, TLS, │ ───▶ internet
  │ /workspace = your repo      │      │ HTTP), secret swap,  │
  │ placeholders, not secrets   │      │ event log            │
  └─────────────────────────────┘      └──────────────────────┘
```

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Every significant
choice, with its reasons and the alternatives rejected, is in
[docs/DECISIONS.md](docs/DECISIONS.md).

## `agent.yaml`

Commit `agent.yaml` with the project, so everyone who works on it gets the same
sandbox. It names secrets but never holds their values, and whatever it grants
beyond the baseline still needs your approval on your machine.

`fortling init` detects your stack and writes a commented starting point, like:

```yaml
version: 1
preset: standard        # strict | standard | open

agent:
  name: claude-code
  command: ["claude"]

runtime:
  image: base/node-24
  # resources: { cpus: 2, memory: 4Gi, timeout: 4h }  # the preset's values
  # isolation: gvisor   # stronger isolation (Linux); the strict preset's default

network:
  egress:
    allow:
      - registry.npmjs.org

# secrets:
#   NPM_TOKEN:
#     from: keychain://fortling/npm-token   # a reference; the value stays in your keychain
#     hosts: [registry.npmjs.org]         # the only hosts it is ever sent to

preview:
  ports: auto           # show dev servers the agent starts

profiles:
  ci:
    runtime: { isolation: gvisor }
```

The [JSON Schema](schema/agent.schema.json) documents every field.
`fortling resolve` prints the final values and which layer set each one.

## Requirements

- Linux or macOS. The Linux packages need glibc 2.35 or newer (Ubuntu 22.04+,
  Debian 12+, or a current Fedora).
- A Docker Engine (Docker Desktop, OrbStack, Colima, or Docker on Linux) that your
  user can access. Optional on Linux: [gVisor](https://gvisor.dev) (`runsc`) for
  the `gvisor` isolation tier. On macOS gVisor isn't available, and sessions fall
  back to `container` isolation with a warning.
- For stored credentials on Linux: a Secret Service keyring, such as GNOME Keyring.

## Install on macOS

Download the signed and notarized disk image for your Mac.

- [Apple Silicon (arm64)](https://github.com/propellostudio/fortling/releases/latest/download/fortling-macos-arm64.dmg)
- [Intel (x86_64)](https://github.com/propellostudio/fortling/releases/latest/download/fortling-macos-x86_64.dmg)

Open the disk image, drag **fortling** to **Applications**, then open it from
**Applications**. Make sure your Docker engine is running before starting an agent.

The release also provides a standalone archive for the command line.

```sh
arch=$(uname -m)
curl -fLO "https://github.com/propellostudio/fortling/releases/latest/download/fortling-macos-$arch.tar.gz"
tar -xzf "fortling-macos-$arch.tar.gz"
sudo install -d /usr/local/bin
sudo install "fortling-macos-$arch/fortling" /usr/local/bin/fortling
```

## Install on Linux

The `.deb` and `.rpm` packages contain everything: the desktop app, the `fortling`
command and its background daemon. These commands pick the package for the
machine's architecture (x86_64 or arm64).

**Debian, Ubuntu:**

```sh
arch=$(uname -m | sed 's/aarch64/arm64/')
curl -fLO "https://github.com/propellostudio/fortling/releases/latest/download/fortling-linux-$arch.deb"
sudo apt install "./fortling-linux-$arch.deb"
```

**Fedora:**

```sh
arch=$(uname -m | sed 's/aarch64/arm64/')
sudo dnf install "https://github.com/propellostudio/fortling/releases/latest/download/fortling-linux-$arch.rpm"
```

**Without a desktop** (the command and daemon only):

```sh
arch=$(uname -m | sed 's/aarch64/arm64/')
curl -fL "https://github.com/propellostudio/fortling/releases/latest/download/fortling-linux-$arch.tar.gz" | tar -xz
sudo install "fortling-linux-$arch/fortling" /usr/local/bin/
```

To update, install the newer package the same way. The
[releases page](https://github.com/propellostudio/fortling/releases) has every
version, release notes and `SHA256SUMS`.

## Quick start

With the desktop app: open fortling, choose a repository and click Start. It offers
to create an `agent.yaml` if there is none, and asks for the agent's sign-in.
For another project at the same time, use File › New Window.

With the command line:

```sh
# Sign in once (per user, not per repo). The token goes to your keychain.
claude setup-token                   # on the host, with a Claude subscription
fortling auth connect claude-code

cd ~/code/your-project
fortling init                        # writes agent.yaml
fortling up                          # builds images (a few minutes the first time) and starts
fortling attach                      # the agent's terminal; Ctrl-] detaches
```

### Build from source

Needs Rust 1.88+, and Node.js 22.6+ for the desktop app:

```sh
git clone https://github.com/propellostudio/fortling.git && cd fortling
cargo build                          # target/debug/fortling
cd app && npm ci && npm run tauri dev
```

The app uses the `fortling` binary built in the first step to start the daemon. On
Linux it also needs the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/#linux).

### CLI

```sh
fortling init | validate | resolve [--profile p]    # write, check, explain agent.yaml
fortling up [--yes]                                 # create or update the sandbox; asks before widening
fortling attach                                     # the agent's terminal
fortling exec -- <cmd>                              # run a command inside
fortling send <path>...                             # copy files or folders in for the agent; prints their paths
fortling status                                     # phase, expiry, pending edits
fortling previews                                   # dev servers and their preview URLs
fortling logs [--type command|file|network|secret|blocked|warning]
fortling allow <host>                               # allow a blocked host (shows the diff first)
fortling stop | down [--purge]                      # stop, or remove (with its caches)
fortling auth [connect <agent>]                     # agent sign-in
fortling files [add <path>... | remove <path>...]   # your own files, shared read-only with agents
fortling secrets set|check                          # project secrets in the keychain
fortling agents [update <agent>]                    # agent CLI versions
fortling catalog                                    # the agents fortling knows
fortling daemon stop | restart                      # the background daemon (starts by itself)
```

## Desktop app

- **Terminal:** the agent, running in the sandbox. Detach and reattach freely.
  Paste a screenshot, or paste or drop files and folders: they are copied into the
  sandbox, with their paths in the prompt.
- **Preview:** dev servers the agent starts (`npm run dev`), live, with hot
  reload. A page without its own live reload is reloaded when its source files
  change. Also at `http://<session>-<port>.localhost:7770/` in your browser.
- **Activity:** commands, file changes, network requests (blocked ones show the
  rule and offer "Allow this host"), and which secrets were used where.
- **Settings:** a form for `agent.yaml`, generated from the schema. Each field
  shows which layer set it. Saving shows the diff and keeps your comments.
- **Access:** what the sandbox may reach and use, in plain words.
- **Personal files:** instructions and reference files of your own, shared read-only
  with the agent in every project (Settings, or `fortling files`). The agent can
  read all of them and send them to its model provider or any allowed host.
  Credential locations are refused, and files that look secret are left out
  unless you include them; that check will miss some things.

## Known limitations

- Linux packages are unsigned. `SHA256SUMS` lists their checksums.
- On macOS, development builds aren't code-signed, so the keychain asks again
  after every rebuild.
- Shell commands in the activity log come from a hook inside the sandbox: bash
  only, and the agent could tamper with it. Network and file events are
  recorded outside the sandbox.
- Agent catalog updates must be signed, and no signing key is configured yet,
  so `fortling catalog update` refuses every update ([docs/CATALOG.md](docs/CATALOG.md)).
- Codex, Gemini CLI and opencode sign in with API keys only.
- Base images are pinned by tag, not digest.
- Not built: cloud sandboxes, a team console, Windows, microVM isolation.

The full list, by milestone, is in [docs/DECISIONS.md](docs/DECISIONS.md), and
what's planned next in [docs/ROADMAP.md](docs/ROADMAP.md).

## GitHub

To let an agent push and open pull requests, use **Connect GitHub** in the app:
when creating `agent.yaml`, or by naming the repository in Settings. It takes a
fine-grained token limited to that repository (Contents, Pull requests and
Issues read and write, Actions read), kept in your keychain. The sandbox sees
only a placeholder. Contents access includes pushing to the default branch and
creating tags, so protect those with GitHub rulesets.

## Contributing

Contributions are welcome. For anything large, open an issue first so we can
agree on the approach.

Comments and docs use two kinds of reference: M0 to M7 are the milestones in
[docs/MVP.md](docs/MVP.md), and D1, D2, ... are entries in
[docs/DECISIONS.md](docs/DECISIONS.md).

### Layout

```
crates/fortling       daemon + CLI (one binary): sessions, images, previews, activity log
crates/spec           agent.yaml: parse, validate, merge with provenance, comment-keeping edits
crates/proxy          the egress proxy (DNS, TLS, HTTP; secret substitution)
crates/driver*        the sandbox driver interface, the Docker driver, a fake for tests
crates/policy         what counts as widening access
crates/secrets        keychain:// and env:// references
crates/catalog        the agent catalog (catalog/agents.json) and its signatures
app/                  desktop app: Tauri 2 + Svelte 5
schema/               agent.schema.json
images/               base images (node, python, go) and the helper image (proxy, relay)
```

### Build and test

```sh
cargo test                                   # everything that needs no Docker, proxy security logic included
cargo clippy --all-targets -- -D warnings
cargo deny check                             # licenses and advisories

# Docker + gVisor suites (Linux with Docker; set FORTLING_REQUIRE_GVISOR=1 to require gVisor):
scripts/build-images.sh
FORTLING_REQUIRE_DOCKER=1 cargo test -p fortling --test lifecycle --test security \
  --test agent --test preview_docker --test cache_docker --test activity_docker --test helper_docker \
  -- --test-threads=1
# On macOS, run them in a Linux VM: docs/TEST_VM.md

cd app && npm ci && npm run check && npm test && npm run build
```

`.github/workflows/ci.yml` runs all of these.

### Ground rules

- **Security defaults are not negotiable.** Never weaken one to make a test
  pass. The security suite (`crates/fortling/tests/security.rs`) blocks
  releases. If something can't be done on a platform, detect it, degrade with a
  clear warning, and record it.
- **`agent.yaml` is the source of truth.** The CLI and app read and write it,
  and keep no state it doesn't.
- **Runtime-neutral:** nothing above the driver interface may depend on Docker.
- **Record significant decisions** in `docs/DECISIONS.md`: what, why, and what
  you rejected.
- **Dependencies:** Apache-2.0-compatible licenses only (`cargo deny`,
  `scripts/check-npm-licenses.mjs`). Keep the frontend's dependencies minimal.
- Write tests alongside code.

## Security

The security model is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/DECISIONS.md](docs/DECISIONS.md) (D29–D33 cover egress and secrets).
Please report vulnerabilities privately through GitHub's "Report a
vulnerability" (the repository's Security tab), not in public issues.

## License

[Apache-2.0](LICENSE)
