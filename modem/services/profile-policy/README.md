# A22x Internet profile policy

This library implements the selection and read-only policy in `sim2_profile.py`
from `accepted` through `prefer`. It shares `Operation`, `Binding`, `Error` and
the NM sender check with `a22x-network-core`. The two XML sources use the
streaming reader in `ims-reginfo`. The caller owns all I/O and timing.

## Selection

Use `marked` and `auto` to identify a slot's managed profile. `prefer` returns
a preference for a single observation. A matching active handle may select
between equal scores. Otherwise, rank by card identity, operator identity,
device binding, then signed autoconnect priority. An unresolved tie, a bad
managed profile, duplicate managed profiles, or an unknown active handle
blocks selection. A home-only winner requires known non-roaming status.

`accepted` applies the stricter single-snapshot rule used by the companion.
It excludes ambiguous card or initial bearer constraints even on losing
profiles. Only an eligible operator or managed profile with automatic
configuration and both automatic IP methods can be accepted. A disallowed
winner ends the check. No operation here can activate a connection.

### Selecting a profile without a card identifier

For either BOOT slot use `accepted_pinned(rows, binding, policy)`,
`prefer_pinned(rows, binding, context)`, `auto_pinned(profile, binding)` and
`ReadSettings::start_pinned(op, now_ns, policy)`. A positive selection requires
the exact device and interface names for that slot in `network-core` and an
empty card identifier. A marker or operator match alone cannot bind a profile.
A malformed managed profile targeting this device still blocks selection.
The original functions keep the Python behavior for callers using that format.

Pass **all** settings to the reader. Pinning limits the candidates while the
two-pass comparison still covers every GSM profile, including the other slot.
The owner must check that the observed modem matches the current binding and
has an empty `sim_id` before constructing a device policy.

### Projecting a GetSettings reply

- Preserve the exact `connection.type`. A missing type is a protocol failure
  during a live read. Non-GSM rows do not enter the snapshot comparison.
- Reject duplicate map keys and wrongly typed values at the decoder by
  returning `Reply::Failed(Error::Protocol)`. This can end malformed reads
  before the Python final validation. Accept only real booleans for
  `home-only`, `auto-config` and `initial-eps-bearer-configure`.
- Project absent flags as false except `connection.autoconnect`, which uses
  `None` and defaults to true. Use `Connection::linked` for any nonempty
  controller, master or secondaries. Use `i32` for autoconnect priority.
- Set `Profile::marker` and `Profile::role` from the exact `MARKER` and `ROLE`
  entries of `user.data`. Preserve absence. Use `Apn::classify` before
  discarding the value. Even an empty APN key blocks strict acceptance.
- Use only nonempty flags for sensitive or unused settings such as the
  username and password. Never request secrets. The caller must keep
  profile values, equality stamps and returned handles out of diagnostics.

## Driving ReadSettings

Start one `ReadSettings::<Stamp>::start(op, now_ns, DevicePolicy { device,
home, roaming })` per matching operation. Use a fresh nonzero serial and
the current binding generation. Use BOOTTIME nanoseconds throughout.

Dispatch each `effect()` ticket at most once on the same connection with
`NO_AUTO_START`. The method budget is 500 ms and the entire read has 3 s.
Use the earlier deadline from `Call::deadline_ns`. Expiry is inclusive.

| Effect | Destination | Call | Typed reply |
| --- | --- | --- | --- |
| `GetNameOwner` | `DBUS` | `org.freedesktop.DBus.GetNameOwner(NM)` at `/org/freedesktop/DBus` | `Reply::Owner` |
| `ListConnections` | observed unique owner | `org.freedesktop.NetworkManager.Settings.ListConnections` at `SETTINGS` | `Reply::Paths` |
| `GetSettings` | same owner | `org.freedesktop.NetworkManager.Settings.Connection.GetSettings` at supplied path | `Reply::Settings { profile, stamp }` |

Call `advance(ticket, now_ns, source, reply)` with the actual sender in
`Source::SameBus(sender)` or use `Source::DifferentBus`. Only the daemon
may answer the owner lookup. NM replies must come from the pinned unique
owner. Each list must contain 1–128 distinct numeric Settings paths.

`Stamp: Eq` must witness equality of the **entire** typed GSM settings
dictionary across reads, including ignored fields and all unselected GSM
rows. Use a caller-issued opaque token for canonical, exact equality, with
map order ignored. Preserve ordered sequences and types. A version number,
a profile projection or a constant token is insufficient. The reducer keeps
only path handles, stamps, the owner and the current policy and ranking.
Release any adapter-side comparison state on cancellation or completion.

- `Ok(None)` advances to the next call. A stale ticket returns
  `Err(Error::Stale)` without changing the pending operation.
- `Ok(Some(decision))` is terminal. Match `decision.op` to the pending
  profile-auto ticket and deliver `Completion::Settings(decision.allowed())`
  once. A positive result requires two identical GSM snapshots, the same
  choice, and matching owners before, between and after the two passes.
- Drive `expire(now_ns)` from `deadline_ns()`. A timeout also yields one
  terminal decision. Call `interrupt(binding)` or `close()` on withdrawal,
  connection loss, owner change or a matching policy cancellation. Discard
  pending callbacks for that operation. Cancellation produces no completion.

## Operator catalogues

`networks(mbpi, android, index)` accepts immutable bytes and the validated
operator keys returned by the profile index owner. Each XML input must be
nonempty and at most 4 MiB. Only unqualified `network-id` elements in MBPI
and `apn` elements in Android contribute MCC and MNC digits. Missing index
data or an invalid key rejects the complete operation. A verified empty
index is valid. Cache the resulting set only for the same input generation.

Check the components separately before combining them. MCC has three ASCII
digits and MNC has two or three. Keep leading zeroes. A malformed row is
ignored even when concatenation alone would have produced a plausible key.
The differential suite checks this intentional correction separately from the
legacy result and keeps the original parser checks for every input.

The shared parser accepts UTF-8 and rejects DTDs. This is stricter than
ElementTree on some inputs. A case-insensitive entity declaration marker
also invalidates a document, including inside comments. Parsing a malformed
suffix discards all staged entries.

## Offline verification

Run in a checkout with sibling `network-core`, `native` and `ims-reginfo`.
The differential driver reads selected function definitions from the original
source and uses only in-memory synthetic data. It requires the development
source tree. Neither the Python driver nor the oracle ships with the library.

```sh
cargo fmt --check
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo test --locked --offline -j1
cargo build --locked --offline --release -j1 --lib --example policy_oracle
python3 -B tests/differential.py "${CARGO_TARGET_DIR:-target}/release/examples/policy_oracle"
```
