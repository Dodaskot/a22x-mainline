# A22x messaging helpers

This directory contains the Python helpers used by the A22x modem controller. It ships no message archive, subscriber information, carrier settings or connection profile.

| File | Purpose |
|---|---|
| `a22x_sms.py` | Encode SMS units, decode stored envelopes and identify parts by reference, protocol, data coding scheme and application ports. The library has no inbox command. |
| `a22x_mms.py` | Select an explicit home-network MMS profile, recognise binary WAP Push parts and publish a fresh dedicated bearer supplied by a trusted owner. |
| `a22x-notify.py` | Route a modem or cell broadcast alert to the active local graphical session through logind and the desktop notification service. |

## Offline tests

Use Linux with Python 3.11 or newer. Run the following in a clean copy.

```sh
python3 -IB test_messaging.py
python3 -IB test_notify.py
```

The tests use only the standard library. The notification test substitutes in-memory objects for logind, the desktop, the process launcher and runtime metadata. The messaging test generates short synthetic units and profile fields in memory. It never sends a message or opens a bearer. The binary examples check the WSP dispatch header. A complete MMS body still needs a decoder.

## Assemble an inactive image

Use a matched controller that imports both modules from its own directory, reads `part_format` when assembling text and invokes the notification helper with Python in isolated mode. The controller must keep its SIM generation and bearer owner separate from application input. At runtime the notification helper requires PyGObject, Gio, GLib, logind and a local graphical session. A service running without an eligible session cannot deliver a desktop alert.

Set `NEXT` to a **new** helper directory under a private, inactive build tree. Keep the previous complete image unchanged. The following commands run from this directory and stop if the destination already exists.

```sh
(
  set -eu
  test -n "$NEXT"
  mkdir -- "$NEXT"
  cp -- a22x_sms.py a22x_mms.py a22x-notify.py "$NEXT/"
  for item in a22x_sms.py a22x_mms.py a22x-notify.py
  do
    cmp -- "$item" "$NEXT/$item"
  done
)
```

Place the matching controller beside these files when assembling the image. Include all three helpers and the controller in the same package manifest. Keep test files and generated local data outside the runtime directory. The controller, system service, policy, other radio components and image activation are supplied by the containing project. This component does not install a service.

Before switching images, preserve and verify the previous complete package. Test the new package in an inactive image first. To roll back, select the previous complete image and check each file against its original manifest. Discard only the unused staging directory. Never combine a controller requiring `part_format` with an older decoder. Preserve user message stores and local settings throughout.

## What still needs integration

A matching APN record alone does not establish an MMS session. The controller must receive a specific MMS request, check the current SIM and obtain an independently confirmed dedicated data connection. The bearer owner has to bind that connection to the same SIM, supply fresh addresses, DNS and isolated routing, revoke it on changes and confirm release. Never reopen the primary internet or voice session for this purpose.

The bridge exposes the verified bearer and binary notifications to a compatible client. It cannot establish the data connection or transfer an attachment itself. The common mmsd-tng plugin looks for a connected bearer by APN. The supplied helpers do not wire a Chatty send action to a radio backend. End-to-end send and receive, operation after sleep and service availability on the selected subscription require separate device tests. Treat the second slot as unsupported for messaging until message storage carries a verified slot and generation.
