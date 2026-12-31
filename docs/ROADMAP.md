# Roadmap

What's left: project setup, release engineering, security, then product work. Known limits
of what's built are in [DECISIONS.md](DECISIONS.md), under each milestone.
Contributions to any of these are welcome; please open an issue first.

## Project setup

- [ ] **Project URL.** The schema's `$id` (`https://fortling.dev/schema/agent.schema.json`)
      and the app identifier (`dev.fortling.app`) use a placeholder domain.
      Replace them with the project's URL once there is one.
- [ ] **Desktop app on macOS:** test every view by hand, Settings included; CI
      only builds the app and runs its unit tests.

## Release engineering

- [ ] **macOS release builds** (arm64, x86_64) of the CLI/daemon and the app, in
      the same workflow. Linux is done (D72).
- [ ] **macOS signing and notarization** with a Developer ID. Without a stable
      signature, the keychain asks for access again after every update
      (twice per Start when "Allow" is clicked rather than "Always Allow").
- [ ] **Development signing on macOS:** a script that signs each local build
      with a self-signed code-signing certificate the developer creates, so
      "Always Allow" survives rebuilds.
- [ ] **Pin base images by digest** (`node:24-bookworm-slim`,
      `python:3.13-slim-bookworm`, `golang:1.25-bookworm`); they're pinned by tag.
- [ ] **Agent catalog signing.** The maintainers create the signing key pair
      outside this repository and add only the public key to `TRUSTED_KEYS`;
      decide where signed catalogs are published and set a default update URL
      ([CATALOG.md](CATALOG.md)). Until then, `catalog update` refuses every update.

## Security

- [ ] **Limit the network while preparing a custom image.** Building the agent's
      CLI onto a user-named image can run programs from it (`ONBUILD`, the probe,
      the final version check) outside the sandbox's egress rules. A hostile
      image named by a repo's `agent.yaml` could reach the local network this
      way, though no project files or secrets are present.

## Product

- [ ] **Your own files in the sandbox, and a note about fortling.** Choose files
      and folders in Settings to share read-only with the agent, with an upfront
      warning that it can read everything in them, files added later included.
      Credential locations are refused, and files that look secret are left out
      unless you include them. fortling also tells the agent how it works (D80).
- [ ] **Copying files and images out of the sandbox** (the reverse of D74); their
      content is untrusted.
- [ ] **Other agents end to end:** test Codex, Gemini CLI and opencode the way
      Claude Code is tested, and add their account sign-in (they take API keys
      only today).
- [ ] **Say what Start is waiting on.** The first Start builds the image
      (1–3 minutes) and the app shows only "Starting…"; it also waits silently
      on the macOS keychain prompt. Show build progress and "waiting for
      keychain access".
- [ ] **Catalog in the app:** a view of the agents and an update button (the
      CLI has both).
- [ ] **Catalog key rotation and revocation** beyond shipping a new release.
- [ ] **Garbage-collect old agent layers** (today: `docker image prune` with
      the `dev.fortling.agent` label).
- [ ] **Persist the preview host-rewrite toggle** in `preview.ports[].rewriteHost`;
      it resets when the daemon restarts.
- [ ] **Activity log coverage:** shell commands come from a bash hook inside
      the sandbox; `sh`, other shells and programs started directly are not
      seen.
- [ ] **Settings form:** it refuses edits it can't make while keeping the
      file's layout (unusual YAML), and asks for a hand edit; widen what it
      handles if people hit that often.

- [ ] **Apple toolchain through the host (unsafe, opt-in).** Sandboxes are
      Linux, so Xcode can't run in them. Let a sandbox ask the host to build and
      test with its Xcode, with a warning that says when it is used: build
      scripts and plugins run on the host, outside the sandbox and its egress
      rules.
- [ ] **Apple toolchain in a macOS VM.** The same, with Xcode in a disposable
      VM on a Mac host, so build code stays off the host. To evaluate: how to
      copy the project in and results out, run commands, and apply egress rules,
      using Virtualization.framework directly or a tool such as Tart or Lume.

## Later (out of the MVP's scope)

Cloud sandboxes, a team web console, SSO, microVM isolation, Mac and GPU
runners, attestations, a registry, Windows support ([MVP.md](MVP.md)).
