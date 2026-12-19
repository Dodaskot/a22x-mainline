# IMS registration observations

Use one `RegInfo::new(aor, contact_uri)` per SIP dialog and SIM. The caller
authenticates the NOTIFY, validates its dialog and media type, and handles
empty bodies. Pass the original UTF-8 bytes to `apply`. A dialog reset can
reuse the validated identities through `reset`.

* `apply` returns the observation for this message. Invalid XML and invalid
  rows leave the stored version and contacts intact. A stale, well-formed
  message clears transient diagnostics and returns `Unchanged`. A gap in a
  partial inventory clears the rows and returns `Resync`.
* Check `binding_event()` for an explicit event before acting. A `Lost`
  verdict can also follow expiration or an inconclusive mixture of events.
  `matches_aor()` rejects unsupported identities. When using `uri_key`
  directly, compare only successfully parsed keys.
* Only `detail()`, `profile()` and the enum labels are suitable diagnostics.
  Keep XML, identity strings and registrar IDs out of logs.
* The registration path caps bodies at 65,536 bytes, IDs at 256 Unicode
  characters and the final inventory at 256 rows. It rejects DTDs. It
  processes the root metadata and rows as events without storing an XML tree.

The standalone `xml::parse` reader accepts one in-memory UTF-8 document and
emits borrowed namespace-aware events. The caller sets its own input limit.
A start tag has zero-based depth and unqualified attribute lookup. Empty
elements emit both start and end events. Comments and processing instructions
are ignored. Text and CDATA can arrive in several fragments. The reader
does not load resources or support DTDs. Commit staged results only after
the full parse succeeds.

## Offline verification

Run the following inside this crate with the role environment loaded.

```bash
cargo test --offline --locked -j1
cargo clippy --all-targets --offline --locked -j1 -- -D warnings
cargo build --offline --locked --release --lib --example differential -j1
python3 -B -I tests/differential.py "$CARGO_TARGET_DIR/release/examples/differential"
(
  rust_arm64
  cargo test --offline --locked --lib --tests -j1
  cargo build --offline --locked --release --lib --example differential -j1
  python3 -B -I tests/differential.py qemu-aarch64 -L "$PKG_CONFIG_SYSROOT_DIR" \
    "$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/examples/differential"
)
```

The example is a synthetic conformance probe. The host script compares its
output with both original Python modules. Only the Rust library belongs in
the service. It has no third-party dependencies and requires no Python runtime.
