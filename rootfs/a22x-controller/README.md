# A22x Linux modem controller

This is a development package for the SM-A226B on a matched ARM64 Linux image. It contains the controller, launcher, two interface helpers, three service definitions and an offline archive builder. The builder combines these files with the [SIM reader](../a22x-sim/), [voice and headset tools](../a22x-audio/), [messaging helpers](../a22x-messaging/) and a local [IMS build](../a22x-ims/) with a [data index](../a22x-data/). It never installs services or runs the modem.

**Keep the output private.** It contains the generated local network profile. Keep the APK, data catalogues, image, subscription settings, logs, module builds and device resources outside the repository. The archive has 21 program and data files plus four service definitions. A fresh handset still needs the kernel, a qualified local module set, a compatible desktop and the local resources described below.

## Check and build on a host

Use Python 3.11 or later and run these commands from this directory. The supplied tests use temporary files, in-memory parser inputs and a synthetic executable header. They require no privileges, system bus, network or hardware.

```sh
python3 -IB check_offline.py
python3 -IB test_bundle.py
python3 -IB test_status.py
python3 -IB test_call_owner.py
python3 -IB test_bluetooth_release.py
python3 -IB test_voice_restart.py
python3 -IB test_sim_history.py
python3 -IB test_ussd_card.py
python3 -IB test_broadcast_title.py
python3 -IB test_bundle_inbox.py
/bin/sh -n firewall.sh
/bin/sh -n ims-up.sh
```

Choose a private working directory outside the checkout. Follow the [data build instructions](../a22x-data/README.md) to create the combined IMS directory there. Use the [audio build instructions](../a22x-audio/README.md) to build the bridge with the target sysroot. Review both builds in a clean checkout. Set `IMS_SHA` to the verified SHA-256 of the combined directory's **SHA256SUMS file** and `BRIDGE_SHA` to the verified SHA-256 of the resulting ARM64 executable. The hashes identify the reviewed inputs. They cannot establish where those inputs came from.

```sh
python3 -IB bundle.py --ims "$WORK/combined" --ims-sha256 "$IMS_SHA" \
  --bridge ../a22x-audio/hfp/build/arm64/a22x-hfp-bridge --bridge-sha256 "$BRIDGE_SHA" \
  "$WORK/a22x-userspace.tar"
tar -tvf "$WORK/a22x-userspace.tar"
sha256sum "$WORK/a22x-userspace.tar"
```

The builder compares the seven IMS modules with this checkout, validates the voice profile and data index, and checks the bridge digest, machine, file type and interpreter. It reads back every archive member and refuses to replace an existing output. Run it twice in different private directories and compare the resulting hashes. A bridge check cannot substitute for an audio test on the target.

For a new image with no existing SMS collector, the [optional inbox build](INBOX.md) adds the collector and its service. Keep the 25-file archive when a compatible collector already owns the queue. Check owner count and rollback before changing the image.

## Image requirements

| Component | What the image must supply |
| --- | --- |
| Platform | A single matched kernel and modem owner, initial SRAM handling, platform driver, debugfs interface and boot mode. This launcher checks the exact build of kernel 166. A different kernel requires its own compatible module set and launcher qualification. |
| Local resources | Under `/usr/local/lib/a22x-modem/` supply the matching private `power-restore.ko`, `a22x_ccci_memory_prep.ko`, `cold-initializer.ko`, `a22x_ccci_first_hs1.ko`, `runtime.ko`, `runtime.params` and `c19_pair.so`. Check any recovery module against the same kernel. Preserve device-specific calibration and persistent data. Never copy them from another phone. |
| Services | systemd, a single system-bus owner of `org.freedesktop.ModemManager1`, a reviewed local bus policy for the approved desktop client and one session activation provider for `org.mobian_project.CallAudio`. A conflicting service or a missing policy blocks installation. |
| Userspace | Python with PyGObject, GLib and Gio, the dependencies listed by the linked components, compatible system tools for module loading, a working resolver, iproute2, sysctl, POSIX shell and iptables with IPv6 and connection tracking. Reserve the A22X chains for this image. Review existing firewall and tethering rules. |
| Desktop | A compatible Calls application and matching ModemManager provider, audio routing, notifications, a single SMS collector producing the expected inbox, Chatty and the existing user session. Multi-call features require a [qualified Calls pair](../gnome-calls-mm/bluetooth/). The controller checks the precise Debian provider path and digest. Verify both binaries on every other distribution. |
| Local state | Preserve `/var/lib/a22x-modem/`, including launch counters, recovery state and registration marker, and `/var/lib/a22x-sms/`, including inbox and read messages. Review the existing `/etc/a22x/` configuration and its owner. No service counters, personal settings or bus policy ship in this tar. |

## Installation and rollback on an inactive image

1. Save a complete independent backup of the target image and boot pairing. Record the owner, mode, digest and prior existence of every destination, service enablement and the local policy and configuration. Verify a restore to a separate copy before changing the candidate. Keep a working recovery path. Never unpack the archive over an active phone.
2. Check that the inactive image matches the requirements above and the application has no older `volte` subdirectory under `a22x-modem` shadowing the sibling directory. Check for alternative activation files or drop-ins, symbolic links, shared destinations and conflicting service owners. Stop on any mismatch. Use a clean staging directory and the image's package builder to import only the listed regular files. Retain the archive paths and modes. The voice worker and HFP bridge are executable, and the other programs are run through their interpreters. Parent directories belong to the image.
3. Review the three system units under `etc/systemd/system` and the session activation file under `usr/share/dbus-1/services`. Use the matched image's existing service integration to enable the verified units. Check the systemd dependencies, runtime libraries and bus policy against the inactive image. Confirm the full installed inventory byte for byte before booting. The launcher can start hardware and request recovery reboots.
4. Boot only a verified pair under one operator. Check the SIM and serving network, IPv4 and IPv6, the registration grant and renewal, incoming and outgoing speech, incoming calls and messages from suspend, two-way SMS and 2G fallback. Use only your own test lines. Qualify changes to the kernel modules separately, including the no-call command test. Recheck the established handset features before treating this as a daily phone.
5. On a mismatch, keep sanitized failure evidence and return to the verified image and matching boot pair. Restore all original files and service states, remove newly introduced files only when their digests match the recorded candidate, and verify the restored inventory. Preserve current subscriber data, message history and recovery counters. Never clear a registration marker merely to allow a restart.

## Configuration boundaries

* The SIM home network selects data settings. Inspect any manual APN override before a SIM change. The optional `A22X_OPERATOR` label is for display only. DNS64 resolvers, when applicable, belong to the local image. IMS proxy addresses come from the network and the IMS alias.
* The existing `/etc/a22x/volte` switch controls IMS use. Keep one IMS process. Confirm a fresh registration and a valid response to withdrawal independently of the local marker.
* The controls `A22X_CS_MULTI=1` and `A22X_IMS_MULTI=1` require matched desktop support. `A22X_EVENT_RX=v1` and `A22X_SIM2_READONLY=v2` require the corresponding driver interfaces. SIM2 observation provides no calling or messaging service on that slot.
* There is no built-in national channel table. Broadcast pages can be received without a new configuration request. A change to the modem's list requires `A22X_CB_PROFILE=local-v1` and a current locally approved document. A missing or ambiguous choice leaves the list untouched. No policy issuer is included. This build has no field confirmation of alert delivery or compliance with local channel rules.
* Bluetooth call audio, supplementary services, call waiting and network-specific features still require live qualification. The archive excludes the desktop application, distribution policy, local modem resources and an MMS data transport.

## Reading a status event

The controller records the IMS child PID and its exit status when it releases that process. This event is best effort. A full local journal socket can drop the event. An exit code alone says nothing about network registration. Check the matching IMS cleanup result, modem response and local state for that same process. Treat missing or mixed evidence as unknown.

A broadcast configuration request requires an explicit local profile. On a dedicated first-slot queue, the controller reports the modem response only after scanning a complete new batch. Early, conflicting, late or ambiguous responses leave the result unknown. The local timing check starts after the request log has been flushed and covers one batch. The network can still send a later response. Confirm an actual broadcast separately from configuration. The second queue stays passive.

## Matching outgoing calls to replies

Install the controller and the IMS service from the same revision. Stop the controller and wait for its child to exit before replacing either program. Keep both original files for rollback. Mixing versions can prevent outgoing calls from completing.

Each outgoing command carries a sequence number local to the current worker. Only the matching reply can request a circuit-switched call, and only before the worker sends an INVITE. If a pipe write fails after the command may have been accepted, the controller stops that worker. The attempt can fail. The user can place another call once the previous call has ended.

The standalone tests exercise late replies, incoming calls that end during setup, hangup during a group transition and failed writes. They use synthetic events. Voice, network fallback and call waiting still require a handset test on this revision.

## Releasing a Bluetooth call

Switching calls requires confirmation from the voice process that owns the headset route. If it takes longer than 11 seconds to confirm a new route, the controller requests cancellation. A second 11-second timeout or a missing final confirmation on process exit blocks further switching for that group of calls. Audio may be unavailable until the group ends. A new process cannot supply the previous process's confirmation.

The two headset tests model process exit, slow replies and a call becoming active before the next status check. Test a real headset with both circuit-switched calls and VoLTE on the target device before relying on call switching. Keep the previous controller for rollback using the inactive image procedure above.

## Reading the home network after card insertion

Before requesting the card identity, the controller reads the last complete record from the shared event history. Only a successful command write opens a request. A lost event, an invalid boundary or a change in card readiness can delay discovery. A missing reply is retried after 30 seconds.

This check preserves the other readers' cursors. It cannot identify a previous card's late reply that arrives during a newer request. An undetected card change and selection of the first data profile in the kernel still require a handset test.

## USSD during card changes

When the controller observes the card leaving the ready state, it closes any pending USSD interaction and clears the old menu. A pending modem request or an interactive menu can delay a new request for 30 seconds of awake time. While an answer is pending, the controller can still read a previous card discovery response but defers new discovery commands.

Keep the card in place until the network finishes the interaction. The modem event format cannot distinguish every late response from a previous card. The tests use simulated events and do not send service requests.

## Cell Broadcast labels

A message on identifier 919 can carry a public warning. The controller keeps its urgent title. Identifiers 4398 and 4399 are the two state and local test identifiers. The monthly test pair also retains its test label. The page text never controls this classification.

These tests use generated GSM and Unicode pages with a local notification sink. They do not establish channel selection, radio delivery, display on a locked handset or audible warning. Keep a working independent warning receiver available.
