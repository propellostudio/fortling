#!/usr/bin/env bash
# Copy the working tree to the test VM and run the Docker-backed tests there.
#
#   TEST_VM=agent@<vm-address> scripts/test-vm/run-tests.sh [cargo test args...]
#
# Default args run the sandbox lifecycle suite with Docker and gVisor required.
# Uses the dedicated key in .dev/test-vm/ (git-ignored), never your own keys.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KEY="$ROOT/.dev/test-vm/id_ed25519"
KNOWN="$ROOT/.dev/test-vm/known_hosts"
: "${TEST_VM:?set TEST_VM=agent@<vm address>}"
[[ -s "$KNOWN" ]] || { echo "no pinned host key in $KNOWN: verify the VM fingerprint first (docs/TEST_VM.md)" >&2; exit 1; }

SSH=(ssh -i "$KEY" -o IdentitiesOnly=yes -o UserKnownHostsFile="$KNOWN"
     -o StrictHostKeyChecking=yes -o ForwardAgent=no -o BatchMode=yes "$TEST_VM")

if [[ $# -eq 0 ]]; then
  set -- -p agentd --test lifecycle --test security --test agent --test preview_docker --test cache_docker --test activity_docker -- --nocapture --test-threads=1
fi

echo "==> syncing working tree to $TEST_VM:~/agentd" >&2
tar -C "$ROOT" -czf - \
  --exclude=./target --exclude=./target-mac --exclude=./.dev --exclude=./.git \
  --exclude=./app/node_modules --exclude=./app/target-mac --exclude=./app/dist \
  . | "${SSH[@]}" 'rm -rf ~/agentd.new && mkdir ~/agentd.new && tar --warning=no-timestamp -xzf - -C ~/agentd.new && rm -rf ~/agentd && mv ~/agentd.new ~/agentd'

echo "==> building agentd images (on the VM)" >&2
"${SSH[@]}" "cd ~/agentd && scripts/build-images.sh -- -q"

echo "==> cargo test $* (on the VM)" >&2
# The build cache lives outside the synced tree so it survives re-syncs.
"${SSH[@]}" "cd ~/agentd && source ~/.cargo/env && \
  CARGO_TARGET_DIR=~/agentd-target \
  AGENTD_REQUIRE_DOCKER=1 AGENTD_REQUIRE_GVISOR=${AGENTD_REQUIRE_GVISOR:-1} \
  CARGO_TERM_COLOR=never cargo test $(printf '%q ' "$@")"
