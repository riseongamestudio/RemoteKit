# SSH transport

`remotekit-ssh` forwards a loopback TCP listener through one app-scoped,
authenticated PeerLink stream connection to an explicitly configured loopback
SSH service. OpenSSH still verifies the remote SSH host key and authenticates
the user. The program does not modify SSH aliases, pins, services, VPNs or firewall
rules, install itself, or execute/retry remote commands.

## Build

Rust 1.91+ and the platform linker are required. On Windows use an x64 Visual
Studio Build Tools developer terminal with the C++ workload.

```sh
cargo build --locked --release
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The dependency is pinned to the public PeerLink commit
`eabc91f18bb92c56d380745f061370ea8dc0051c` through the `github-riseon` SSH
host alias. It is not a mutable branch, local path or private vendored core.
Cargo is configured to use the Git CLI so the `riseon-admin` SSH key is used.

## Configure an independent pair

Create a private file containing a cryptographically random 32-byte pairing
secret encoded as unpadded base64url. Generate a fresh secret for each pair and
application; never put it in Git or the command line. Both endpoints need that
file and the same application namespace. A namespace is lowercase reverse-DNS
with digits/hyphens allowed. Protect the pairing file with the user's file ACLs.

For a direct-only connection, using documentation-only example addresses:

```sh
# Host: local SSH service already listens on loopback port 22.
remotekit-ssh server --namespace org.example.tools.ssh --key-file /private/pair.key --local-ip 192.0.2.20 --peer-ip 192.0.2.10

# Client: directs a loopback TCP port to the host.
remotekit-ssh client --namespace org.example.tools.ssh --key-file /private/pair.key --local-ip 192.0.2.10 --peer-ip 192.0.2.20

ssh -o HostKeyAlias=example-pinned-host -o StrictHostKeyChecking=yes -p 42222 user@127.0.0.1
```

Use `--quic-port`, `--listen` and `--target` for independent ports. Listener and
target TCP addresses must be loopback; wildcard/public binds are rejected before
an endpoint opens. Pairing secrets and namespaces scope QUIC identity; local ports
do not. A transport pairing never replaces normal SSH authentication.

For a persistent pairing that survives Wi-Fi, mobile-data and ISP changes, use
`--auto` on both endpoints. This uses the paired identity with direct-or-relay
discovery and does not persist a LAN address:

```sh
remotekit-ssh server --auto --namespace org.example.tools.ssh --key-file /private/pair.key
remotekit-ssh client --auto --namespace org.example.tools.ssh --key-file /private/pair.key
```

`--allow-community-relay` remains available for explicit legacy relay mode, and
`--relay-only` disables direct paths. Relay use contacts public services and is
subject to their capacity and availability.

## Session behavior

- The client binds loopback once. TCP health checks that send no SSH prefix do
  not consume an SSH login. Up to 48 channels are admitted per process.
- Direct pins the supplied peer IPv4 address as well as the PeerLink identity
  and ALPN. Relay-only clears IP transports, and verifies a selected relay path.
  Path verification rejects absent or ambiguous selections.
- Direct uses a conservative 1200-byte MTU, disabled MTU discovery/segmentation
  offload, and 512 KiB QUIC send window. Relay uses a 128 KiB send window and
  authenticated QUIC keepalive every three seconds. Only direct uses application
  ping failure detection; queued relay video must not make late pongs close every
  multiplexed session.
- New channels probe recovered direct hints after ten seconds. Existing streams
  retain their endpoint and relay connection while new streams move to direct.
  No automatic network-interface filtering or external route change is installed.
- Before forwarding any client SSH bytes, the remote banner must start `SSH-`
  and the selected path must pass verification. Only this preflight is retried
  (at most twice). After bridging begins, bytes and commands are never replayed.
  If SSH disconnects after a command, reconcile its result before a human retries.
- Output is coarse transport state on stderr; pairing codes, addresses, peer IDs
  and SSH payload are not logged. The program writes no runtime state files.
- Ctrl-C closes this process and its sessions. Do not replace a deployed binary
  while its sessions are in use. The library `run` future stops accepting when
  dropped; existing spawned bridges retain endpoints until process/runtime
  shutdown or connection closure. Embedders must own that runtime lifecycle.

## Verification scope

The automated tests use synthetic pairing material, ephemeral loopback listeners
and a synthetic SSH banner/echo target. They verify three concurrent 384 KiB
payloads, full payload equality, TCP/QUIC half-close behavior, rejection of an
unknown stream marker before opening the target, and CLI/policy rejection of
non-loopback TCP or implicit public relay use. They do not use a real sshd,
production keys, public relay, a device, VPN or existing transport listener.

The implementation is derived from the existing WAN SSH transport, preserving
its direct recovery and congested-relay correction. Existing private deployment
measurements are not benchmarks of this generic build. Different-ISP WAN,
public-relay throughput, interface-change resilience, and Android/iPhone viewer
stability require their own coordinated end-to-end acceptance.
