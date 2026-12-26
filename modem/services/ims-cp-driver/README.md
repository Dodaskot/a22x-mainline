# a22x-ims-cp-driver

A single `Driver` owns the control queue for one immutable `Binding`. It
consumes the `cp::Plan` values provided by `a22x-ims-adapters`. All work
happens synchronously on the caller's thread, without I/O or waiting.

## Owner contract

- Allocate nonzero, strictly increasing serials per driver. Admission consumes
  the serial even if its plan is later cancelled. One plan can be active and
  32 can wait. A rejected admission returns an error immediately.
- Pass monotonically increasing or equal boottime nanoseconds to `enqueue`
  and `step`. Supply the current wall-clock milliseconds separately to
  `step`. The driver refreshes the timestamp at dispatch after the preceding
  network acknowledgement.
- Pump `step(..., None)` at `deadline_ns()`. A queued plan is ready immediately.
  Each `Output::Submit` transfers one intent to the owner. Never duplicate a
  submission. Preserve its binding, serial and step and keep its payload out
  of logs.
- Within five seconds return the matching `cp::Event::Sent` with the sequence
  watermark captured immediately before enqueueing, or `SendFailed` for a
  known failure, or `SendUnknown` when delivery is ambiguous. A Sent starts
  the plan's verdict timer or queue-only delay. Supply response lines as
  `Record` events. The CP state checks the lane, sequence, operation and type.
  A stale event cannot complete a later operation or extend its deadline.
- Inspect every `Complete` report. The driver preserves actual queue,
  acceptance, refusal and known transport results, including the distinction
  between mandatory and permissive steps. For a registration confirmation,
  pass that report and the matching plan serial to the adapters'
  `confirmation` function. The next plan starts on a subsequent pump.
- An unknown send or an elapsed send or verdict deadline yields
  `Failed { uncertain: true, .. }` and pauses the queue. The deadline is
  exclusive. A late reply cannot resolve the operation, except a late
  `SendFailed`: it proves that nothing was written, so the plan fails as a
  whole with `Failed { error: Timeout, uncertain: false }` and the queue goes
  on (a resumed system or a held loop answers after the deadline). Only `reconcile` for
  the exact binding and serial, with a known outcome, clears the pause.
  It never restarts the partially issued plan or invents a CP receipt.
  Previously queued plans remain pending. Call `interrupt` to cancel them
  if their prerequisites are no longer valid.
- `interrupt` drops unsent data. Drain one explicit failure per cancelled
  serial on the next `step(..., None)`. An outstanding send or verdict stays
  uncertain. A queue-only delay after a known Sent requires no reconciliation.
  Replace the driver when the card generation changes.

## Offline verification

Run `cargo test --offline --locked -j1` from the integrated tree. Rust tests
compare queued operations to direct CP state transitions on both architectures.
On x86-64, Python 3 also provides a synthetic reference via the sibling
`ims-call-out/tests/reference.py`. Known outcomes match complete traces.
For timeout cases the test compares the exact prefix up to the unresolved
operation and requires dispatch to stop. ARM64 under the configured QEMU
runner uses `cargo test --offline --locked --lib --tests -j1`. No test inputs
or Python runtime are included in the library.
