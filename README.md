# agentd

Run AI coding agents (Claude Code, Codex, Gemini CLI, OpenCode) in sandboxes,
declared by an `agent.yaml` in your repo. Secure by default: egress is denied,
only the workspace is mounted, and real secrets never enter the sandbox.

**Status: M1.** The daemon runs sandboxes from `agent.yaml` (Docker, optional
gVisor), reconciles edits, asks before widening access, and enforces timeouts.
Sandboxes have no network yet: egress control and the secret broker are M2. See
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/DECISIONS.md](docs/DECISIONS.md).

## Try it

```sh
cargo build
cd path/to/your/repo
/path/to/agentd/target/debug/agentd init       # writes agent.yaml for the detected stack
agentd validate                                # schema + merge checks
agentd resolve [--profile ci] [--format json]  # final values, and which layer set each
agentd schema                                  # prints schema/agent.schema.json

agentd daemon &                                # needs Docker (DOCKER_HOST or default socket)
agentd up                                      # create/update the sandbox; asks before widening
agentd exec -- ls /                            # run a command inside (-t for a terminal)
agentd status                                  # phase, resources, expiry, pending edits
agentd stop | agentd down                      # stop (keep) or remove
```

## Develop

```sh
cargo test                        # spec + CLI (no system libraries needed)
cd app && npm ci && npm run check && npm run build
npm run tauri dev                 # desktop app; on Linux needs libwebkit2gtk-4.1-dev
```

Licensed under Apache-2.0.
