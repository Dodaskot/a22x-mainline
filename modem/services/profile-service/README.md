# Secondary profile service

The MM owner keeps one `a22x_profile_service::Service` for the process
lifetime. `Service::new(false)` still resolves the secondary home.
`Service::new(true)` also admits the initial profile sequence. No operation
in this crate opens a file, bus, network connection or device.

## Integration

1. Bind a nonzero, strictly newer SIM2 generation. Handle any cancellation,
   reader closure or home withdrawal returned by `bind`. Rebinding the same
   current generation is idempotent. Explicitly `interrupt` on ownership
   loss. Replacing the service would lose its outstanding uncertainty barrier.
2. Feed fresh paired `Clocks` and an independent `Snapshot` to `observe`.
   Every `Update.ticket` carries a card key, binding, serial, issue time
   and one `Effect`. Check the ticket before dispatch. Preserve the separate
   MM reservation serial. `operation(ticket)` identifies the nested
   settings read only.
3. Before inspection the descriptor adapter validates `inputs.networks()`.
   Use its `known` predicate during both bracketed restore and polling.
   `profile-home` owns the inspection and flight. The adapter returns
   `Completion::Inspected` or `Resolved` with the exact cut for the ticket.
   The service verifies the home against the public catalogue and validated
   index again. A new home remains private until its pair claim succeeds.
4. The owner performs the two read-only settings passes through
   `profile-policy`. Pass the resulting `Decision` to `complete`. A stale
   serial or binding cannot complete a different operation. Forward
   `policy_changed` and cancel pending reads on policy changes.
5. For `Build`, return `Completion::Build(inputs)` with a fresh coherent
   selection. The service validates the JSON indexes through `profile-index`
   and produces the initial profile through `apn-core`. Only a private
   handle goes into the next ticket.
6. Only the MM owner can admit a physical operation. After its durable
   reservation, call `authorize` immediately before Begin or Submit. Use
   `Recheck::Begin(fresh_cut)` or `Recheck::Submit(fresh_inputs)`. Submit
   compares both the selected tuple and the full rebuilt 320-byte body.
   A failed substantive recheck spends the ticket's authorization. A permit
   is borrowed for immediate use. Never cache or log the body.
7. Report one result via `complete(ticket, clocks, result, snapshot)`.
   Use `Outcome::Rejected` only with evidence of non-execution. Ambiguity
   requires `Outcome::Unknown`. A card change at authorization hides the
   old selection immediately. The next completion or observation retires
   the binding and reports cancellation. Honor `deadline_ns` together
   with the adapter's own earlier read deadline.
8. Keep an unresolved ticket blocked across replacement cards and callbacks.
   Only `reconcile` with a separate conclusive verdict clears that barrier.
   This never replays the operation.

`home()` is the secondary home operator, independent of the serving network.
`apn(binding)` borrows the current selection for that binding. Data routing
and its separate dwell and ownership checks stay with the data owner.
Treat the APN fields, home, profile contents and bus projections as private.

## Input and verification boundaries

`File::Missing` means verified absence. A bad or inaccessible file means
`File::Invalid`. The two UTF-8 XML catalogues are each bounded to 4 MiB.
The parser accepts the two known external serviceproviders DTD filenames
without opening them. Other DTDs and entity declarations are rejected.
A null row in the generated index still identifies a known network. With
the default policy it blocks selection. The separate `File::Common` policy
can supply an anonymous profile for unresolved rows of a valid data index.
An indexed profile always wins. Invalid indexes, invalid initial policies,
manual overrides and the current card and command checks retain their
existing effect. A profile alone never grants permission to attach.
The XML prefix set and borrowed index are local to each snapshot.

Run `bash tests/check.sh` in the crate root with all sibling dependencies
and the Python source tree. Repeat in the supplied ARM64 cross environment
with a separate target directory. The lifecycle tests use synthetic records
and typed, in-memory settings replies. The comparator runs selected original
Python definitions in an isolated temporary directory with inert claim and
submission callbacks. Probe time and memory include the comparator and, on
ARM64, QEMU. Neither the test scripts nor the oracle ship in the library.

## Shared lookup and held secondary profiles

The MM owner uses `reading_home()` to reserve the common identity window.
This includes inspection, pairing, an outstanding fallback and unresolved
delivery. For a held lookup without a home, `begin_fallback` can return one
request for the same card and binding. Keep its serial and check fresh
`card()`, binding, work and home when supplying the external controller's
profile guard. The request conveys no permission to operate a device.

Use the existing mm-sim-state controller for the paired observation. Its
earlier 4.5 second read timeout and uncertainty barrier still apply. Return
only the confirmed home via `complete_fallback` with fresh evidence and
catalogues. A confirmed terminal failure can return None. Keep unknown
delivery blocked until the controller independently reconciles it. Handle
withdrawal through `interrupt`. A stale token cannot complete another
request. The outer ten-second validity window, clock drift check and fresh
network and APN checks also apply. A successful response goes through
the ordinary one-second delay, settings and submission checks.

The `automatic_trace` example and `tests/automatic_trace.py` compare
ordered synthetic state and callback traces. The Python harness requires
a directory containing pinned `modemd.py` and `automatic.py` sources.
Neither harness is packaged with the library.
