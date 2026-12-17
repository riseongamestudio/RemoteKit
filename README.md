# RemoteKit

Remote development and device mirroring tools for SSH, Android Debug Bridge, Android video and iPhone video. PeerLink is the underlying transport. Keep the installed command names and host key pins when changing transports.

## Scope

- SSH carries authenticated remote sessions and binds client forwards to loopback.
- ADB uses a private local forward to the remote machine's existing ADB server.
- Android and iPhone viewers use isolated stream ports. Input is exclusive to a single operator per device.
- Default connections require no provider account. Optional account-backed transports must preserve independent app pairing and SSH verification. Never retry a command with an unknown result.

See [SSH transport](ssh/README.md) and [mobile clients](mobile/README.md) for setup and verification. The iPhone viewer requires a compatible external capture service. No installation or system service changes are performed by cloning it. Private keys, machine-specific addresses, device identifiers, recordings and runtime state do not belong here.
