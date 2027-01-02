# Apple builds in a macOS VM

**Proposed; not built.** Tracked in
[issue #41](https://github.com/propellostudio/fortling/issues/41).

Sandboxes are Linux, so Xcode and the Apple SDKs can't run in them. On a Mac
host, fortling could run a project's build and tests in a disposable macOS VM
that the sandbox asks for. Codes like D29 are entries in
[DECISIONS.md](DECISIONS.md).

## Trust

The sandbox, and everything it asks to have built, is untrusted. The VM is the
boundary between that code and the Mac:

- no shared folders, clipboard or credentials in the VM, so no code signing with
  the user's identity;
- a fresh clone of the image for each session, deleted afterwards.

## Tart

[Tart](https://github.com/openai/tart) runs the VM. The user installs it;
fortling does not bundle it (its license is FSL-1.1-ALv2). `tart exec` runs
commands through a guest agent, without SSH, and the Cirrus Labs images other
than the `vanilla` ones include that agent.

Network rules come from [Softnet](https://github.com/openai/softnet), which
needs macOS 26 or newer and root (a SUID bit or passwordless sudo). That is a
privileged program on the Mac, which the user has to set up knowingly.

## Design

- **Request path.** A sandbox's only peer is its proxy (D29), and the proxy
  already talks to the daemon over stdin and stdout (D33). The proxy would serve
  a reserved host name and forward requests to the daemon as new messages
  (`crates/proxy/src/protocol.rs`, with a `PROTOCOL` bump). Only the daemon runs
  Tart. The sandbox names a command to run in the VM, never a host path or a
  Tart option.
- **Files.** The project is copied in as a tar stream through `tart exec -i`,
  not mounted, as attachments are (D74). What comes back is untrusted and needs
  the same checks as an attachment, and care with files the host may execute
  (D12).
- **Access.** Off by default. An entry in `agent.yaml` turns it on, counts as
  widening and needs approval. Each request is written to the session log (D54).
- **Network.** All VM traffic is blocked by default
  (`--net-softnet-block=0.0.0.0/0`). Applying the sandbox's allow list comes
  later: allow only the host (`--net-softnet-allow=@host`), and send traffic
  through a fortling proxy. Softnet applies the most specific matching rule.

## Network filtering: findings

A run of `scripts/macos-vm/spike.sh` on a Mac passed all its checks:

- Softnet's defaults leave the internet and the host reachable over IPv4, and
  block the host over IPv6.
- With everything blocked, neither the internet nor the host is reachable, and a
  minimal Swift package is copied in, built and a result copied out.
- With `@host` allowed as well, the host is reachable and the internet is not.
- With no network at all, the same copy and build work.
- The internet over IPv6, reachable on Tart's standard network, is blocked by
  Softnet.

The run used macOS 27.3.1, Tart 2.43.0 and the
`ghcr.io/cirruslabs/macos-tahoe-base:latest` image. The image has Swift 6.3.3 but
no `xcodebuild`, so it builds Swift packages, not Xcode projects.

| Step | Time |
|---|---|
| Clone an already downloaded image | 1 s |
| Boot until the VM answers | 26 to 35 s |
| Copy the sample package in, or a result out | 1 s or less |
| Build the sample package | 24 to 39 s |

What was learned on the way, and from source code and documentation:

- **Softnet.** Built into Tart (`--net-softnet`), with allow and block lists by
  address. It needs root. Its 0.26.0 source drops everything the VM sends other
  than IPv4 and ARP, so IPv6 is blocked even with no block rules.
- **Allowing the host by address does not work.** Softnet gives each run a
  randomly chosen private `/29` network. On a Mac, the host was
  `192.168.76.129` in one boot and `192.168.96.49` in the next, so a rule made
  from the first address would not match. The `@host` rule names the host
  whatever its address is.
- **A gateway without root.** Tart can pass the VM's network frames to another
  program (`--net-fd`). [Cua's gateway](https://github.com/trycua/cua/tree/main/libs/cua/netgw)
  (`cua-netgw`) filters by address and domain as an ordinary process. It was
  written for another way of connecting to the VM, so it is likely to need an
  adapter for Tart.
- **No network.** Connecting `--net-fd` to a socket that discards everything
  leaves the VM offline without root. `tart exec` does not use the VM's network,
  so running commands and copying files still works.

## Open questions

- How long do copying and building take for a real project?
- Which image with Xcode to use, how much disk it uses, and under which license
  terms Xcode comes with it.
- How many macOS VMs may run on one Mac? This limits parallel sessions.
- How does the VM reach a proxy, which now runs in a container with no address
  on the host?
- Can Intel Macs be supported? Tart runs on Apple silicon only.

## Trying it

`scripts/macos-vm/spike.sh` measures the assumptions above on a real Mac:

```sh
bash scripts/macos-vm/spike.sh
```

It needs an Apple silicon Mac with macOS 26 or newer, and Tart. Homebrew asks
for third-party recipes to be trusted before it installs them:

```sh
brew trust --formula openai/tools/softnet
brew trust --formula openai/tools/tart
brew install openai/tools/tart
```

Softnet also needs administrator rights; until it has them, the script stops and
prints the commands that grant them. If macOS asks whether Python may accept
incoming connections, allow it: the VM has to reach a test server that the script
starts. The first run downloads the VM image (about 25 GB). The script creates
one VM, deletes it on exit, and ends with a summary of checks and timings. `PROJECT` and `BUILD_COMMAND` try it on a real project;
the script lists the other settings.

## Steps

1. Run the spike with an image that has Xcode, on a real project.
2. Run a command in a VM from the daemon.
3. Add the request path from the sandbox.
4. Add the `agent.yaml` entry and its approval.
5. Apply egress rules through the proxy.
6. Show it in the app.
