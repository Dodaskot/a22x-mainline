# a22x-profile-io

This Linux library connects the MM owner's admitted file descriptors and D-Bus
connection to the profile parsers and state machines. It uses no Python at
runtime. It opens no bus or device and has no network activation, deactivation,
profile update or secret-query operation.

## File contract

The caller validates the path, ancestry, mount and package generation before
supplying a `Config`. The caller must withdraw the owner on replacement of a
directory, replacement of a separately admitted data path, or a change to an
attested absence. A descriptor by itself cannot verify the current pathname.

Production requires real and effective UID and GID zero. All descriptors must
be read-only and close-on-exec. Each directory must have `O_DIRECTORY`, owner
`0:0`, and mode `0700`, `0750` or `0755`. The following regular files must
have owner `0:0` and one link. The library uses no-follow operations on fixed
leaves below the supplied directories.

| Source | Accepted file | Mode | Length |
| --- | --- | --- | --- |
| `catalogues` | `serviceproviders.xml` and `apns-conf.xml` | `0644` | 1 through 4 MiB each |
| `data` | Optional admitted shared JSON FD | `0600` | 1 through 4 MiB |
| `policy` | Optional `data-catalogue` | `0600` | Exact ASCII `common-internet-v1` with one LF |
| `policy` | Optional `initial-apns.json` | `0600` | 1 through 65536 bytes |
| `run` | Lookup or attach marker | `0600` | 0 |
| `run` | Pair marker | `0600` | 32 |
| `run` | Owner receipt | `0600` | 40 |

Supply `data: None` only for attested absence. A supplied descriptor may
contain a shared JSON object or a data-only index. Both opening paths
validate the whole document with `a22x-profile-index`, including duplicate
decoded keys and syntax outside the selected section. Only the top-level
`data_profiles_v1` object is copied into `Inputs.data`. A valid document
without that section yields `File::Bytes(b"{}")`. Invalid input fails
admission. The original read buffer is cleared on success and on errors.
Every snapshot checks the full original descriptor metadata and EOF at
the original length, even when the retained projection is shorter.
This crate never searches for private profile paths.
A broken link, incorrect metadata or a partial read cannot become a missing
file. Any `policy/apn` entry prevents automatic attach selection. Any
`run/a22x-data-off` entry disables data. Neither entry is followed or read.

`Storage::open(config)` and `Storage::snapshot()` provide shared catalogue
access for either slot without a secondary journal. The result is
`(Inputs, data_enabled)`. An owner holding `Files` can call `Files::inputs()`
for the same view. Each view borrows the current bytes. Immutable input
metadata is rechecked on every snapshot. An updated initial policy is read
again and parsed by the profile service during selection.

## Secondary owner

1. Open `Files` once. Call `bind(binding)` with a strictly increasing Slot Two
   generation and `select_card(binding, key)` with the independent observed
   card key. A card change requires interrupting the old owner.
2. Use `snapshot(binding, clocks)` and `fill_legacy` to fill the three file
   observations. MM provides all remaining evidence independently. Deliver
   this evidence to `Service::observe`.
3. Admit a returned ticket in MM before executing its effect. Use `inspect`,
   `restore` and `poll_home` with `profile_home::Source`. Use `apply` with
   `Request::Claim` or `Request::Build` for the corresponding effects.
4. For `ReadSettings` give `apply` the exact serial, the public device ID,
   and `Service::home()`. The reader checks the resolved pair and uses
   `ReadSettings::start_pinned`. A return of `None` requires the asynchronous
   loop below. Every `Ready` goes to `Service::complete` once with current
   evidence. An owner rejecting an operation before execution reports its
   known rejection. It reports uncertainty after an ambiguous attempt.
5. MM controls admission and final transport for `begin` and `submit`.
   Each method spends its own reservation, rechecks the context, and calls
   `Service::authorize`. Its one-shot callback receives only the checked
   immutable array selected for that ticket. MM must still verify ownership
   immediately before committing an action. No callback is retained.
6. Apply `Update.cancel` with `cancel` and `Update.close_reader` with
   `close_reader`. On owner loss interrupt both `Files` and `Service` and
   close the external source. Preserve `uncertain()` until an independently
   proven `reconcile` on the same ticket. Never replay a spent serial or
   remove a journal entry to clear a failure.

Before a confirmed switch the MM owner can call `Files::confirmed(binding)`
to recheck the selected card, both lookup and pair markers, their exact
identities and owner receipts, and the decoded pair against the resolved
one. The result is a read-only home observation. The caller still checks
its current binding, evidence, APN and operation authorization independently.

## Settings loop

Pass the same registered `dbus::blocking::Connection` to `Files::step`,
forward messages from that connection to `dispatch(now_ns, message)`,
and schedule `poll(clocks)` by `deadline_ns()`. Reschedule `step` after an
accepted reply. The owner schedules the earlier of the service and reader
deadlines. The owner supplies boottime nanoseconds and subscribes to relevant
owner and settings changes. A change or loss of the owner invalidates the
operation.

Each step enqueues at most one read. `GetNameOwner` addresses the bus daemon.
`ListConnections` and `GetSettings` address the observed unique owner.
All messages disable autostart. The reader checks destination, sender,
reply serial, signature, deadlines and two complete typed GSM snapshots.
It ignores dictionary order, retains array order, rejects duplicate keys
and checks unselected profiles too. It rejects unsupported descriptors
and oversized replies. The bounds are 128 connections, 128 sections,
512 fields per section, 8192 values, 8192 bytes per text value,
128 KiB per canonical row and depth 16. The buffer is cleared on drop.
No profiles or reply values are logged.

The standalone `Read::new_pinned` works for both slots. `Read::with_policy`
allows explicit selection of a compatible reducer. `Read::new` preserves the
unrestricted legacy Python ranking for differential checks. The production
`Files` path requires matching device and interface names and never fabricates
a card identifier.

## Journal and recovery

The primary marker name is `a22x-secondary-KIND-RUN-EPOCH-CARD_EVENT`.
The pair stores four little-endian 64-bit values for serial, event, source
and control. Its companion `.owner-v1` stores five little-endian 64-bit
values for run, epoch, card event, owner generation and ticket serial.
The marker contains no subscriber or network identity. Creation is exclusive
and each file and directory is synchronized. A failed or short write leaves
the name spent. The marker and receipt are separate creations. A missing
companion cannot make an existing barrier disappear.

Two valid legacy markers with no receipts permit read-only recovery via
`Inspection::restore`. New markers require both receipts, the same owner
generation and increasing serials. A missing or mismatched component blocks
another lookup. Same-content replacement of an already accepted witness
invalidates a pending action. The journal lives for the lifetime of the
supplied run directory. MM owns admission and recovery across boot changes.

## Offline verification

With all sibling crates staged, run `cargo test --locked --offline -j1`.
The test-only script `tests/reference.py` executes selected AST definitions
from the packaged `sim2_profile.py` against fake files and fake responses.
For cross tests generate the output on the host with
`python3 -ISB tests/reference.py` and set `A22X_PROFILE_IO_REFERENCE` to
its absolute path in the isolated test tree. Tests create temporary fixtures
under `TMPDIR` or the test working directory. They use in-memory D-Bus
messages, synthetic observations and callbacks with no transport.

## Automatic Internet policy

A root-owned `data-catalogue` enables the shared Internet directory for
all current home networks. It stores no subscriber, slot or APN values.
Removing it restores the original generated index policy. Either change
invalidates previously prepared attach packets. The directory is built
from sealed package files on admission and checked by file identity
on each snapshot. A manual APN takes precedence. The service never
creates the policy file itself.
