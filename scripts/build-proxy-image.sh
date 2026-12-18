#!/usr/bin/env bash
# Build the egress proxy image (agentd-proxy:<version>) into the local Docker
# engine. agentd uses it for every sandbox that has network egress or secrets,
# and never pulls it from a registry.
#
#   scripts/build-proxy-image.sh [extra docker build args...]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml")
TAG="agentd-proxy:${VERSION:?cannot read the workspace version}"
DOCKER_BUILDKIT=1 docker build -f "$ROOT/images/proxy/Dockerfile" -t "$TAG" "$@" "$ROOT"
echo "built $TAG"
