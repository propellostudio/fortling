#!/usr/bin/env bash
# One-time setup of the fortling test VM (Ubuntu Server 24.04, arm64 or amd64).
# Run inside the VM as your admin user:
#
#   sudo bash setup.sh "ssh-ed25519 AAAA... fortling-test-vm"
#
# It installs Docker, gVisor (runsc), build tools and Rust, and creates an
# `agent` user that can use Docker (root-equivalent inside this VM; see
# docs/TEST_VM.md) and logs in only with the given key.
set -euo pipefail
trap 'echo "!! setup.sh failed at line $LINENO: $BASH_COMMAND" >&2' ERR

PUBKEY="${1:-}"
if [[ -z "$PUBKEY" || "$PUBKEY" != ssh-* ]]; then
  echo "usage: sudo bash setup.sh \"ssh-ed25519 AAAA... fortling-test-vm\"" >&2
  exit 2
fi
if [[ $EUID -ne 0 ]]; then
  echo "run with sudo" >&2
  exit 2
fi

echo "==> packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q build-essential curl ca-certificates git pkg-config wget bzip2

echo "==> Docker Engine"
if ! command -v docker >/dev/null; then
  curl -fsSL https://get.docker.com | sh
fi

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

cat > /etc/ssh/sshd_config.d/50-fortling-test.conf <<'EOF'
# fortling test VM: the agent user logs in with its key only, no forwarding.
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

echo "==> gVisor (runsc)"
# Non-fatal: everything else is usable without it, and you can log in to
# diagnose. The gVisor tests fail (not skip) until this succeeds.
install_gvisor() {
  # Since late 2026 a release is one archive: runsc, containerd-shim-runsc-v1,
  # and a gvisor-bin/ directory of sidecars (including the Sentry) that runsc
  # requires next to itself. Extracting into /usr/local/bin gives that layout.
  local arch url tmp
  arch=$(uname -m)
  url="https://storage.googleapis.com/gvisor/releases/release/latest/${arch}"
  tmp=$(mktemp -d)
  echo "    downloading $url/gvisor.tar.bz2"
  wget --no-verbose -O "$tmp/gvisor.tar.bz2" "$url/gvisor.tar.bz2" &&
    wget --no-verbose -O "$tmp/gvisor.tar.bz2.sha512" "$url/gvisor.tar.bz2.sha512" &&
    (cd "$tmp" && sha512sum -c gvisor.tar.bz2.sha512) &&
    rm -rf /usr/local/bin/gvisor-bin &&
    tar -C /usr/local/bin --no-same-owner -xjf "$tmp/gvisor.tar.bz2" &&
    /usr/local/bin/runsc install &&
    systemctl restart docker &&
    echo "    smoke test: a container under runsc" &&
    docker run --rm --runtime=runsc node:24-bookworm-slim sh -c 'dmesg | head -1'
  local rc=$?
  rm -rf "$tmp"
  return $rc
}
if install_gvisor; then
  GVISOR=installed
else
  GVISOR="FAILED (see the messages above; re-run this script to retry)"
fi

echo
echo "Done. gVisor: ${GVISOR}"
docker info --format 'runtimes: {{range $k, $v := .Runtimes}}{{$k}} {{end}}'
echo "VM address(es): $(hostname -I)"
echo "Next: pin the host key (docs/TEST_VM.md), then set TEST_VM=agent@<one of the addresses above>"
