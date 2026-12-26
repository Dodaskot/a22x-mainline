# Home-network APN policy

The `apn-core` library is stateless and has no I/O. Both SIMs use the same
functions with independent inputs. The sole dependency is the XML reader
in the sibling `ims-reginfo` crate, including `Element::attribute_count`.

## Owner boundary

The owner resolves one home PLMN and supplies lookups for that same PLMN
and generation from the validated indexes in `profile-native`. APN core
never opens a path, parses a JSON index, or starts an operation.

| Owner observation | Input |
| --- | --- |
| Missing legacy data index or absent home in a valid index | `Indexed::Absent` |
| Unreadable or invalid data index | `Indexed::Invalid` |
| Explicit null for this home | `Indexed::Blocked` |
| Valid data entry | `Indexed::Profile { kind, name }` |
| Missing optional initial policy or absent home in a valid policy | `Initial::Absent` |
| Unreadable, linked, nonregular, oversized or invalid initial policy | `Initial::Invalid` |
| Valid owner selection | `Initial::Pair { source, target }` |

Use protocol bytes 2, 5 and 6 for IP, IPv6 and IPv4v6, respectively. Pass
`override_exists = true` for any existing APN override, including a dangling
symlink. The owner performs the optional policy no-follow and regular-file
checks and limits its JSON to 65,536 bytes.

## Selection

- `apn_auto(home, indexed, catalogue)` uses `local_apn` only for an absent
  index entry. `Apn::fields()` borrows the four fields for immediate handoff.
  Keep them out of logs. Duplicated identical rows are accepted. Conflicting
  or ineligible matching Internet rows invalidate selection.
- `initial_name(home, data_name, initial, catalogue)` checks the optional
  source/target pair. `initial_from_catalogue` requires all matching target
  rows to be anonymous, dual-stack and strictly default + SUPL.
- `initial_profile(home, indexed, wanted, override_exists, initial, catalogue)`
  produces 320 bytes only for an exact, anonymous, indexed dual-stack
  selection. It starts with a fresh zeroed buffer on every invocation.
  A caller with an automatic selection can pass `auto.as_ref().map(Apn::fields)`
  for `wanted`.

Supply at most 4 MiB of UTF-8 MBPI XML, or `None` if unavailable. The parser
also accepts ASCII declarations for ASCII files. It rejects unsupported
encodings, DOCTYPE and ENTITY tokens, malformed XML, unexpected roots and
unexpected direct children. The owner controls input refresh. No lookup
or subscriber details are cached across calls.

## Offline verification

Run `bash tests/check.sh` from this crate with its sibling dependency
present. Select the provided ARM64 cross environment and repeat for QEMU.
The host test extracts only the APN functions, their constants and helpers
from the original Python source. It uses synthetic files inside a temporary
directory. Its index lookup scenarios model the interface to `profile-native`.
The binary checks all four APN fields and every byte of the initial profile
without dumping their values.

The probe reports process CPU time and peak resident memory, which include
the test harness and QEMU when applicable. Build only the library with
`cargo build --offline --locked --release --lib -j1`. The package include
list excludes the transcript generator, fixtures and comparator.

## Common Internet directory

`CommonInternet` is a separate opt-in policy for an unresolved home network.
The caller supplies sealed public catalogues with the known MBPI external
DTD declaration removed. Each GSM group contributes its anonymous Internet
names to the intersection for each exact MCC and MNC. An empty group
blocks selection. A unique name must also pass the anonymous dual-stack
default and SUPL filter on every matching Android-format row. These views
may be generated from the same package. Duplicate rows confer no priority.
Plan names are descriptive and no plan is inferred from a subscriber.
The key is the confirmed home code with the original MNC length.
The original `apn_auto` and `Indexed::Blocked` behavior is unchanged.
