# A22x IMS group driver

This library connects the active and held call engine to the single-reader IMS dispatcher through a22x-ims-adapters. It has no reader, system bus, device, timer loop or network access.

## Transfer

1. Keep one dispatcher owner per SIM slot and generation. Check the current voice dialog and its pending handoff serial before moving the payload. Pass the owned multi::Handoff from the originating incoming or outgoing driver.
2. Build Config from the active registration path and the last issued leg serial. Driver::new returns a clean error before any packet or media action on refusal. Confirm a successful handoff once on the originating driver, then retain only the group for this dialog. Media is already active.
3. Deliver complete SIP frames, voice controls and CLOCK_BOOTTIME ticks to Driver::step. Dispatch Output::Line through the worker's multi report path and Output::Idle through its idle handler. The adapter intercepts those callbacks so the worker receives each only once.
4. Save Driver::serial before dropping a completed group. A dialog serial identifies the entire group. The leg serial increases on every new leg and survives dialog replacement. A plan serial is allocated independently by the shared executor.

A stale binding, dialog or timestamp returns an error before dispatch. A failure after dispatch appears in the ordered output with the dialog serial. Never replay a failed step. SIP retransmissions still belong to the transaction engine. Callback parameters, SIP frames and private reports must stay off logs.

## Strict media adapter

The dispatcher can supply its existing multi::Control. For an owner with immediate final plan receipts, PlanControl implements that interface. Keep one adapter for the group lifetime. Driver::new_planned checks ownership before admitting the first transfer and rejects a second claim. Driver::step_planned also exposes failures of the final call-list cleanup, whose generic callback cannot return a result.

Port owns the shared plan serial allocator and the transport. Port::submit consumes a plan and returns the final result synchronously. The adapter never waits, polls or runs a second reader. An asynchronous queue submission is insufficient to confirm ownership. If a final result is unavailable, submit must report uncertainty. The adapter stops issuing plans after an unknown result. The owner handles reconciliation independently.

A channel switch requires a confirmed strict stop before strict prepare, strict media start and a call-list update. Each receipt must match the binding, dialog, serial, step and expected command. Only the call-list plan accepts a queued acknowledgement. A known partial-start refusal permits one cleanup. An unknown packet submission prevents another signaling submission, while independent teardown of the owned media remains possible.

## Queued owner

`Queued` serves an owner whose plans and packets finish later. It hands out one plan at a time, keeps commands while a plan is out and asks the owner to keep packets while `blocked`. The next call starts only after the confirmed stop of the previous one, and `multi done` leaves only after the last receipt. `Input::Dial` runs a second outgoing call with the ordinary outgoing driver. A cancelled one stays `detached` for the late answer of the network and does not occupy the line.

## Offline verification

Build from packaging/a22x with the sibling crates, including ims-worker/adapters. Run cargo test --offline --locked -j1 -- --nocapture --test-threads=1 in this directory. The differential tests use both synthetic Python oracles from ims-multi and compare callback and returned-output order separately. The integration tests exercise real Rust incoming and outgoing handoffs plus synthetic CP verdicts. The package excludes the tests. No physical behavior or deployed service is inferred.
