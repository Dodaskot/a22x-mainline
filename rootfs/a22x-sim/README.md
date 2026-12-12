# Passive SIM status for Samsung Galaxy A22 5G

This reader observes the existing A22x driver. It opens five named diagnostic files read-only, issues no commands to the modem, and never opens a SIM device. Build and driver integration are outside this component.

## Offline check

Use Python 3.11 or newer on Linux. Run the tests from a writable copy.

```sh
python3 -IB test_reader.py
```

All inputs to the tests are artificial labels in a temporary directory. They cover the two SIM labels, timing, malformed input, cache integrity, output and service error handling. No modem is needed.

## Packaging and rollback

The portable version has passed the offline tests only. A complete modem installation requires a compatible runtime driver and its board-specific inputs. This component can report status once that driver is running.

1. On a test system check the existing unit with `systemctl cat a22x-sim.service`. Record its fragment path, drop-ins and enabled and active states. Keep an exact offline backup of any existing script and unit, including file metadata. Verify the backup hashes and rehearse restoring both files on a disposable filesystem.
2. In a separate image tree, place `a22x-sim` at `/usr/local/bin/a22x-sim` and `a22x-sim.service` at `/etc/systemd/system/a22x-sim.service`. The service invokes Python explicitly. Package the files as a pair. The runtime directory belongs to systemd and should be empty at boot.
3. After booting the test image, check `systemctl status a22x-sim.service`. If this is a new installation, start the unit with `systemctl start a22x-sim.service` before testing. Keep a single collector running. Use `python3 -IB /usr/local/bin/a22x-sim --json` to check the source, lifecycle and labels. Compare both slots with known card states. Test a suspend and resume and check that a stale cached observation is rejected. Enable the service for subsequent boots only after those checks pass.
4. To roll back, stop the test unit, restore both original files and any overridden unit configuration from the verified backup, then reload systemd with `systemctl daemon-reload`. For a first installation disable the test unit and remove just the two packaged files. Restore the original enabled and active states and verify the file hashes and reported status. Keep any unrelated data and historical observations intact.

## Interface

The command supports text and `--json`. A separate systemd service runs the same script with `--collect`. It must be the sole writer to its runtime directory. The supplied unit expects Python in /usr/bin and the reader installed at /usr/local/bin/a22x-sim. Its only output file is /run/a22x-sim/current.json. A system with an existing reader must replace the reader and its unit together and keep its rollback copy separately.

The JSON object contains `live` and `source`. Hardware access can be unavailable to a desktop session. In that case the reader may accept a current observation from the service.

| Field | Meaning |
| --- | --- |
| `source` | `debugfs`, `collector` or `UNAVAILABLE` |
| `live.state` | Driver lifecycle or availability |
| `live.presence`, `live.status` | Labels from the first line of the two slot endpoints |
| `live.sim2.presence`, `live.sim2.status` | Labels from the second line |
| `live.atr`, `live.uicc` | Diagnostics reported for SIM1 only |

The labels describe what the driver reported. `READ` is an identifier observation flag. This tool cannot establish which physical card was present, whether the same card is still present or which connector maps to a logical slot. The five endpoints may change between successive reads. There is no cross-file atomic snapshot. `NO_REPORT` remains distinct from `CARD_NOT_PRESENT`. If runtime has ended or its lifecycle is unknown, the labels cannot establish current service. The four legacy evidence fields always return JSON null.

The collector samples at 100 ms while the driver is active and 250 ms when absent or unavailable. A changed label, a replaced instance, or a missing or externally changed output file triggers publication on the next sample. Steady state requests a refresh after 900 ms. Actual intervals include file I/O and scheduling delay. Redundant parsing is skipped only after a fresh read of identical label bytes.

The cache uses schema 2. A fallback must match the current boot, have an age from zero through 2.5 seconds on the suspend-aware clock, and pass strict file and label checks. The command omits the boot and instance identifiers from the exported view. Older files fail this check. There are no persistent records, local enrollment data or imported verification claims. The reader does not migrate or delete data left by other versions.
