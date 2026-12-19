# agentd

Run AI coding agents (Claude Code, Codex, Gemini CLI, OpenCode) in sandboxes,
declared by an `agent.yaml` in your repo. Secure by default: egress is denied,
only the workspace is mounted, and real secrets never enter the sandbox.

**Status: M7 (MVP complete).** The daemon runs sandboxes from `agent.yaml` (Docker, optional
gVisor), reconciles edits, asks before widening access, and enforces timeouts.
A sandbox's only way out is its own egress proxy: allowed hosts only, every
request logged, and secrets swapped in from your keychain only on requests to
their bound hosts. The sandbox only ever sees placeholders. The desktop app (or
`agentd attach`) opens the agent's terminal: Claude Code running in the sandbox,
editing your repo through `/workspace`. When the agent starts a dev server, it
appears in the preview pane beside the terminal, hot reload included, at
`http://<session>-<port>.localhost:7770/` (also openable in your browser). The
bottom drawer shows the session's activity (commands, file changes, requests,
secret use; "allow this host" on a blocked request), a settings form for
`agent.yaml` (each field shows which layer set it; saving shows the diff and
keeps your comments), and the resolved spec. See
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

scripts/build-images.sh                        # once: builds the helper image (proxy + preview relay)

agentd daemon &                                # needs Docker (DOCKER_HOST or default socket)
claude setup-token                             # on the host, with a Claude subscription
agentd auth connect claude-code                # paste that token (no echo); once per user, not per repo
agentd auth                                    # which agents are signed in, and with what
agentd secrets check                           # do all of agent.yaml's secrets resolve?
agentd up                                      # create/update the sandbox; asks before widening
                                               # (first run builds base/<image> + the agent CLI: 1–3 min)
agentd attach                                  # the agent's terminal (Ctrl-] detaches; it keeps running)
agentd exec -- ls /                            # run a command inside (-t for a terminal)
agentd status                                  # phase, resources, expiry, pending edits
agentd previews                                # dev servers in the sandbox and their preview URLs
agentd logs [--type blocked]                   # session log: commands, file changes, requests (allowed/blocked + rule), secret use
agentd allow github.com                        # add a blocked host to agent.yaml (shows the one-line diff first)
agentd stop | agentd down                      # stop (keep) or remove; home and caches are kept
agentd down --purge                            # also remove this repo's home and cache volumes
agentd agents [--latest]                       # agent CLI versions (latest asks npm)
agentd agents update claude-code               # install the latest; sessions switch at the next `up`
agentd catalog                                 # the agents agentd knows (built-in or signed update)
agentd catalog update <file|https url>         # install a signed catalog update (<source>.sig alongside)
```

## Develop

```sh
cargo test                        # everything that needs no Docker (proxy security logic included)
TEST_VM=agent@<vm> scripts/test-vm/run-tests.sh   # Docker + gVisor suites: M1, M2 security, M3 terminal, M4 previews, M5 caches, M6 activity (docs/TEST_VM.md)
TEST_VM=agent@<vm> scripts/test-vm/check-app.sh   # Tauri backend clippy + tests in a Linux build container
cd app && npm ci && npm run check && npm test && npm run build
npm run tauri dev                 # desktop app; on Linux needs libwebkit2gtk-4.1-dev
```

Licensed under Apache-2.0.
