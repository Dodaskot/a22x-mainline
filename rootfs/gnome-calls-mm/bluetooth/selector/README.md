# Call list status for the A22x GNOME Calls pair

Patch 0009 updates the status text in the call selector when the underlying call changes state. The swapped property notification passes a property descriptor and the call object. The selector now reads the state from that object. The previous callback interpreted the descriptor as a state and displayed “Unknown”.

The app still selects a page when a user taps a row. The Hold button requests a line switch when one call is active and the other is held. An incoming waiting call is accepted or declined on its own page. This patch changes neither the D-Bus API nor the access policy. It requires the [D16 pair](../README.md) for Debian 13 arm64 GNOME Calls 48.2-1.

| File | SHA-256 |
| --- | --- |
| D16 application | `8a7f2998e9eb1b04bf87387d4b12166eea97463584438f26945c6a1b9da6b54b` |
| Selector application | `5733554de171d6332cd89796bf4c953086c3bd0d625080ce7d99649c8528c65c` |
| Shared MM provider | `49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0` |

## Build and test

Start in `rootfs/gnome-calls-mm` as an ordinary user in the matching Debian cross-build environment. Use the authenticated source and binary reference listed in the [provider guide](../../README.md). Use a new work tree. The selector builder updates its disposable source and object directory. It preserves the D16 output and writes to a new directory.

```sh
(cd bluetooth && sha256sum --check SHA256SUMS)
(cd bluetooth/selector && sha256sum --check SHA256SUMS)
sh bluetooth/build-bt.sh . gnome-calls_48.2-1.dsc calls-work d16-output
dpkg-deb --extract gnome-calls_48.2-1_arm64.deb calls-reference
python3 -IB bluetooth/check_symbols.py --reference calls-reference --build d16-output
python3 -IB bluetooth/test_ui_pair.py --reference calls-reference --build d16-output
python3 -IB bluetooth/selector/build-model.py calls-work/source model-d16
sh bluetooth/selector/build-selector.sh calls-work d16-output selector-output
(cd selector-output && sha256sum --check SHA256SUMS)
python3 -IB bluetooth/selector/build-model.py calls-work/source model-selector
python3 -IB bluetooth/selector/test_selector_pair.py --reference calls-reference --build selector-output
```

The pair tests compare architecture, dependencies and exported dynamic symbols against the Debian package. They use actual ELF copies, temporary files and an in-memory GUI owner. They exercise restoration to the D16 helper and its earlier journals.

The optional ARM64 GTK models use upstream dummy calls and the actual selector widgets. Run them on a private test display with an isolated home, no session or system bus, no device access, accessibility disabled and an in-memory settings backend. Use the matching loader under QEMU when cross-testing. Run `model-d16 d16` to reproduce the incorrect labels, then `model-selector selector` for the corrected states. Test code supplies a synthetic timer and audio callbacks. The models do not test network calls, real audio or the running phone session.

## Controlled transition

Live phone qualification is pending. Review the build and rollback on a disposable target first. The only accepted starting point is an installed D16 pair with an intact installation journal, unchanged backups and the same desktop owner. Follow the [D16 deployment prerequisites](../README.md). Keep both multi-call settings off and wait for an idle service and inactive USSD session. Keep the parent helpers and the `selector/` subdirectory together in a trusted root-owned staging tree.

For an authorized upgrade, run from that staging tree as root. The helper validates both target hashes, saves both originals with the suffix `.before-selector` and replaces only the application. The D16 provider stays on the same inode. The helper keeps a separate `libmm.so.calls-selector-pair.json` journal and verifies the restarted user service.

```sh
/usr/bin/python3 -IB bluetooth/selector/selector_pair.py preflight
/usr/bin/python3 -IB bluetooth/selector/selector_pair.py install --folder selector-output
/usr/bin/python3 -IB bluetooth/selector/selector_pair.py preflight
```

Return to D16 before any earlier rollback or package upgrade. Keep the installation records, backups and original helper files in place. The selector preflight must return `baseline` and the D16 preflight must return `installed` after restoration.

```sh
/usr/bin/python3 -IB bluetooth/selector/selector_pair.py rollback
/usr/bin/python3 -IB bluetooth/selector/selector_pair.py preflight
/usr/bin/python3 -IB bluetooth/ui_pair.py preflight
```

A pending selector journal permits rollback only. First restore the original idle conditions and verify ownership. If any earlier journal or backup has changed, stop and investigate. Do not mix the files or substitute new hashes.
