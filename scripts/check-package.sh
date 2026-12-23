#!/usr/bin/env bash
# Check that one installed release is complete: the `fortling` on PATH starts
# its own daemon and carries the helper binaries, and (with --app) the desktop
# app sits next to it.
#
#   scripts/check-package.sh <version> [--app]
set -euo pipefail
VERSION=${1:?usage: scripts/check-package.sh <version> [--app]}
bin=$(command -v fortling)
[[ "$(fortling --version)" == "fortling $VERSION" ]] || { echo "wrong version: $(fortling --version)" >&2; exit 1; }
if [[ "${2:-}" == --app ]]; then
  [[ -x "$(dirname "$bin")/fortling-app" ]] || { echo "the app is not next to $bin" >&2; exit 1; }
  if ldd "$(dirname "$bin")/fortling-app" | grep "not found"; then exit 1; fi
fi

dir=$(mktemp -d /tmp/fortling-check.XXXXXX)
export FORTLING_STATE_DIR="$dir/state" FORTLING_SOCKET="$dir/run/fortling.sock" FORTLING_PREVIEW_PORT=0
trap 'fortling daemon stop >/dev/null; rm -rf "$dir"' EXIT
[[ "$(fortling status --all --json | tr -d '[:space:]')" == "[]" ]]
grep -q "fortling daemon listening" "$dir/state/daemon.log"
if ! grep -q "helper binaries: embedded" "$dir/state/daemon.log"; then
  echo "this build does not carry the helper binaries (FORTLING_HELPER_BINARIES)" >&2
  exit 1
fi
echo "$bin $VERSION: complete"
