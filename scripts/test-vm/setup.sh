#!/usr/bin/env bash
# One-time setup of the agentd test VM (Ubuntu Server 24.04, arm64 or amd64).
# Run inside the VM as your admin user:
#
#   sudo bash setup.sh "ssh-ed25519 AAAA... agentd-test-vm"
#
# It installs Docker, gVisor (runsc), build tools and Rust, and creates an
# `agent` user that can use Docker (root-equivalent inside this VM; see
# docs/TEST_VM.md) and logs in only with the given key.
set -euo pipefail

PUBKEY="${1:-}"
if [[ -z "$PUBKEY" || "$PUBKEY" != ssh-* ]]; then
  echo "usage: sudo bash setup.sh \"ssh-ed25519 AAAA... agentd-test-vm\"" >&2
  exit 2
fi
if [[ $EUID -ne 0 ]]; then
  echo "run with sudo" >&2
  exit 2
fi

echo "==> packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q build-essential curl ca-certificates git pkg-config wget

echo "==> Docker Engine"
if ! command -v docker >/dev/null; then
  curl -fsSL https://get.docker.com | sh
fi

echo "==> gVisor (runsc)"
ARCH=$(uname -m)
URL="https://storage.googleapis.com/gvisor/releases/release/latest/${ARCH}"
TMP=$(mktemp -d)
( cd "$TMP" && wget -q "$URL/runsc" "$URL/runsc.sha512" && sha512sum -c runsc.sha512 )
install -m 0755 "$TMP/runsc" /usr/local/bin/runsc
rm -rf "$TMP"
/usr/local/bin/runsc install
systemctl restart docker

echo "==> agent user (key-only SSH, docker group)"
if ! id agent >/dev/null 2>&1; then
  useradd --create-home --shell /bin/bash agent
fi
passwd -l agent >/dev/null
usermod -aG docker agent
install -d -m 0700 -o agent -g agent /home/agent/.ssh
printf '%s\n' "$PUBKEY" > /home/agent/.ssh/authorized_keys
chown agent:agent /home/agent/.ssh/authorized_keys
chmod 0600 /home/agent/.ssh/authorized_keys

cat > /etc/ssh/sshd_config.d/50-agentd-test.conf <<'EOF'
# agentd test VM: the agent user logs in with its key only, no forwarding.
Match User agent
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    AllowAgentForwarding no
    AllowTcpForwarding no
    X11Forwarding no
    PermitTunnel no
EOF
systemctl reload ssh

echo "==> Rust (for agent)"
sudo -u agent -H bash -c 'command -v ~/.cargo/bin/cargo >/dev/null || curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal'

echo "==> pre-pull test image"
docker pull -q node:24-bookworm-slim

echo
echo "Done. Check:"
docker info --format 'runtimes: {{range $k, $v := .Runtimes}}{{$k}} {{end}}'
echo "VM address(es): $(hostname -I)"
echo "Next: set TEST_VM=agent@<one of the addresses above>"
