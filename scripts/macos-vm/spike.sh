#!/usr/bin/env bash
# Measures what docs/MACOS_VM.md assumes about a disposable macOS VM: boot time,
# network blocking, copying a project in, building offline and copying out.
#
#   bash scripts/macos-vm/spike.sh
#
# Needs an Apple silicon Mac with macOS 26 or newer, and Tart with Softnet
# (brew install openai/tools/tart). It creates one VM, and deletes it on exit.
# The last boot has no network at all, which needs no Softnet and no root.
#
# Settings, from the environment:
#   IMAGE          VM image (default: the Cirrus Labs macOS base image, about 25 GB)
#   PROJECT        folder to copy into the VM (default: a new minimal Swift package)
#   BUILD_COMMAND  run in the copy, with no network (default: swift build)
#   MIN_FREE_GB    free disk space required (default: 40)
#   BOOT_TIMEOUT   seconds to wait for the VM to answer (default: 300)
# zsh and plain sh differ enough to break the cleanup.
if [ -z "${BASH_VERSION:-}" ]; then
  echo "error: run this script with bash: bash scripts/macos-vm/spike.sh" >&2
  exit 1
fi
set -euo pipefail

IMAGE=${IMAGE:-ghcr.io/cirruslabs/macos-tahoe-base:latest}
PROJECT=${PROJECT:-}
BUILD_COMMAND=${BUILD_COMMAND:-swift build}
MIN_FREE_GB=${MIN_FREE_GB:-40}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-300}
# `tart clone` otherwise deletes older cached images to make room.
export TART_NO_AUTO_PRUNE=

VM=fortling-spike-$$
WORK=
TART_PID=
SERVER_PID=
SERVER6_PID=
CREATED=
GATEWAY=
IPV6_INTERNET=
# A public address that answers HTTP over IPv6.
IPV6_URL='http://[2606:4700:4700::1111]/'
PORT=$((20000 + RANDOM % 20000))
FAILED=0
SUMMARY=

note() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
record() {
  SUMMARY="$SUMMARY$1  $2"$'\n'
  note "$1  $2"
}
pass() { record PASS "$1"; }
fail() { record FAIL "$1"; FAILED=1; }
info() { record INFO "$1"; }

stop_server() {
  for pid in $SERVER_PID $SERVER6_PID; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  SERVER_PID=
  SERVER6_PID=
}

stop_vm() {
  stop_server
  if [ -n "$TART_PID" ]; then
    tart stop "$VM" >/dev/null 2>&1 || kill "$TART_PID" 2>/dev/null || true
    wait "$TART_PID" 2>/dev/null || true
    TART_PID=
  fi
}

cleanup() {
  code=$?
  trap - EXIT INT TERM
  set +e
  stop_vm
  if [ -n "$CREATED" ]; then
    if tart delete "$VM" >/dev/null 2>&1; then
      note "deleted the VM $VM"
    else
      printf 'could not delete the VM; run: tart delete %s\n' "$VM" >&2
    fi
  fi
  if [ -n "$SUMMARY" ]; then
    printf '\n----- summary -----\n%s' "$SUMMARY"
    [ "$code" -eq 0 ] || printf 'The run did not finish.\n'
    printf 'The image is kept. To remove it: tart delete %s\n' "$IMAGE"
  fi
  [ -z "$WORK" ] || rm -rf "$WORK"
  [ "$code" -ne 0 ] || code=$FAILED
  exit "$code"
}

preflight() {
  [ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] ||
    die "this needs macOS on Apple silicon"
  os=$(sw_vers -productVersion)
  [ "${os%%.*}" -ge 26 ] || die "Softnet needs macOS 26 or newer; this is $os"
  for tool in tart softnet curl python3; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
  done
  python3 -I -c 'import http.server' 2>/dev/null || die "python3 does not run"
  free=$(df -Pk "$HOME" | awk 'NR == 2 { print int($4 / 1048576) }')
  [ "$free" -ge "$MIN_FREE_GB" ] ||
    die "$free GB free, $MIN_FREE_GB GB wanted (set MIN_FREE_GB to change)"
  softnet=$(command -v softnet)
  # Softnet needs root. The same two ways Tart accepts; nothing is changed here.
  if ! { [ -u "$softnet" ] && [ "$(ls -lnL "$softnet" | awk '{ print $3 }')" = 0 ]; } &&
    ! sudo -k -n softnet --help >/dev/null 2>&1; then
    die "one setup step is left. Softnet, which blocks the VM's network, needs
administrator rights. To grant them, run these and then run this script again:

  sudo chown root '$(readlink -f "$softnet")'
  sudo chmod u+s '$(readlink -f "$softnet")'

Softnet then runs with those rights for every user of this Mac. To undo it,
use chmod u-s. A Homebrew upgrade of Softnet also removes it."
  fi
  if [ -n "$PROJECT" ]; then
    [ -d "$PROJECT" ] || die "PROJECT is not a folder: $PROJECT"
  fi
}

guest() { tart exec "$VM" /bin/sh -c "$@" </dev/null; }

# The VM's network card is connected to a socket (--net-fd) whose other end
# discards every frame.
write_unplugged() {
  cat >"$WORK/unplugged.py" <<'EOF'
import select, signal, socket, subprocess, sys

vm, sink = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
vm.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1 << 20)
vm.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
fd = vm.fileno()
child = subprocess.Popen(sys.argv[1:] + ["--net-fd=%d" % fd], pass_fds=[fd])
for number in (signal.SIGINT, signal.SIGTERM):
    signal.signal(number, lambda received, frame: child.send_signal(received))
while child.poll() is None:
    if select.select([sink], [], [], 0.5)[0]:
        sink.recv(65536)
sys.exit(child.returncode if child.returncode >= 0 else 1)
EOF
}

# run_vm [--unplugged | tart run options...]
# Replaces the shell it runs in, so that its process id can be signalled.
run_vm() {
  if [ "${1:-}" = --unplugged ]; then
    exec python3 -I "$WORK/unplugged.py" \
      tart run "$VM" --no-graphics --no-audio --no-clipboard
  fi
  exec tart run "$VM" --no-graphics --no-audio --no-clipboard "$@"
}

# boot <label> [--unplugged | tart run options...]
boot() {
  label=$1
  shift
  start=$(date +%s)
  run_vm "$@" >"$WORK/tart.log" 2>&1 &
  TART_PID=$!
  until guest true >/dev/null 2>&1; do
    if ! kill -0 "$TART_PID" 2>/dev/null; then
      cat "$WORK/tart.log" >&2
      die "the VM stopped while booting"
    fi
    [ $(($(date +%s) - start)) -lt "$BOOT_TIMEOUT" ] ||
      die "the VM did not answer within $BOOT_TIMEOUT s"
    sleep 2
  done
  info "boot ($label): $(($(date +%s) - start)) s"
}

guest_gateway() {
  guest "/sbin/route -n get default | awk '/gateway:/ { print \$2 }'"
}

# serve <address>: serves an empty folder on that address only.
serve() {
  mkdir -p "$WORK/empty"
  python3 -I -m http.server "$PORT" --bind "$1" --directory "$WORK/empty" \
    >"$WORK/server.log" 2>&1 &
}

# await_server <url>
await_server() {
  tries=0
  until curl -g -s -o /dev/null --max-time 2 --noproxy '*' "$1"; do
    tries=$((tries + 1))
    if [ "$tries" -ge 10 ]; then
      cat "$WORK/server.log" >&2
      die "the host listener at $1 did not answer. If macOS asked whether Python
may accept incoming connections, allow it: System Settings, Network,
Firewall, Options. Then run this script again."
    fi
    sleep 1
  done
}

start_server() {
  serve "$GATEWAY"
  SERVER_PID=$!
  await_server "http://$GATEWAY:$PORT/"
}

# Prints the interface that has the gateway address, and its IPv6 link-local
# address.
host_link_local() {
  ifconfig | awk -v gateway="$GATEWAY" '
    /^[a-z]/ { name = $1; sub(/:$/, "", name) }
    $1 == "inet" && $2 == gateway { found = name }
    $1 == "inet6" && $2 ~ /^fe80:/ { address = $2; sub(/%.*/, "", address); addresses[name] = address }
    END { if (found != "" && addresses[found] != "") print found, addresses[found] }'
}

# expect <REACHED|BLOCKED> <url> <description>
expect() {
  got=$(guest 'if curl -g -s -o /dev/null --max-time 10 --noproxy "*" "$1"
    then echo REACHED; else echo BLOCKED; fi' sh "$2") || got="no answer"
  if [ "$got" = "$1" ]; then
    pass "$3: $got"
  else
    fail "$3: $got, expected $1"
  fi
}

# check_ipv6 <REACHED|BLOCKED> <description>
# The host's link-local address tests IPv6 on the VM network even where there
# is no IPv6 internet.
check_ipv6() {
  link=$(host_link_local)
  interface=$(guest "/sbin/route -n get default | awk '/interface:/ { print \$2 }'")
  if [ -n "$link" ] && [ -n "$interface" ]; then
    address=${link#* }
    serve "$address%${link% *}"
    SERVER6_PID=$!
    await_server "http://[$address%25${link% *}]:$PORT/"
    expect "$1" "http://[$address%25$interface]:$PORT/" "$2, host over IPv6"
  else
    fail "$2, host over IPv6: not tested, no link-local address found"
  fi
  if [ -n "$IPV6_INTERNET" ]; then
    expect "$1" "$IPV6_URL" "$2, internet over IPv6"
  else
    info "$2, internet over IPv6: not tested, the standard network had none"
  fi
}

# timed <description> <command...>
timed() {
  what=$1
  shift
  start=$(date +%s)
  if "$@"; then
    pass "$what: $(($(date +%s) - start)) s"
  else
    fail "$what"
    return 1
  fi
}

copy_in() {
  guest 'rm -rf "$HOME/spike" && mkdir "$HOME/spike"' &&
    COPYFILE_DISABLE=1 tar -C "$PROJECT" \
      --exclude .git --exclude .build --exclude node_modules --exclude target -cf - . |
    tart exec -i "$VM" /bin/sh -c 'tar -xf - -C "$HOME/spike"'
}

build() {
  guest 'cd "$HOME/spike" && eval "$1" >spike-build.log 2>&1 ||
    { tail -n 30 spike-build.log; exit 1; }' sh "$BUILD_COMMAND"
}

# Copies the project in, builds it and copies a result out.
round_trip() {
  if timed "$1: copy the project in" copy_in; then
    if timed "$1: build" build; then
      timed "$1: copy a result out" copy_out || true
    fi
  fi
}

# The archive from the VM is listed, never unpacked on the host.
copy_out() {
  guest 'tar -C "$HOME/spike" -cf - spike-build.log' >"$WORK/out.tar" &&
    tar -tf "$WORK/out.tar" | grep spike-build.log >/dev/null
}

sample_project() {
  PROJECT=$WORK/sample
  mkdir -p "$PROJECT/Sources/spike"
  cat >"$PROJECT/Package.swift" <<'EOF'
// swift-tools-version:5.9
import PackageDescription

let package = Package(name: "spike", targets: [.executableTarget(name: "spike")])
EOF
  echo 'print("built in the VM")' >"$PROJECT/Sources/spike/main.swift"
}

main() {
  preflight
  trap cleanup EXIT
  trap 'exit 130' INT TERM
  WORK=$(mktemp -d "${TMPDIR:-/tmp}/fortling-spike.XXXXXX")
  [ -n "$PROJECT" ] || sample_project

  info "macOS $(sw_vers -productVersion), $(tart --version), image $IMAGE"
  note "if macOS asks whether Python may accept incoming connections, allow it"
  note "creating the VM (downloads the image the first time)"
  start=$(date +%s)
  tart clone "$IMAGE" "$VM"
  CREATED=1
  info "clone: $(($(date +%s) - start)) s"

  # 1. Tart's standard network, without Softnet. Shows that IPv6 works before
  # anything filters it: Softnet drops it even with no block rules.
  boot "standard network"
  GATEWAY=$(guest_gateway)
  [ -n "$GATEWAY" ] || die "could not find the gateway address in the VM"
  # The VM may take a few seconds to get an IPv6 route.
  for _ in 1 2 3; do
    if guest 'curl -g -s -o /dev/null --max-time 10 "$1"' sh "$IPV6_URL"; then
      IPV6_INTERNET=1
      break
    fi
    sleep 5
  done
  check_ipv6 REACHED "standard network"
  stop_vm

  # 2. Softnet's defaults. Shows that the later checks can tell blocked from broken.
  boot "default network" --net-softnet
  version=$(guest 'swift --version 2>/dev/null | head -n 1' || true)
  info "guest swift: ${version:-not found}"
  version=$(guest 'xcodebuild -version 2>/dev/null | head -n 1' || true)
  info "guest xcodebuild: ${version:-not found}"
  GATEWAY=$(guest_gateway)
  [ -n "$GATEWAY" ] || die "could not find the gateway address in the VM"
  start_server
  expect REACHED https://example.com "default network, internet by name"
  expect REACHED http://1.1.1.1 "default network, internet by address"
  expect REACHED "http://$GATEWAY:$PORT/" "default network, host listener"
  check_ipv6 BLOCKED "default network"
  stop_vm

  # 3. Everything blocked.
  boot "all blocked" --net-softnet --net-softnet-block=0.0.0.0/0
  GATEWAY=$(guest_gateway)
  [ -n "$GATEWAY" ] || die "could not find the gateway address in the VM"
  start_server
  expect BLOCKED https://example.com "all blocked, internet by name"
  expect BLOCKED http://1.1.1.1 "all blocked, internet by address"
  expect BLOCKED "http://$GATEWAY:$PORT/" "all blocked, host listener"
  check_ipv6 BLOCKED "all blocked"
  round_trip "all blocked"
  stop_vm

  # 4. Only the host allowed. Softnet picks a new subnet on each run, so the
  # host is named with @host and not by address.
  boot "host allowed" --net-softnet --net-softnet-block=0.0.0.0/0 \
    --net-softnet-allow=@host
  GATEWAY=$(guest_gateway)
  [ -n "$GATEWAY" ] || die "could not find the gateway address in the VM"
  start_server
  expect REACHED "http://$GATEWAY:$PORT/" "host allowed, host listener"
  expect BLOCKED https://example.com "host allowed, internet by name"
  expect BLOCKED http://1.1.1.1 "host allowed, internet by address"
  check_ipv6 BLOCKED "host allowed"
  stop_vm

  # 5. No network at all, without Softnet or root.
  write_unplugged
  boot "no network" --unplugged
  # An empty answer means no route only if the route command is there.
  if guest "[ -x /sbin/route ]" && route=$(guest_gateway) && [ -z "$route" ]; then
    pass "no network, the VM has no default route"
  else
    fail "no network, the VM has a default route or did not answer: ${route:-}"
  fi
  expect BLOCKED https://example.com "no network, internet by name"
  expect BLOCKED http://1.1.1.1 "no network, internet by address"
  if [ -n "$IPV6_INTERNET" ]; then
    expect BLOCKED "$IPV6_URL" "no network, internet over IPv6"
  fi
  round_trip "no network"
  stop_vm
}

main
