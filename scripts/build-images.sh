#!/usr/bin/env bash
# Build fortling's helper image into the local Docker engine (development; a
# release will ship the binaries instead). fortling never pulls it from a
# registry: a registry name could be squatted.
#
#   scripts/build-images.sh [-- extra docker build args...]
#
#   fortling-proxy:<version>   egress proxy sidecar + preview relay (images/proxy)
#
# The sandbox images (base/node-24, base/python-3.13, base/go-1.25) and agent
# CLI layers are built by the daemon itself on first use (D46).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml")
: "${VERSION:?cannot read the workspace version}"

while [[ $# -gt 0 && "$1" != "--" ]]; do
  case "$1" in
    proxy) shift ;;
    *) echo "unknown image '$1': only 'proxy' is built here; the daemon builds the base images" >&2; exit 2 ;;
  esac
done
[[ "${1:-}" == "--" ]] && shift

tag="fortling-proxy:$VERSION"
echo "==> $tag" >&2
DOCKER_BUILDKIT=1 docker build -f "$ROOT/images/proxy/Dockerfile" -t "$tag" "$@" "$ROOT"
