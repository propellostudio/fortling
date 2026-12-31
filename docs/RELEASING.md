# Releasing

Contributors don't need to do anything for a release: merged changes ship in the
next one. Maintainers (anyone with write access to the repository) make releases by
pushing a version tag. Pushing to `main` never releases anything.

## What gets published

| File | Contents |
|---|---|
| `fortling-linux-<arch>.deb`, `.rpm` | The desktop app, the CLI and the daemon |
| `fortling-linux-<arch>.tar.gz` | The CLI and the daemon, for machines without a desktop |
| `fortling-macos-<arch>.dmg` | The desktop app, the CLI and the daemon, signed and notarized |
| `fortling-macos-<arch>.tar.gz` | The CLI and the daemon, signed and notarized |
| `SHA256SUMS` | Checksums |

`<arch>` is `x86_64` or `arm64`. File names carry no version, so
`https://github.com/propellostudio/fortling/releases/latest/download/<file>` always
gives the newest published release.

## Making a release

1. Set `version` under `[workspace.package]` in `Cargo.toml` (the app and the
   packages take theirs from it), run `cargo check` to update `Cargo.lock`, and
   merge that to `main`. For a new minor or major version, also update the
   `version = "..."` next to each `path = "..."` dependency.
2. Once CI has passed on that commit, tag it and push the tag:

   ```sh
   git tag v<version> && git push origin v<version>
   ```

3. [`release.yml`](../.github/workflows/release.yml) checks the tag, builds,
   installs each package on a clean system, and creates a **draft** release.
   It stops if the tag doesn't match `Cargo.toml`, the commit isn't on `main` or
   a `release/*` branch, or CI hasn't passed on it. CI runs on the last commit of
   each push, so tag one of those.
4. On GitHub's Releases page, review the notes, try a package, and click
   **Publish**. Until then only maintainers see the release.

If a run fails, fix the cause on `main`, delete the tag
(`git push origin :v<version> && git tag -d v<version>`) and tag the new commit.
Never move a tag whose release has been published: release a new version.

To patch an old version after `main` has moved on, branch from its tag
(`git switch -c release/0.1 v0.1.0`), push the fix there, and tag that.

## macOS signing

The macOS job reads these secrets from the GitHub environment `release`, which
should allow only `v*` tags:

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | The Developer ID Application certificate and key (`.p12`), base64 |
| `APPLE_CERTIFICATE_PASSWORD` | The `.p12` export password |
| `APPLE_API_KEY_P8` | The contents of the App Store Connect team key (`.p8`) |
| `APPLE_API_KEY` | Its key ID |
| `APPLE_API_ISSUER` | The issuer ID |

Keep the signing team and identifiers the same across releases, or the keychain
asks users for access again. In a fork without these secrets the macOS job fails,
and no draft release is created.

## Changing the packaging

To build the packages for the current architecture, on Linux with Docker and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) (use `amd64` or
`arm64`):

```sh
scripts/build-helpers.sh target/helpers amd64
FORTLING_HELPER_BINARIES=$PWD/target/helpers cargo build --release -p fortling
mkdir -p app/src-tauri/binaries
cp target/release/fortling "app/src-tauri/binaries/fortling-$(rustc -vV | sed -n 's/^host: //p')"
cd app && npm ci && npm run tauri build -- --config src-tauri/tauri.release.conf.json
```

They are written to `target/release/bundle/`. After installing one,
`scripts/check-package.sh <version> --app` checks that it is complete.

To test a change to the workflow itself, push it to `main` of a fork with Actions
enabled, wait for CI, and push a tag there: the draft release is created in the fork.
