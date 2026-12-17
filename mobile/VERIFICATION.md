# Offline verification

Verified on Windows with Python 3.11 and .NET SDK 8.0.428.

- `python -m unittest discover -s mobile -p 'test_*.py' -v`: 11/11 PASS.
- `dotnet build mobile/iphone-viewer/RemoteKitIPhoneMirror.csproj -c Release --ignore-failed-sources -p:NuGetAudit=false -o mobile/iphone-viewer/bin/verify`:
  PASS, zero warnings and zero errors. Build output and caches were removed.
- Source scan for the originating workstation's username, SSH alias, device
  serial, private LAN prefix and private tool paths: no matches.
- No key, executable, native DLL, phone identifier, recording, runtime receipt,
  private configuration or original launcher log was copied into the package.
- No existing launcher/configuration, remote service, SSH tunnel, ADB server,
  phone or other session was modified. No Git push was performed.

The tests mock subprocesses. They verify command/cleanup behavior, not a new
end-to-end mirror session. Mac iPhone capture remains an external adapter
dependency; this package supplies its client protocol and Windows viewer source.
Live validation and WAN throughput measurement are separate future work.
