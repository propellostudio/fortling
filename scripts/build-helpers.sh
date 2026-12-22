#!/usr/bin/env bash
# Build fortling's helper binaries (egress proxy, preview relay) as static
# Linux executables, for compiling into a release fortling (D66):
#
#   scripts/build-helpers.sh <out-dir> [amd64] [arm64]     # default: both
#   FORTLING_HELPER_BINARIES=<out-dir> cargo build --release -p fortling
#
# Writes <out-dir>/linux_<arch>/{fortling-proxy,fortling-relay}. Needs Docker
# with buildx; an arch other than the engine's runs under emulation (QEMU/binfmt),
# which is slow.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:?usage: scripts/build-helpers.sh <out-dir> [amd64] [arm64]}
shift
ARCHES=("$@")
[[ ${#ARCHES[@]} -gt 0 ]] || ARCHES=(amd64 arm64)

mkdir -p "$OUT"
for arch in "${ARCHES[@]}"; do
  case "$arch" in amd64|arm64) ;; *) echo "unknown arch '$arch' (amd64, arm64)" >&2; exit 2 ;; esac
  dest="$OUT/linux_$arch"
  echo "==> $dest" >&2
  rm -rf "$dest"
  docker buildx build --platform "linux/$arch" --target bins \
    --output "type=local,dest=$dest" -f "$ROOT/images/proxy/Dockerfile" "$ROOT"
  for b in fortling-proxy fortling-relay; do
    [[ -x "$dest/$b" ]] || { echo "$dest/$b missing" >&2; exit 1; }
  done
done
