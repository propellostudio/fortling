#!/usr/bin/env bash
# Compile, lint and test the desktop app's Rust backend on the test VM, inside a
# throwaway build container (the VM has no webview libraries, and nothing is
# installed on it). Needs app/dist built first: (cd app && npm run build).
#
#   TEST_VM=agent@<vm-address> scripts/test-vm/check-app.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KEY="$ROOT/.dev/test-vm/id_ed25519"
KNOWN="$ROOT/.dev/test-vm/known_hosts"
: "${TEST_VM:?set TEST_VM=agent@<vm address>}"
[[ -f "$ROOT/app/dist/index.html" ]] || { echo "build the frontend first: (cd app && npm run build)" >&2; exit 1; }

SSH=(ssh -i "$KEY" -o IdentitiesOnly=yes -o UserKnownHostsFile="$KNOWN"
     -o StrictHostKeyChecking=yes -o ForwardAgent=no -o BatchMode=yes "$TEST_VM")

echo "==> syncing working tree (with app/dist) to $TEST_VM:~/agentd-app" >&2
tar -C "$ROOT" -czf - \
  --exclude=./target --exclude=./target-mac --exclude=./.dev --exclude=./.git \
  --exclude=./app/node_modules --exclude=./app/target-mac \
  . | "${SSH[@]}" 'rm -rf ~/agentd-app.new && mkdir ~/agentd-app.new && tar --warning=no-timestamp -xzf - -C ~/agentd-app.new && rm -rf ~/agentd-app && mv ~/agentd-app.new ~/agentd-app'

echo "==> clippy + tests for agentd-app (in a build container)" >&2
"${SSH[@]}" 'docker build -q -t agentd-app-check - >/dev/null <<DOCKERFILE
FROM docker.io/library/rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends libwebkit2gtk-4.1-dev librsvg2-dev && rm -rf /var/lib/apt/lists/* && rustup component add clippy
DOCKERFILE
# Run as the agent user, so generated files in the tree stay deletable; the
# caches live in volumes it owns.
docker run --rm -v agentd-app-target:/target agentd-app-check chown "$(id -u):$(id -g)" /target
docker run --rm --user "$(id -u):$(id -g)" -v ~/agentd-app:/src -v agentd-app-target:/target \
  -e CARGO_TARGET_DIR=/target/build -e CARGO_HOME=/target/cargo -e HOME=/tmp \
  -e CARGO_TERM_COLOR=never -w /src agentd-app-check \
  bash -c "export PATH=/usr/local/cargo/bin:\$PATH RUSTUP_HOME=/usr/local/rustup && cargo clippy --locked -p agentd-app --all-targets -- -D warnings && cargo test --locked -p agentd-app"
status=$?
# The build cache is ~6 GB: do not leave it on the VM.
docker volume rm agentd-app-target >/dev/null; rm -rf ~/agentd-app
exit $status'
