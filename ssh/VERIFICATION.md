# Isolated verification — 2026-12-17

Windows x86_64, rustc/cargo 1.98.1, Visual Studio Build Tools MSVC 14.51.
Fresh temporary build directory outside the repository. Dependency resolved
from public HTTPS Git, pinned PeerLink
`00f9f0c5849da469949db4e69c04280c5734602d`; final verification used no Cargo
path patch or private vendored core. `Cargo.lock` records that public source.

| Check | Result |
| --- | --- |
| `cargo test --locked` | 3 passed, 0 failed, 0 ignored |
| Three concurrent synthetic SSH channels | Each 384 KiB plus SSH client banner echoed byte-for-byte; server banner preserved |
| Half close | Client write shutdown reached target, complete response and EOF returned |
| Invalid stream marker | Target accept count stayed zero before legitimate channels |
| Policy / CLI validation | Relay defaults off; explicit opt-in required; non-loopback TCP, zero ports, duplicate/unknown options rejected |
| `cargo clippy --locked --all-targets -- -D warnings` | Passed |
| `cargo fmt --all -- --check` | Passed |
| `cargo run --locked -- --help` | Built runnable CLI; printed usage and exited 0 without opening an endpoint |

PeerLink's isolated candidate verification also passed 10 tests, with 2 explicit
tests ignored (benchmark and public relay smoke), all-target check, formatting
and Clippy. Its added loopback test verifies tuned endpoint stream transfer and
the independent RPC ALPN. Existing RPC/stream constructors retain defaults.

No live binary, key, config, SSH alias, service, VPN, device, deployed forward,
or transport state was changed. No public-relay or real-WAN performance claim
is made for this generic build. MSRV 1.91 is declared, but this run used 1.98.1.
