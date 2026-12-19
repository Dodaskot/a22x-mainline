# IMS dial plan

Both IMS workers use one immutable snapshot of public network prefixes. The
owner reads the public files named by `PROVIDERS` and `APNS_CONF`, passes the
bytes to `DialPlan::from_xml`, and replaces the snapshot when metadata changes.
An `Arc<DialPlan>` can be shared. No identity, destination, or SIM-specific
state is retained. The library does no file, bus, network, or modem I/O.

- `providers_status` and `apns_status` distinguish missing, invalid and parsed
  inputs. A malformed document contributes no rows. The other remains usable.
- `home_plmn(imsi)` borrows the unique five- or six-digit prefix. A missing
  or ambiguous result prevents deriving a home IMS domain.
- `home_region(imsi)` considers only direct provider countries. Two networks
  can yield the same country. One network in two countries yields no region.
- `full_number(number, imsi)` borrows a direct E.164 destination. National
  conversion requires 7–20 ASCII digits, one region and a valid E.164 result.
  A missing result leaves ordinary dialing to the caller.
- The default national formatter uses the Debian Phosh Evolution Data Server
  ABI (`libebook-contacts-1.2.so.4`, `libglib-2.0.so.0`). Library lookup is
  lazy and cached for the process. `national_formatter_available()` checks
  symbols, not individual country metadata. Without EDS, national conversion
  returns `None`. Supply `full_number_with` for a validating libphonenumber
  implementation. Python and its optional phonenumbers module are never
  loaded by the Rust library.

The XML reader is shared with the sibling `ims-reginfo` crate. Supply bounded
UTF-8 public files. A leading BOM and the local serviceproviders DTD
declarations for `serviceproviders.2.dtd` and `serviceproviders.dtd` are
accepted without opening the DTD. Other DTDs, entity declarations and
non-UTF-8 sources are outside this reader's supported input.

## Offline verification

Run from the crate root with `../ims-reginfo` present. The host check needs
an offline libc cache, Python 3, a C compiler and GLib. The optional
libphonenumber check also requires its C++ headers and library.

```sh
cargo test --offline --locked -j1
CHECK_LIBPHONENUMBER=1 bash tests/check.sh
```

On systems without EDS, set `CHECK_NO_EDS=1` to verify the unavailable path.
With the supplied ARM64 cross environment selected, run `bash tests/check.sh`
again. The cross check runs library and integration tests under QEMU. The
host check also covers rustdoc and Clippy. The comparator reads synthetic
transcripts from both original Python modules. Test-only DSOs exercise
success, rejection, empty and malformed output, and cleanup. The optional
C++ shim uses actual libphonenumber metadata under the same ABI. These checks
do not establish device EDS behavior. Examples and fixtures are excluded from
the package include list. Use `cargo build --offline --locked --release --lib`
to build just the library.
