# agentd

Run AI coding agents (Claude Code, Codex, Gemini CLI, OpenCode) in sandboxes,
declared by an `agent.yaml` in your repo. Secure by default: egress is denied,
only the workspace is mounted, and real secrets never enter the sandbox.

**Status: M0.** The spec, schema and spec commands work. The daemon and sandboxes
come next. See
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
```

## Develop

```sh
cargo test                        # spec + CLI (no system libraries needed)
cd app && npm ci && npm run check && npm run build
npm run tauri dev                 # desktop app; on Linux needs libwebkit2gtk-4.1-dev
```

Licensed under Apache-2.0.
