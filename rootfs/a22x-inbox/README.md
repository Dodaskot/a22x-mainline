# A22x incoming SMS collector

This development package supplies one primary-SIM inbox writer for an A22x Linux image. The desktop modem service reads complete files, decodes messages and combines fragments. This package handles the transfer from the incoming queue to those files. It contains no messages, recipient settings or device binaries.

**Only one writer may own the incoming queue.** An existing image may already run a compatible collector under a different service name, through a transient job, a wrapper or another startup path. Account for all readers that can confirm rows before selecting this package. Keep an existing compatible owner. An unknown inventory or an existing owner rules out adding another writer.

## Check on a host

Use Linux with Python 3.11 or later. These tests run from a standalone copy of this directory and need only the standard library. They use generated envelopes, temporary directories and a local pipe. They do not run the service, open a real queue or simulate successful delivery.

```sh
python3 -IB test_inbox.py
python3 -IB test_stage.py
```

The first test covers persistence failures, duplicate delivery, archive moves, ownership, loss of a queue handle and operation with and without event support. The second covers a clean overlay, a differently named existing service, partial writes, aliases and rollback after file changes.

## Prepare a separate inactive overlay

Set `WORK` to an existing private working directory outside the checkout. The output must be a new directory. The owner count is a declaration from the image inventory. The staging tool cannot inspect a running device or discover an external service. Use zero only when the inventory confirms that no queue writer is present.

```sh
python3 -IB stage.py install "$WORK/inbox-overlay" --inactive --owner-count 0
python3 -IB stage.py verify "$WORK/inbox-overlay"
```

An omitted, repeated or nonzero count is refused. The tool rejects an existing destination, including an empty directory. It does not merge into a root filesystem, start a process on a device, enable a unit or add a second service. The overlay contains exactly three files.

| File | Path relative to the image root |
| --- | --- |
| sms_store.py | usr/local/lib/a22x-modem/sms_store.py |
| sms_events.py | usr/local/lib/a22x-modem/sms_events.py |
| a22x-sms-store.service | etc/systemd/system/a22x-sms-store.service |

The unit starts sms_events.py with the system Python interpreter in isolated mode. The sibling sms_store.py supplies the common lock and storage implementation. Keep the two scripts together. Do not start sms_store.py separately.

## Runtime contract

* The existing driver must expose the primary queue at `/sys/kernel/debug/a22x_sms/inbox`. The process needs a read/write handle. A snapshot holds at most 16 lines. Each line contains a canonical decimal unsigned 32-bit token, a space, a hex frame and LF. The sixth byte gives the length after the six-byte envelope. The input has no SIM or boot generation tag. Do not direct multiple SIMs here.
* With the optional `inbox_events_v1` endpoint beside the queue, the reader consumes an initial marker before scanning. A new marker can cover several arrivals. An empty queue has a two-second watchdog. A nonempty or failed scan schedules another check within 500 ms. A silently lost marker may delay discovery until the watchdog. Scheduling and storage latency still apply.
* Without the optional endpoint, the reader immediately checks the queue and continues at 500 ms intervals. It checks for newly available event support every 30 seconds. Temporary errors trigger recovery. If another reader owns the event endpoint, queue access stays blocked until a fresh handshake succeeds.
* The process takes a nonblocking exclusive lock on the private spool directory. That lock covers cooperating implementations only. Preserve the existing single-owner policy for earlier scripts that ignore the lock.
* A temporary file must sync before rename. Both new and existing records must pass file and directory sync and read-back before confirmation through the original queue descriptor. A matching archived retry stays archived. The driver must retain unconfirmed rows and hide a row after a completed confirmation. Kernel integration, actual delivery and power use require separate hardware qualification.

## Rollback and private state

To discard the clean, inactive overlay before integration, run the following command.

```sh
python3 -IB stage.py rollback "$WORK/inbox-overlay" --inactive
```

Rollback verifies the entire directory layout, file types and hashes before removing the three files and empty directories. Missing or extra files, changed contents, hard links and symbolic links block removal. This operation only applies to the dedicated overlay. Keep it offline and free of concurrent writers. If an abrupt interruption leaves an incomplete overlay, keep it out of the image and build a fresh one in a new directory. An image integration must retain its prior files, activation state and queue ownership for its own rollback.

Keep the private spool under `/var/lib/a22x-sms` on persistent storage supporting directory locks, rename and fsync. Exclude the inbox, archive, status, temporary files, queue snapshots, message hashes, logs, contacts and local settings from source bundles and reports.
