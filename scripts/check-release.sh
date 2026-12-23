#!/usr/bin/env bash
# Refuse to release a tag unless (D72):
#   - it is v<version>, with the version in Cargo.toml;
#   - its commit is on main (or a release/* branch, for patching old versions).
#
#   scripts/check-release.sh v0.1.0      # checks HEAD, against origin
set -euo pipefail
cd "$(dirname "$0")/.."
TAG=${1:?usage: scripts/check-release.sh <tag>}

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ "$TAG" != "v$version" ]]; then
  echo "tag $TAG does not match the version in Cargo.toml ($version): expected v$version" >&2
  exit 1
fi

branches=$(git for-each-ref --contains HEAD --format='%(refname:short)' \
  refs/remotes/origin/main 'refs/remotes/origin/release/*')
if [[ -z "$branches" ]]; then
  echo "$(git rev-parse --short HEAD) is on neither main nor a release/* branch" >&2
  exit 1
fi
echo "$TAG: version matches, commit is on ${branches//$'\n'/, }"
