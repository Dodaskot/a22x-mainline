# Automatic profile scheduling

This library coordinates the automatic part of Modemd.apn_sync and
initial_check for SIM1. The secondary module gates the existing SIM2
profile service at AutomaticCard.initial and AutomaticSecond.advance.
Each SIM has independent state. There is no I/O, bus connection, command
encoder, process launch, time source or subscriber identifier in this crate.

## Primary MM owner

Keep one Service for the lifetime of the owner, including across card changes.
Call bind with the primary Binding, run_ns and card_event from the same
validated mm-sim-state view. Pass the corresponding READY state, received
flag and Home to observe. The SIM owner obtains Home through profile-home.
A roaming registration or another SIM cannot supply a missing Home.

1. Process Update.cancel before Update.ticket. Build asks for current public
   profile-service Inputs and Control::parse of a bounded APN_CTL summary.
   For an unavailable control read pass None. Supply Legacy::parse of the
   current driver state when available. All Idle fields must be independently
   attested. Both parsers reject duplicate keys and reads over 8 KiB. Check
   EOF in the adapter. Keep raw records and APN names out of diagnostics.
2. Report Completion::Build with the original Ticket. Set and Submit are
   requests for authorization. Re-read the same card, policy and control
   summary, then call authorize immediately before dispatch. A rejected
   recheck consumes that permit attempt. Successful authorization borrows
   the exact APN and reopen bit or the 320-byte initial profile only for
   this handoff. The external owner retains its durable operation receipt.
3. Return Completion::Set or Completion::Submitted once. Confirmed means
   complete delivery. Rejected requires proof of non-delivery. Unknown or
   lost completion after authorization blocks further work across rebinds.
   Use reconcile only with independent conclusive evidence for that Ticket.
   The owner retains any unresolved barrier across process restart.
4. Call interrupt before retiring a binding. Observe on policy or state
   change, including the regular MM poll. deadline_ns is a BOOTTIME wakeup
   for the same-line 60-second retry or the 16-second boot guard. Both
   intervals use elapsed MONOTONIC time. A different line or reopen bit
   can be considered immediately.

Only a confirmed automatic CID1 change can arm the one-shot initial step.
The exact revision, type, clean control state, Home, idle conditions and
legacy registration must still agree. LTE registration ends the candidate.
A missing, invalid or ambiguous selection, a local override or a profile
requiring credentials cannot authorize automatic delivery. Manual settings
belong to their external owner. Strict control parsing and the uncertainty
barrier deliberately hold ambiguous inputs that a legacy poll might retry.

## Secondary MM owner

Keep one secondary::AutomaticSecond alongside profile-service. Pass the
already checked public Snapshot to advance. The existing SIM owner supplies
the bus, flight, port, generation, crosscheck and line evidence. A deferred
producer read may call deferred once for a passive 24 ms resample. Hard
failures, owner loss and flight edges require interrupt. Preserve the high
water mark and attempt fence across detaches.

Apply Plan in order. Retire a detached line and its profile binding. Forward
interrupt_registration to the bound service on a clock discontinuity.
Install a new line only on create, honour its closed fence and preserve an
existing unlock callback only for preserve_unlock. Wait issues no poll.
Passive runs the local observation only. Settings routes to the existing
settings owner. After polling, call finish synchronously with the resulting
Line and current evidence. Only After.track enters profile-service.observe
under the secondary binding. A profile still needs its own fresh guards.

Initial::dormant takes pre-confirmation domain replies and the resulting
mode from one line. An assessment request merely passes that observation
to the radio owner for separate validation. Radio commands, flight follow,
claims, PIN handling, signal and call receivers remain external. This
library cannot route a data session or substitute the primary profile.

## Offline verification

Run bash tests/check.sh here with the sibling crates, the original Python
sources and an isolated writable TMPDIR. Set CARGO_BUILD_TARGET to
aarch64-unknown-linux-gnu and PKG_CONFIG_SYSROOT_DIR to the local cross
sysroot for the QEMU run. The test extracts original Python method bodies
and provides synthetic in-memory ports. It compares two-step primary
decisions and full profile bytes, negative-domain eligibility and the
secondary polling schedule. Tests and oracles are excluded from packaging.

## Sharing the MM owner

Keep one `owner::PrimaryState`, one `owner::SecondaryState` and both
profile services on the MM owner thread. Reuse the same services across
withdrawals. An unresolved delivery continues to block operations.

1. Project a confirmed primary view into `owner::Primary`. Carry the
   binding, run, primary event, status, exposure and unlock state together.
   Supply `packet_registered` from the identity controller's packet state.
   Record `Lookup` from the controller's actual Inspect, Begin and Drain
   progression and its confirmed identity result. Preserve `Uncertain`
   until independent reconciliation. Never supply a serving PLMN as home.
2. Call `PrimaryState::sim_identity`. Process any retirement and cancellation
   before new work. Apply the ordered local intents from `changes()` once,
   merging overlapping withdrawal flags with those from mm-sim-state.
   Query intents ask the existing identity controller to advance. A pending
   USSD permits Drain only. The controller owns timing, reservations and
   the one-attempt rule. Supply its next view before re-evaluating the
   profile. Use `Primary::snapshot` for fresh validation at completion and
   authorization. Call `PrimaryState::interrupt` for explicit owner loss.
3. For SIM2, combine the shared primary idle gates with `Activity::idle`.
   Use `PrimaryState::project` before polling, after polling and at each
   recheck or completion. It intersects independently supplied evidence
   with the primary profile and reader state. Missing primary evidence
   keeps the secondary reader closed. Read the actual allowed modes from
   the owner. The current radio technology cannot establish that policy.
4. Use `SecondaryState::advance` with the current binding and a synchronous
   poll callback. The callback receives the chosen poll and line. Supply
   the actual line and a fresh snapshot, or None on failure. The returned
   profile update already includes the observation. Process a detach
   before discarding the external line. For a deferred producer snapshot,
   use `deferred` and `deadline_ns` for one passive recheck after 24 ms.
   Include the independent service and identity deadlines in the event loop.

The common owner still performs property publication, cancellations and
all external operations. This crate neither starts a transport nor grants
an operation. Its synthetic comparison uses `tests/owner_trace.py` with
the pinned source in a directory as `modemd.py` and the matching
`owner_trace` example. The example is excluded from distribution.
