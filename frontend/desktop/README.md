# Fabric investigation for Fedora

The desktop application runs the Evidence desk in a local WebKitGTK window.
It shares its Solid views and Rust/Wasm reducer with the web application.
The main window can issue one scoped query at a time through the native
`query` command. The operating-system account supplies the reader credential.

Build the desktop assets from the repository root using the pinned Rust toolchain
with the `wasm32-unknown-unknown` target, Node with npm, and the Fedora Tauri
development packages for GTK 3 and WebKitGTK 4.1.

```sh
export CARGO_TARGET_DIR=/data/cargo-target TMPDIR=/data/tmp
frontend/evidence-desk/build-wasm.sh
(cd frontend/evidence-desk && npm ci && npm run check && npm run build:desktop)
cargo build --manifest-path frontend/desktop/Cargo.toml --locked --release
```

Before starting `fabric-desktop`, set the following in its native environment.

| Setting | Value |
| --- | --- |
| `FABRIC_DESKTOP_ENDPOINT` | A numeric loopback IP address and port of a running Fabric query service |
| `FABRIC_DESKTOP_CREDENTIAL_FILE` | Absolute path to the account's private reader credential |
| `FABRIC_DESKTOP_AUTHORITY` | Expected canonical authority |
| `FABRIC_DESKTOP_SOURCES` | Comma-separated allowed source identifiers |

The desktop command checks the request against the configured authority and
sources and validates the response. It reads the credential from an owned,
private regular file when it connects. Cancelling in the window discards the
result. A native read already in progress retains its single permit until it
finishes or its query deadline expires.

The private credential reader keeps its own slot until the file read returns,
including after the query deadline. Tauri decodes the IPC envelope before the
native command checks the 256 KiB limit on the typed query.
