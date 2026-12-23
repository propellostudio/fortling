# The test VM

For contributors on macOS. On Linux with Docker you can run the suites directly
(see the README), and CI runs them on pull requests and `main`.

Docker- and gVisor-backed tests, including the release-blocking security tests
from M2 onward, run in a dedicated **UTM** Linux VM. The scripts in `scripts/test-vm/` reach it
over SSH with a dedicated key, copy the working tree there, and run `cargo test`. The tests
create real containers. Whoever writes them therefore controls that VM's Docker
engine, which is root on the VM. **The VM is the boundary**: it must hold nothing
of value and have no path into your Mac beyond the network (DECISIONS D17).

## Create the VM in UTM

1. Download **Ubuntu Server 24.04 LTS** for your Mac's architecture (ARM64 on
   Apple silicon).
2. UTM → **Create a New Virtual Machine** → **Virtualize** → **Linux**, and pick the
   ISO. Either backend works.
   - **CPU / memory / disk:** 4 cores, 8 GB, 64 GB.
   - **Shared Directory:** leave **empty**. This matters most: no folder from your
     Mac may be visible in the VM.
   - **Network:** *Shared Network* (NAT). The VM needs the internet for packages,
     image pulls and the egress tests.
   - **Clipboard sharing:** off.
3. Install Ubuntu:
   - Create your own admin user with a password you don't use elsewhere.
   - Tick **Install OpenSSH server**.
   - Do **not** import SSH keys from GitHub or Launchpad.
   - Don't sign in to anything inside the VM, and don't copy credentials, SSH keys
     or git tokens into it.
4. From **Terminal on your Mac**, in the project folder, create the test key. It
   is used for this VM only; `.dev/` is git-ignored:

   ```sh
   mkdir -p .dev/test-vm
   ssh-keygen -t ed25519 -N '' -C fortling-test-vm -f .dev/test-vm/id_ed25519
   ```

5. After the reboot, find the VM's address (`hostname -I` on its console). Copy
   the setup script in with your admin user's password and run it with the test
   key's public half:

   ```sh
   scp scripts/test-vm/setup.sh <admin>@<vm-address>:
   ssh -t <admin>@<vm-address> "sudo bash setup.sh \"$(cat .dev/test-vm/id_ed25519.pub)\""
   ```

   It installs Docker, gVisor and Rust, and creates the `agent` user. That user
   logs in only with that key and can use Docker. At the end it prints the VM's
   address.
6. Pin the VM's host key. On the VM's console, run
   `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`. On the Mac, run:

   ```sh
   ssh-keyscan -t ed25519 <vm-address> > .dev/test-vm/known_hosts
   ssh-keygen -lf .dev/test-vm/known_hosts
   ```

   The two fingerprints must match. If they don't, delete
   `.dev/test-vm/known_hosts` and find out why before going on. Repeat this step
   if the VM's address changes.
7. Shut the VM down and **Clone** it in UTM. The clone is your clean reset point:
   if anything ever looks wrong, delete the VM and clone again.

## Running the tests

```sh
TEST_VM=agent@<vm-address> scripts/test-vm/run-tests.sh
```

This copies the working tree to the VM (excluding `target/`, `.git`, `.dev/` and
`node_modules`) and runs the Docker and gVisor suites (listed in the script) with
`FORTLING_REQUIRE_DOCKER=1` and `FORTLING_REQUIRE_GVISOR=1`. A missing engine or a
missing `runsc` fails the run rather than skipping. Pass other `cargo test`
arguments to run something else.

## What this does and does not protect

- **Protected:** your Mac's files, credentials and Docker engine. The VM has no
  shared folders, no clipboard and no keys of yours. Its `agent` user is
  key-only, with SSH forwarding disabled.
- **The test key** lives in `.dev/test-vm/` in the project folder, which git
  ignores. It opens only this VM.
- **Not protected:** the network. In Shared Network mode the VM can reach the
  internet, your LAN and services listening on your Mac's network addresses.
  Don't run services on the Mac that trust the local network without a password.
  If you want this closed too, add a macOS `pf` rule that blocks the VM's subnet
  (usually `192.168.64.0/24`) from reaching your LAN and the Mac itself, except
  for DNS.
