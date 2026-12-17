# Mobile clients

Portable Python entry point extracted from working SSH/ADB and mirror launchers.
It uses stock OpenSSH and preserves SSH host-key verification. It has no account,
device serial, key, private address, service installer or bundled executable.
Python 3.10+ is required. Android additionally needs local `adb`, `scrcpy` and an
already-running, loopback-only ADB server on the remote Mac/Linux host. The remote
host needs Python 3 for the Android mirror port reservation.

Copy `config.example.json` to a private location outside the checkout. Set an
existing SSH alias with a verified host key, executable paths and optional device
serial. Configure SSH authentication yourself; this tool never accepts a password,
disables a host-key check or starts a shared ADB server. Remote commands target a
POSIX shell. Windows/macOS/Linux can run the Python client; the optional iPhone
viewer is Windows-only.

```sh
python mobile/remotekit_mobile.py --config /private/mobile.json validate
python mobile/remotekit_mobile.py --config /private/mobile.json adb -- devices -l
python mobile/remotekit_mobile.py --config /private/mobile.json adb --serial DEVICE -- get-state
python mobile/remotekit_mobile.py --config /private/mobile.json android-mirror --serial DEVICE --view-only
python mobile/remotekit_mobile.py --config /private/mobile.json android-mirror --serial DEVICE --headless --record /private/capture.mkv --seconds 10
python mobile/remotekit_mobile.py --config /private/mobile.json adb-tunnel
```

`adb-tunnel` prints its private `ADB_SERVER_SOCKET` and receipt path; leave the
command running and use that socket explicitly from another terminal. Stop with
Ctrl+C. One-shot `adb` commands write stdout/stderr to the printed session log and
return the ADB exit code. ADB server lifecycle commands and endpoint flags are
rejected. Installing an APK uses normal `adb --serial DEVICE -- install -r ...`;
it can still trigger a confirmation on the device. Do not use `clear`, uninstall,
replace a differently signed app or change device policy to get around a prompt.

Each invocation owns its SSH processes and loopback ports. Android mirrors also
hold a remote atomic port reservation until SSH stdin closes, preventing mirrors
on separate client computers from choosing the same remote video port. A failed
bind is retried; an existing listener is never adopted or stopped. Cleanup closes
only retained child handles, keeps remote ADB/shared services running and does
not replay commands after a disconnect. Viewers may coexist; device input still
requires one operator to hold the device and explicitly hand it off. View-only
mode is the default choice for observers (pass `--view-only`).

Runtime logs/receipts live under `~/.local/state/remotekit-mobile/<UUID>/`, or
`--state-dir`. Keep this directory private: ADB output and remote stderr may
contain application data. It is not a cross-process device ownership service.
No logs, recordings or runtime state belong in the source repository.

## iPhone adapter and Windows viewer

```sh
dotnet build mobile/iphone-viewer/RemoteKitIPhoneMirror.csproj -c Release
python mobile/remotekit_mobile.py --config /private/mobile.json iphone-mirror
```

Set `iphone_viewer_command` to the built executable and `{url}`. WPF/WIC decodes
JPEG without a bundled native DLL; an independently installed, architecture-
compatible `turbojpeg.dll` beside the viewer enables the optional faster decoder.
No third-party binary is distributed here. WPF requires Windows and .NET 8 Desktop
Runtime (or a separately published self-contained build).

This first package includes the client and viewer, **not a Mac capture server**.
`iphone_lease_command` must point at an operator-installed compatible capture
service. Required lease protocol over SSH stdin/stdout:

- Emit exactly one JSON line `{"port": 12345, "token": "random-url-safe-capability"}`
  only after its remote loopback HTTP service is ready.
- Token is a random URL-safe string of 16–256 characters. No device credentials
  are exchanged. Keep it out of command output/logs.
- Keep the lease alive on `ping` lines; release only this viewer lease on EOF.
  A shared capture stream must stop only when its final lease exits.
- Serve `/healthz` and authenticated `/ws?token=...`. The WebSocket carries binary
  JPEG frames and input JSON used by the viewer (`down`, `move`, `up`, `action`).
  The viewer also accepts frame metadata messages from the original protocol.

The client forwards HTTP only to `127.0.0.1` over pinned SSH. A local capability URL
is passed to the viewer argv but is not persisted in the receipt. Other processes
under the same local account may inspect argv, so the account must be trusted.
Installing the server, enabling camera/screen/input access and pairing a phone are
explicit operator setup. No fake capture or unsupported iOS control is provided.

## Offline verification

```sh
python -m unittest discover -s mobile -p 'test_*.py' -v
```

Tests cover rejected SSH-option injection, strict ports, pinned loopback forwards,
bounded lease messages, owned-handle cleanup, no replay on transport loss, config
validation without process creation and explicit ADB endpoint selection. They do
not claim a live phone, WAN throughput or capture-server compatibility. Existing
private launchers and device sessions are not modified by this package.
