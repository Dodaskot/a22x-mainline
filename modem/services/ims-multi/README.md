# IMS multi-call controller

The library implements the two-dialog control path shared by both SIMs. It has no reader, transport, modem interface, process launcher or Python dependency. The worker negotiates multi-call support and serializes all inputs. Registration, USSI, single-call setup, the media adapter and redial policy remain with their existing owners.

## Worker contract

* Allocate one `State` per `Binding`. Supply the registered contact, local IPv6 address, protected client port, security agreement and ringing limit. Pass the last issued serial across new groups. The first number of a controller key is a dialog position within one group.
* Transfer a confirmed, already playing primary using `start`. The two `Handoff` variants correspond to the incoming and outgoing controllers. A rejected transfer leaves media ownership with the original controller. On success acknowledge the transfer once, then route the private `multi` lines through `Control::line` without appending an additional prefix.
* The worker retains the sole reader. Deliver complete SIP frames after registration and USSI filtering. Provide the raw suffix of a `multi` command, or call `legacy_hangup` for the older command. Forward unrelated requests to the existing idle handler. Preserve the existing outgoing collision report in the worker.
* Use CLOCK_BOOTTIME nanoseconds for every entry point. Wake by `deadline_ns`, and call `tick` immediately on registration changes. Implement `Control::now_ns` after blocking work. Check `active` after each transition. The final transition clears the call list and emits `multi done` once.
* `drop-all` releases speech immediately and waits for crossed transactions. Use `stop` for immediate local shutdown and `session_lost` for loss of the signaling path. Retire stale bindings before admitting a new owner.

## Queue rules

* A local end, and a second call that never connected, return to the held call once. After the other side or the network ends a conversation the held call stays held and reports `held kept`, because the user has a resume control. `return_after_remote(true)` restores the automatic return for an owner without one.
* If the current peer leaves while it is being put on hold, the call the user already accepted, chose or dialed takes the channel.
* A re-INVITE or UPDATE with sendonly, recvonly or inactive is answered with the mirrored direction. An active call reports `active held-by-peer` and `active resumed-by-peer`. A two-way stream that moved to another address gets a new channel.
* `dial` reserves a position, reports `dialing` and holds the current call. The owner sends the INVITE when `take_dial` returns true and reports through `dial_event`. A refusal without a position is `multi refused CAUSE`.
* `protected_server` makes this state's requests name the reachable port and use TCP when a datagram would be too long. `legacy_rules` keeps the exact Python behavior for the parity replay.

## Queued media

An owner that cannot finish a plan inside the callback returns `Acquired::Pending` from `acquire_media`. The state then admits only `stop` and `session_lost` until `media_result`. A refused release goes to `media_lost`, which ends the calls and never starts audio again.

## Adapter requirements

Provide fresh random bits. Use the incoming answer generator with a fresh origin, SDP version 1 and ready=true. The adapter supplies the registration rejection predicate and the already queued CANCEL for an INVITE. No recursive reads are needed.

`acquire` represents strict prepare and start followed by the call-list update. Its body is the negotiated answer. On failure the controller attempts one strict release. A failed release fences further starts. Serialize the physical media owner across both SIMs outside this library.

Return `Delivery::Refused` only for a known failure. `Delivery::Unknown` ends the group and fences the state. SIP retransmission timers apply only to known outcomes. Never log the callback arguments or raw control lines.

Each reply, ACK and ended-offer cache holds at most 48 entries for 32 seconds. Frames are capped at 65,535 bytes, SDP at 32,768 bytes and imported early replies at eight. The controller rejects ambiguous headers, unsupported media and mismatched handoffs. It validates each origin version and payload mapping before switching media.

## Offline verification

Run `cargo test --offline --locked -j1 -- --nocapture --test-threads=1` from this directory. The differential tests execute selected definitions from both existing Python sources with a deterministic clock and synthetic callbacks. The test process compares exact SIP packets, media parameters, private control events and group lifetimes. Cargo packaging excludes the test harness and its synthetic inputs. The ARM64 tests exercise userspace under QEMU. They do not establish device, carrier or audio behavior.
