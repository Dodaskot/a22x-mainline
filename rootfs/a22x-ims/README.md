# A22x persistent IMS voice service

This is the application processor side of the experimental SM-A226B voice stack. It keeps a single registration while LTE is available and handles incoming and outgoing calls through the same session. The modem handles SIM authentication and voice media. The reference system runs Debian 13 on the mainline development kernel.

On the earlier single-call build, one outgoing and two incoming calls used the same live registration. Both incoming calls arrived over TCP. The second woke the handset from s2idle with USB disconnected. Speech worked in both directions and IPv4 and IPv6 data worked during all three calls. The first automatic renewal succeeded after the calls. [Development evidence and remaining work](../../docs/MODEM-VALIDATION-20261212.md)

The current build adds a second voice dialog and user-initiated supplementary services over IMS (USSI). Those paths have passed offline tests only. They share the original registration and receive loop. The service uses the primary slot and ignores replies from the other slot.

## Proxy changes and call release

The driver supplies three IPv6 fields in the IMS interface alias. The link-local address comes first, followed by two P-CSCF slots. The service identifies the current session by the selected proxy and the handset's global IPv6 address. Changing only the backup leaves that session usable. During initial registration, the service can try the other advertised proxy if the first is unreachable. The controller and route helper must also preserve the address and provide a working route.

If a user hangs up before an outgoing INVITE completes, the service releases the local call and briefly tracks its transaction. On the same usable session a matching late 200 response gets an ACK and a BYE. A retransmission for that dialog gets the same ACK without a second BYE. These paths have only been exercised with synthetic peers. They still need a live network check with the matching controller.

## Registration withdrawal

When the service stops with a current registration, it checks that LTE and the selected IMS session are still available. A matching final REGISTER response must also support removal of this handset's contact. A list containing only other contacts, or an explicit zero lifetime for this one, can confirm withdrawal. A positive local lifetime, conflicting transaction headers or an ambiguous contact list leave withdrawal unconfirmed.

The `IMS cleanup v1` event reports start and end times in milliseconds since boot, the reason, the registration result, the grant lifetime state, the modem response and the remaining local marker. The value `reported` describes the result of the REGISTER exchange. The separate modem field describes the local state change. A marker can remain pending after a successful response if an earlier registration has an unknown lifetime. A cleared marker alone can also mean that a known lifetime expired.

The withdrawal tests use an in-memory reply queue and temporary marker files. They cover mismatched replies, other contacts on the same account, missing separators and a change of proxy. The tests establish local behavior only. Confirmation by a live registrar and independent verification of its remaining contacts are still pending.

## Reproduce the offline tests

Use Linux with CPython 3.11 or newer. From this directory run

```sh
python3 -IB check.py
```

The runner assembles the service in a temporary directory, supplies synthetic profile data and tests the resulting imports. It needs no phone, APK, mobile network, root access or Python packages outside the standard library. It covers call delivery, concurrent registration renewal, contact expiry, modem verdict timing, return from circuit-switched calls and the wake deadline. Additional tests exercise holding and switching, concurrent USSI and calls, home network changes and profile validation. The session recovery tests cover an unreachable first proxy, changes to either slot and a late answer after local hangup. A skipped test fails the run.

## Build the service locally

Use your own copy of Samsung's SM-A226B A226BXXSBDZC3 `imsservice.apk` and the Android SDK's Linux host `dexdump` tool. The stock package is located in `system/priv-app/imsservice/` on the system image. Only the qualified input is accepted. No APK is installed on Linux. No Android process is required on the phone.

| Reference | SHA-256 |
| --- | --- |
| Input APK | `52f5f4b2bc28b624319d46b8ef59da2486b0e9a179a824b3586beaa8d87c98b7` |
| Tested dexdump | `ef273cb9e5a01ccbba046ea7c80d73203f0c908d2779b4c58e21091753c86049` |
| Local media-stock.json without a data index | `ff019c555c50edb67d4acf11715ba39aa03aea82f0d64c3f84e94095eb9a4102` |
| Expected SHA256SUMS file without a data index | `f4d5c54cc633e8f7c23b72ec1a824f6f33f8a4194029d67ef6e5e84d5e5ae8fc` |

The expected manifest digest above was recalculated from the seven current module digests and the reference profile digest. The offline check uses a temporary synthetic profile, so its manifest differs.

Set `APK` and `DEXDUMP` to the input file and executable paths. Set `OUTPUT` to a new directory outside the repository. Its parent must already exist and support hard links.

```sh
python3 -IB build/assemble.py --dexdump "$DEXDUMP" "$APK" "$OUTPUT"
(cd "$OUTPUT" && sha256sum --check SHA256SUMS && sha256sum SHA256SUMS)
```

The builder verifies the input digest before invoking dexdump. It reads the stock carrier mapping, selects unambiguous LTE voice profiles and constructs SIPC media settings. It excludes USSI where stock policy requires additional runtime evidence. A change to either the voice or the supplementary profile digest stops the build. The reference build produced 509 network-to-media mappings, 279 sets of registration settings and 115 USSI entries. These counts describe the table. They do not measure carrier compatibility. Keep the APK and generated tables local.

An existing modem build may keep its data catalogue in this same file. To preserve it, add `--data-profile "$LOCAL_PROFILE"` to the assembly command. Supply a local profile from the corresponding data build with a `data_profiles_v1` table and the same voice settings. The builder checks that the rest matches the current voice and USSI profile or its voice-only predecessor. It accepts a null row for an unresolved network. This validates the format and the shared voice configuration. A local catalogue still requires separate provenance and operator testing. The combined profile changes both output hashes above.

## Integration requirements

The output consists of seven Python files, the generated profile and a checksum manifest. It is a component for an existing modem stack. A clean installation of the public phone images still needs the kernel driver, firmware loader, data service, audio routing and controlling daemon. The built files have passed offline tests. A full installation from this repository and live regression are pending.

- The controller `a22x-modemd` owns the service process and its stdin and stdout. It launches `/usr/local/lib/a22x-volte/a22x_ims.py` when IMS is enabled and the SIM is ready. It provides call control to the desktop and chooses the circuit-switched path when needed. Running a second copy would compete for this registration.
- Waiting and holding require a matching controller and desktop call provider. A compatible controller also selects USSI only for an eligible home network after a new user request. A profile entry alone never initiates a request.
- The driver supplies the `a22x1` IMS bearer, network-provided proxy addresses and the modem command, response and state interfaces under `/sys/kernel/debug/a22x_sms`. The current integration also needs the equipment identity interface provided by the development driver. No handset or SIM identity is supplied at build time.
- The tested runtime uses CPython with `os.unshare`, iproute2, IPv6, network namespaces and TUN. The TCP listener is isolated from other interfaces. The controller needs the corresponding Linux privileges, a writable runtime directory, a persistent registration marker and access to the power daemon for the renewal deadline.
- The home network and number formatting use the SIM, the system's mobile broadband provider database and the configured APN database. National number conversion uses Python phonenumbers or Evolution Data Server. Ambiguous home networks are left unresolved.
- The controller needs exclusive ownership throughout installation or rollback. The build commands above only create a new output directory. They leave the existing host and handset services unchanged. Discarding that directory reverses the staging step.

## Privacy and limits

Keep the controller pipes private. They carry dialled and incoming numbers. Never publish live control traffic, device identifiers, modem data, subscriber information, generated profiles or runtime files. The tested registration uses integrity protection. The call tests establish no end-to-end voice encryption.

No emergency call functionality has been qualified. Continue to use a supported phone for essential calls. Multi-call handling, call continuity during loss of LTE, power consumption during long standby and interoperability across distributions require separate verification.

## Replies on the local control pipe

Use the paired controller from this revision. An outgoing command carries a sequence number that the service removes before processing the destination. Replies to that command carry the same number. It is local to this worker and stays off the network. A late busy response to an earlier incoming call must not terminate an outgoing call. Restore the controller and worker together on rollback.
