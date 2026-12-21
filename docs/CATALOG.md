# The agent catalog

What fortling knows about each agent CLI lives in one JSON file, not in code
(M5.6, DECISIONS D51–D53). fortling ships `catalog/agents.json` compiled in, and
can install a newer, signed catalog without a new fortling release.

## Format (format 1)

```json
{
  "format": 1,
  "serial": 2,
  "agents": {
    "claude-code": {
      "label": "Claude Code",
      "command": ["claude"],
      "env": { "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1" },
      "npm": "@anthropic-ai/claude-code",
      "bin": "claude",
      "egress": ["platform.claude.com"],
      "credentials": [
        {
          "id": "subscription",
          "label": "Claude subscription",
          "env": "CLAUDE_CODE_OAUTH_TOKEN",
          "keychain": "keychain://fortling/claude-oauth-token",
          "how": "Run `claude setup-token` ... and paste the token it prints.",
          "hosts": ["api.anthropic.com"]
        }
      ]
    }
  }
}
```

| Field | Used by | Rules |
|---|---|---|
| `format` | everyone | Must be 1. A newer format needs a newer fortling. |
| `serial` | updates | Must be higher than the catalog in use. Increase it on every publish. |
| agent name (key) | `agent.name` | Lower-case letters, digits, `-`. Not `custom`. |
| `label` | app, CLI | Plain text, at most 64 characters. |
| `command`, `env` | `fortling init` | What a new `agent.yaml` gets. Env values: no quotes, backslashes or control characters. |
| `npm`, `bin` | CLI layer image | npm package and the binary it installs (`<bin> --version` must work). |
| `egress` | sign-in layer | Hosts the agent needs to start, without any credential. Exact host names. |
| `credentials[]` | sign-in | `id`, `label`, `how` (shown next to the paste field), `env` (the variable the agent reads), `keychain` (`keychain://fortling/<name>`), `hosts` (the only hosts the value is ever sent to; at least one). The first credential is the default. |

Unknown fields are ignored, so a catalog can add fields that a later fortling
reads.

**Credential hosts.** A host added to a credential's `hosts`, compared with
the built-in catalog, is not used until each user approves it at their next
`fortling up` (or by connecting that credential again). Start-up hosts in
`egress` apply without approval. Keep a credential's existing hosts when adding
a new one, or users' agents lose their sign-in until they approve.

## Publishing an update (maintainers)

The signing key is an Ed25519 PKCS#8 file kept offline: never in this
repository, never on a CI runner that builds pull requests. Its public key is
in `TRUSTED_KEYS` in `crates/catalog/src/lib.rs`.

1. Edit a copy of `catalog/agents.json`: increase `serial`, make the change.
2. Sign it:

   ```sh
   fortling catalog sign --key /path/to/fortling-catalog.pk8 agents.json   # writes agents.json.sig
   ```

   The command checks the file is a valid catalog and prints the public key it
   signed with, which must be the one in `TRUSTED_KEYS`.
3. Publish `agents.json` and `agents.json.sig` side by side (any https host).
4. Commit the same file as `catalog/agents.json`, so the next fortling release
   ships it built in.

Users install it with:

```sh
fortling catalog update https://<host>/agents.json   # reads agents.json.sig next to it
fortling catalog                                     # serial, source, agents, held hosts
```

**Creating the key.** No key is trusted yet (`TRUSTED_KEYS` is empty), so
this build accepts no updates. Create the key pair yourself, on the machine
where the private key will live (not in a container or on a CI runner),
for example `fortling catalog keygen ~/secure/fortling-catalog.pk8`: it writes the
private key (mode 0600) and prints the public key. Add only the public key to
`TRUSTED_KEYS`. Old fortling releases trust only the keys they shipped with.

## Local entries (users)

`<state dir>/catalog/local.json` (`~/Library/Application
Support/fortling/catalog/local.json` on macOS, `~/.local/state/fortling/catalog/local.json`
on Linux; `fortling catalog` shows `[local]` next to the agents it changes) holds whole agent entries that replace or add to the
catalog in use. It needs no signature; its credential hosts still need
approval at `up`.

```json
{ "agents": { "aider": { "label": "Aider", "command": ["aider"], "npm": "aider-cli", "bin": "aider",
  "credentials": [ { "id": "api-key", "label": "OpenAI API key", "env": "OPENAI_API_KEY",
    "keychain": "keychain://fortling/openai-api-key", "how": "Create a key at platform.openai.com and paste it.",
    "hosts": ["api.openai.com"] } ] } } }
```
