#!/usr/bin/env bash
# Build agentd's images into the local Docker engine. agentd never pulls these
# from a registry: a registry name could be squatted.
#
#   scripts/build-images.sh [proxy] [node-24] [-- extra docker build args...]
#
# With no names, builds all of them:
#   agentd-proxy:<version>    the egress proxy sidecar (images/proxy)
#   agentd-node-24:<version>  catalog image base/node-24, agent CLIs included
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml")
: "${VERSION:?cannot read the workspace version}"

names=()
while [[ $# -gt 0 && "$1" != "--" ]]; do names+=("$1"); shift; done
[[ "${1:-}" == "--" ]] && shift
[[ ${#names[@]} -eq 0 ]] && names=(proxy node-24)

for name in "${names[@]}"; do
  case "$name" in
    proxy)   context="$ROOT" ;;              # builds the Rust binary from this repo
    node-24) context="$ROOT/images/node-24" ;;
    *) echo "unknown image '$name' (known: proxy node-24)" >&2; exit 2 ;;
  esac
  tag="agentd-$name:$VERSION"
  echo "==> $tag" >&2
  DOCKER_BUILDKIT=1 docker build -f "$ROOT/images/$name/Dockerfile" -t "$tag" "$@" "$context"
done
