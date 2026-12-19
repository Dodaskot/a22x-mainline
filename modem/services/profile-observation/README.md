# Public profile observation

This independent, dependency-free library projects all five diagnostic fields
of a bounded synthetic state record. A successful parse can report an unhealthy
source. It grants no permission to submit a request.

Use one Records instance per verified source. The callback must bind that source
for the lifetime of the instance and enforce metadata, identity, bounded read
and EOF checks. The library only checks the public node and limit pair,
record syntax, owner thread and read lifecycle. The caller owns the buffers.
A read failure, nested attempt, thread change or interrupted callback closes
the instance permanently. Call close to retire the instance explicitly.
No directory or file is opened here. This crate is separate from the existing
filesystem and HOME adapters and has no deployment entry point.

The offline oracle compiles selected definitions from the sibling Python source
after verifying its hash. All OS functions in the reference resolve to an
in-memory fixture. Host reproduction from this directory uses a private target.

    export CARGO_TARGET_DIR="$(mktemp -d)"
    cargo test --offline --locked --lib -j1
    cargo build --offline --locked --lib --example profile_observation -j1
    python3 -B -I tests/differential.py "$CARGO_TARGET_DIR/debug/examples/profile_observation"

The script also accepts a QEMU runner followed by an ARM64 example executable.
It verifies the complete five-field tuple, exact borrowed bytes or rejection,
source call count, closed state and a second read. Only synthetic case hashes,
outcome projections and synthetic counters appear in the JSONL results.
