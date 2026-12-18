# agentd

Run AI coding agents (Claude Code, Codex, Gemini CLI, OpenCode) in sandboxes,
declared by an `agent.yaml` in your repo. Secure by default: egress is denied,
only the workspace is mounted, and real secrets never enter the sandbox.

**Status: M2.** The daemon runs sandboxes from `agent.yaml` (Docker, optional
gVisor), reconciles edits, asks before widening access, and enforces timeouts.
A sandbox's only way out is its own egress proxy: allowed hosts only, every
request logged, and secrets swapped in from your keychain only on requests to
their bound hosts. The sandbox only ever sees placeholders. See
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

scripts/build-proxy-image.sh                   # once: builds the egress proxy image locally
agentd secrets set keychain://agentd/anthropic-api-key   # stores a key (no echo)
agentd secrets check                           # do all of agent.yaml's secrets resolve?

agentd daemon &                                # needs Docker (DOCKER_HOST or default socket)
agentd up                                      # create/update the sandbox; asks before widening
agentd exec -- ls /                            # run a command inside (-t for a terminal)
agentd status                                  # phase, resources, expiry, pending edits
agentd logs                                    # egress log: allowed and blocked, with the rule
agentd stop | agentd down                      # stop (keep) or remove
```

## Develop

```sh
cargo test                        # everything that needs no Docker (proxy security logic included)
TEST_VM=agent@<vm> scripts/test-vm/run-tests.sh   # Docker + gVisor suites, incl. M2 security (docs/TEST_VM.md)
cd app && npm ci && npm run check && npm run build
npm run tauri dev                 # desktop app; on Linux needs libwebkit2gtk-4.1-dev
```

Licensed under Apache-2.0.
