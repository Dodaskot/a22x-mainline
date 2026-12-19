# A22x MM notification port

`a22x_mm_notification::Controller` (alias `Port`) belongs to the MM owner's
event loop alongside the existing Inbox. The D11 and D18 routes stay
separate. No new transport, signal emitter, client connection, writer,
persistent state or helper implementation is introduced.

| Source | Admission evidence | Single delivery site |
| --- | --- | --- |
| SIM1 CB | Durable reservation from the existing cb-watcher and fresh owner verification | Existing a22x-notify through watcher.apply |
| Incoming SMS on either SIM | Inbox update plus current incoming backend object | MM Messaging.Added(path, true) |
| SIM1 MMS | Confirmed live collector, held files, Inbox binary publication and collector acknowledgement | MM Messaging.Added(path, true) |
| Dismissal or MMS withdrawal | Matching Inbox removal and vanished backend object previously announced here | MM Messaging.Deleted(path) |

Only CB invokes a desktop executable. For ordinary SMS and binary MMS the
existing messaging client receives MM signals and owns its presentation.
The desktop port stores only a binding, object ID, optional opaque MMS
request and announcement phase. It never requests sender, timestamp, text
or a copy of the binary payload. No client content is logged.

## Owner sequence

1. Keep one `Controller::new(Option<Watcher>)` for the backend lifetime.
   The owner independently admits the installation and opens the watcher
   following [its contract](../cb-watcher/README.md). `None` selects a
   messages-only controller. Explicitly supply `set_desktop(available)`.
   It starts disabled. Never infer authority from a visible SIM or file.
2. Before breaking apart an accepted `Inbox::poll`, `poll_with` or
   `withdraw_mms` result, call `observe(&backend, &inbox, &update)`.
   Preserve the owner's existing completion, archive and MMS forget paths.
   No inventory scan, old object or standalone change grants eligibility.
3. For an authorized MMS `Action::Publish` pass the original owned action
   once to `publish_mms(&mut backend, &mut inbox, &mut mms, now_ns, action)`.
   This performs the paired Inbox publication and collector acknowledgement.
   Stop on error and reconcile independently. Keep the existing owner
   handling for Export, Advertise, Refresh and Withdraw. Withdrawal removes
   binary objects without archiving their sources.
4. While draining matching backend changes in MM's publish.rs, pass the
   original incoming change to
   `change(&backend, &inbox, mms.as_ref(), change, now_ns, verify)`.
   `verify(Binding) -> bool` independently checks the physical witness,
   current owner and publication authority. Consume the optional
   `Message { owner, id, kind, event }` immediately at the single existing
   signal site. Update Messages before the signal. Never send a second
   signal for the same change. A missing grant produces no desktop effect.
   Existing object/property publication, outgoing changes and unrelated
   MM interfaces remain the owner's responsibility.
5. On SIM1 call `bind(&backend, owner, run_ns, card_event, now_ns)` for CB,
   then seed the cursor immediately. Continue the regular source cadence
   through `step(&backend, owner, now_ns, sec)`, including while disabled.
   Pass an optional complete SEC snapshot. Apply each ready key in order
   using `apply(&backend, key, now_ns, verify)` with a fresh check of the
   same run, physical card event, READY and authority. Handle synchronous
   outcomes and completions from step or `poll(now_ns)`. Honor
   `deadline_ns()` in CLOCK_BOOTTIME nanoseconds. The watcher alone
   launches and reaps children.
6. On owner loss call `interrupt(owner)` before Inbox interruption and line
   replacement. Continue polling while `busy()`. A stale callback cannot
   authorize the new generation. An authorization failure consumes the
   opportunity. An uncertain handoff must never be resubmitted.

Disconnecting the desktop revokes unconsumed opportunities. Withheld CB
keys settle at the watcher's existing authorization deadline. Reconnection
can delay fresh input while these keys drain. A withheld backlog is
discarded conservatively until idle. Already handed-off effects cannot be
recalled. The durable CB reservation can suppress a notice if the owner
crashes before launch. The watcher exit status only proves helper handoff.
SMS restart behavior relies on Inbox's existing exclusion of stored history.

## Offline verification

Use a private TMPDIR under the build tree. Run
`cargo test --locked --offline -j1 -- --nocapture` with the sibling crates
and current Python sources present. The end-to-end tests use synthetic
Inbox2 rows and private receipts, an in-memory MMS confirmation and the
real watcher with a tiny host ELF compiled by cc. Its three streams point
to /dev/null. A private marker counts invocations without content. ARM64
QEMU executes the Rust owner and launches the same host test program.
The x86-64 run also compares the seven-event sequence against extracted
Python methods with in-memory clocks, mock emit and Popen. No modem,
network, bus, production notifier or graphical client is used.
