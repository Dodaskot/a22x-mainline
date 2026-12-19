# A22x data files

`a22x-data-files` implements the file boundary used by the modem manager
and data service for both lines. It shares the typed selection, counters,
address, DNS64 and freshness parsers in `network-core` and `bearer-core`.
There are no automatic writes, retries, bus calls or network operations.

## Owner contract

Create one `Files` per MM owner. Supply four trusted, close-on-exec read-only
directory handles in `Config`. The MM owner verifies their ancestors and
expected identities. Each directory must still be linked, owned by the
effective UID and unwritable by group and others. Children must be regular
single-link files on that directory's device with the same owner, no execute
or special bits and no group or other write access. Inert probes precede
stream opens. All stream opens are relative to the supplied directory, use
fixed names, do not follow links and set close-on-exec and nonblocking flags.

| Field | Entries | Consumption |
| --- | --- | --- |
| `sms: File` | `state`, `data_lane` | Complete LF-terminated observations, 8192 and 4096 bytes respectively. Their identities are pinned on attach. A missing legacy lane never establishes an owner. |
| `interface: Option<File>` | `ifalias` | The shared data interface, at most 512 bytes. Pass a clone of the same handle to link-io. A missing interface or alias makes this instance read-only. |
| `settings: File` | `data-sim`, `data-sim.new`, `dns64` | Selection up to 4096 bytes, atomic staging and optional resolver input up to 256 bytes. |
| `markers: File` | `a22x-data-off`, `a22x-radio-off` | The directory shared with the radio service. Any valid marker disables the corresponding function. |

`bind(binding)` accepts a nonzero generation. `interrupt(binding)` retires it.
Pass a newly verified directory to `replace_interface` on an interface change,
or `None` on loss. Reopen with independently verified inputs after a kernel
node identity change. A pinned descriptor cannot detect the original
directory being renamed. Revalidate path ancestry in the owner. Call
`owner_lost()` on owner withdrawal. This terminal state preserves any
uncertain token. The owner's durable journal remains authoritative across
restarts and reattachment.

## Observation

The n084 `state` summary may span multiple nonempty lines within its single
8192-byte limit. It must end in one LF. The data projection requires a
unique `pdn` field. Multiline records require complete `key=value` fields
with unique keys across all lines. The unchanged record goes to the status
and fast-IPv4 epoch parsers. The owner checks the n084 run independently.
Both `data_lane` and `ifalias` remain single-line observations.

`snapshot(now_ns, monotonic_ns)` takes BOOTTIME and MONOTONIC, in that order.
Both clocks must be nondecreasing. A complete observation checks the selection,
lane, markers and primary status on both sides of the alias read. A changed
observation fails. Only identical valid `FastV4Epoch` samples can suppress
stale IPv6 on a newly established fast IPv4 session. Failed DNS64 input
disables the whole optional resolver list. No resolver is built in.

`Snapshot` is copyable and comparable. Its fields mirror `data_service::Files`.
Use `setting()` for `network_core::Settings`. Explicit `1` or `2` selects
that line. Only a genuinely absent `data-sim` gives the legacy SIM1 default.
An invalid setting yields no selection. A failed descriptor check or failed
read returns an error. Roaming, loss of registration or a failed operation
never selects a backup line.

The observation gives `session: None` without PDN phase 5 or a usable alias
node. An existing empty alias gives `Some(Session::default())`. Apply
`fresh(&mut Primary, managed, missing, ready)` and the existing primary
session gate in the data service as appropriate. The owner retains control
of fresh registration, current APN, NM sender, activation, policy and link
setup. Only publish after independent confirmation of the correct settled
lane, live generation and complete addresses.

## Controlled effects

Before any effect, MM validates ownership and generation, records an exclusive
pending reservation with a fresh global `io_serial`, and obtains a current
observation. Serialize all writers to the settings directory. Call
`apply(binding, io_serial, now_ns, monotonic_ns, effect, &snapshot)`. The
original service operation remains separate from the IO serial. The method
compares the last successful observation with a second independent read,
including the identities of the critical files, before its first mutation.

- `Effect::Switch { op, from, apn }` requires the desired slot to match
  `op.binding.slot`, with the observed old lane unchanged, no switch pending,
  and both data and radio enabled. SIM1 takes no APN. SIM2 requires a
  borrowed `network_core::Apn` from the exact current binding. The port
  performs one unpadded write without truncation. A full write confirms
  command acceptance only. The owner must acquire another snapshot after
  setup and before any publication.
- `Effect::Store(store)` validates the binding of the NM poll. Its selected
  slot may differ from that binding. An existing matching choice is a no-op.
  Otherwise the port exclusively creates the staging file, writes the
  canonical two bytes, syncs and checks them, rechecks identities, renames
  atomically, syncs the directory and verifies the installed file. Existing
  staging files are never overwritten or removed. When the destination
  exists, Linux rename has no atomic compare-by-inode operation. The MM
  single-writer rule and final recheck are both required.

An error before mutation leaves no uncertain token. Any incomplete or failed
mutation returns `Outcome::Unknown` and blocks writes for both lines. Record
the terminal receipt in MM. `uncertain()` returns the exact IO operation.
To reconcile, collect an independent external receipt and new snapshot, then
call `reconcile(io_operation, outcome, &snapshot)`. A confirmed switch needs
the selected settled lane with a changed switch count. A rejected switch
needs the original lane. A confirmed store needs the intended explicit
choice, a rejected store the original file stamp. Both require no staging
file. Reconciliation checks the current state again and never repeats a write.
The caller manages any interrupted staging file under the external journal.

## Offline verification

Use a development checkout with sibling `native`, `network-core`,
`bearer-core` and the original Python source. Set `TMPDIR` to a private
writable test directory. The oracle creates synthetic files there. The Python
driver extracts only selected functions and uses in-memory file and clock
substitutes. The package excludes the oracle, fixtures and test drivers.

```sh
cargo fmt --check
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo test --locked --offline -j1
cargo build --locked --offline --release -j1 --lib --example data_files_oracle
python3 -B tests/differential.py "${CARGO_TARGET_DIR:-target}/release/examples/data_files_oracle"
```

For an archived Python baseline pass `--source path/to/a22x-modemd.py`
before the oracle command. The driver reports only totals and hashes.
Hardware behavior, live NM, real interfaces, external journaling and modem
command acceptance require separate integration checks.
