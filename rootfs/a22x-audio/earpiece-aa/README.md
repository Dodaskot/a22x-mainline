# Optional AA earpiece worker

This directory reproduces a single call worker for an already provisioned Samsung Galaxy A22 5G SM-A226B (A22x), the reviewed #166 kernel and the native JDI HX83112F panel. The AA archive builder checks the controller sources in commit `8b28bd2c5f0eb90b2b44b31456fe24291d89931a`. Its source checks do not detect or authorize a target.

The [optional Phosh rev4 source and rollback procedure](phosh-debian/README.md) records the Debian arm64 D13 configuration tested with these same worker bytes, without D12 or D14. The shell change is separate from the worker archive. The AA controller and other distributions need their own integration checks.

Use this variant only when **Bluetooth call routing (D16) is absent and no client requests it**. The AA controller still exposes its Bluetooth request method. This worker implements earpiece, speaker and wired audio. It cannot acknowledge an HFP route. The standard audio worker, 25-file archive and 28-file inbox archive remain unchanged. Installing either standard archive over this selection would replace the worker.

## Build and verify offline

Run from the root of the reviewed source archive. Choose a new output file in a separate directory. Python 3 and the standard library are sufficient for packaging.

```sh
python3 -IB rootfs/a22x-audio/earpiece-aa/pack.py build ../earpiece-aa.tar
python3 -IB rootfs/a22x-audio/earpiece-aa/pack.py verify ../earpiece-aa.tar
python3 -IB rootfs/a22x-audio/earpiece-aa/test_pack.py
```

The builder checks the six input digests in `pack.py` and uses the existing controller's USTAR writer and validator. It reads no subscriber profiles or installed files. Verification compares the entire archive with a fresh build. The fixed output contains exactly one regular member.

| Item | Expected value |
| --- | --- |
| Relative path | `usr/local/lib/a22x-modem/a22x-voice` |
| Owner, group, mode | `0 0 0755` |
| Worker SHA-256 | `fcfb8d2b1f13c72b0560ec9b99e29cb1c6e2c9042748f7d09a32a4961f678492` |
| Archive SHA-256 | `f326ec22227b6c2716502113ca524a0cfbc8ec04409e5cbd7f5ca0f2151b89aa` |

## Integration limits

This is an offline source option. It includes no installer, modem image, service, resolver, credentials or per-device state. The archive has no model detection capability. An integrator must establish the exact board, kernel, panel, controller, audio configuration and absence of another voice owner independently. Keep the existing executable metadata, compare the installed predecessor against its own approved manifest and preserve an independent rollback copy. Restore only that predecessor on rollback. Keep the choice fixed throughout any controller update transaction and regenerate its admission evidence after changing the worker.

At runtime the existing controller launches one worker per call. The worker starts its own short-lived signal and panel helpers. It needs the existing A22x audio path, Python 3 with PyGObject, Gio and GLib, the system bus, iio-sensor-proxy with proximity support, the native backlight and a single connected DSI display. It claims the sensor on its own connection and releases that claim. An active earpiece call, a clear jack and confirmed proximity are required to blank the panel. Keep speaker, wired audio, screen locking and hardware-key behaviour in the regression checks. Verify the panel both near and far, hangup and a subsequent call on the target. An offline build cannot establish physical behaviour.
