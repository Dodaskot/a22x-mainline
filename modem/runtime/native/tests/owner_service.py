"""Exercise the proposed opt-in service against pinned MM on an ephemeral bus.

Files under the private socket's temporary directory are synthetic. The
manager is a read-only test double. No host service or unit is contacted.
"""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

import dbus

from ofono_owner import (ARCHIVE_SHA256, AUTHORITY, FDO, NUMBER, PROGRAM, arguments, bridge,
                         bridge_ussd, clients, common, control, names, original, pair, plan,
                         provider, reference, refused, stats, wait)
from private_fixture import MM, MROOT, OF, fixture, launch, stop
from runner import SYSROOT

MANAGER = Path(__file__).with_name("owner_service_manager.py")


@contextlib.contextmanager
def manager(f, pid, state="active", *, activation="none"):
    proc, ready = launch([sys.executable, "-B", MANAGER, "--private-socket", str(f.socket),
                          "--pid", str(pid), "--state", state, "--activation", activation], f.environment)
    try:
        assert ready == "READY"
        yield
    finally:
        stop(proc)


def owner(f):
    return str(f.bus.get_name_owner(OF)) if f.bus.name_has_owner(OF) else None


class Profile:
    def __init__(self, f, args):
        self.f = f
        self.root = root = f.socket.parent
        assert f.socket == root / "bus" and f.address == "unix:path=" + str(f.socket)
        assert f.address.startswith("unix:path=/tmp/a22x-v5-bus-")
        assert f.environment.get("DBUS_SYSTEM_BUS_ADDRESS") == f.address
        assert args[-8:-6] == ["--bus-socket", str(f.socket)]
        self.prepare = args[:-8] + ["--prepare"] + args[-8:]
        self.service = args[:-8] + ["--service"] + args[-8:-6]
        self.retire = args[:-8] + ["--retire"] + args[-8:-6] + ["--acknowledge-quiescent"]
        self.cancel = args[:-8] + ["--discard-preparation"] + args[-8:-6]
        self.pending = root / "run/a22x-ofono-native/prepared.v1"
        self.active = root / "var/lib/a22x-ofono-native/active.v1"
        self.selected = root / "run/a22x-selected"
        self.passwd = root / "etc/passwd"
        self.groups = root / "etc/group"
        self.enabled = self.selected / "ofono.enabled"
        self.native = self.selected / "ofono.native"
        self.denied = 0

    def init(self):
        for path in [self.selected, self.passwd.parent, self.root / "var/lib"]:
            path.mkdir(mode=0o755, parents=True)
        for marker in (self.enabled, self.native):
            marker.write_text("1\n")
        self.account()

    def account(self, uid=None, group="a22x-phone", primary=False):
        uid = os.getuid() if uid is None else uid
        self.passwd.write_text(f"example:x:{uid}:7432:test:/nonexistent:/bin/false\n")
        self.groups.write_text(f"{group}:x:7432:\n" if primary else f"{group}:x:7444:example\n")

    def activity(self):
        return control(self.f, "Reads").get("Invoke", 0), bridge_ussd.actions(self.f)

    def check(self, args, expected):
        before = owner(self.f)
        activity = self.activity()
        result = subprocess.run(args, capture_output=True, timeout=10,
                                text=True, env=self.f.environment)
        assert owner(self.f) == before
        assert activity == self.activity()
        if expected in ("PREPARED", "DISCARDED", "RETIRED"):
            assert result.returncode == 0 and not result.stderr, result
            assert result.stdout == expected + "\n"
        else:
            assert result.returncode and not result.stdout, result
            assert result.stderr.strip() == "Error: " + expected, result
            self.denied += 1

    def record(self, path):
        for item, mode in ((path, 0o600), (path.parent, 0o700)):
            assert stat.S_IMODE(item.stat().st_mode) == mode
        bus = self.f.call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                          "org.freedesktop.DBus", "GetId")
        expected = f"1 {bus} {self.prepare[-5]} {self.prepare[-3]} {self.prepare[-1]} 1 1\n"
        assert path.read_text() == expected
        return expected

    def blocked(self, *, retire="Reconcile"):
        assert self.active.exists() and not self.pending.exists()
        guard = self.active.read_bytes()
        for attempt in (self.prepare, self.service, self.cancel):
            self.check(attempt, "Reconcile")
        if retire is not None:
            self.check(self.retire, retire)
        assert self.active.read_bytes() == guard


def roundtrip(options, scripts):
    with pair(options, legacy=True) as (f, mm, args), manager(f, mm.pid):
        profile = Profile(f, args)
        profile.init()
        original_mm = f.bus.get_name_owner(MM)
        adapters = set()
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2}
            profile.check(profile.prepare, "Conflict")
        profile.check(profile.prepare, "PREPARED")
        assert not profile.active.exists()
        profile.record(profile.pending)
        profile.check(profile.prepare, "Reconcile")
        with bridge(f, profile.service):
            adapters.add(owner(f))
            assert not profile.pending.exists()
            profile.record(profile.active)
            profile.blocked()
            assert not bridge_ussd.actions(f)
            radios = names(f)
            listing = common.client(f, scripts, "list-modems")
            assert set(radios) == {1, 2} and all(path in listing for path in radios.values())
            for slot, path in sorted(radios.items()):
                call = common.client(f, scripts, "dial-number", path, NUMBER, "default").splitlines()[-1]
                assert call.startswith(path + "/voicecall")
                common.client(f, scripts, "hangup-call", call)
                wait(lambda: not f.of(path, "VoiceCallManager", "GetCalls"))
                msg = common.client(f, scripts, "send-sms", path, NUMBER, "synthetic", "0").splitlines()[-1]
                assert msg.startswith(path + "/message_")
                common.submitted(f, slot, 1)
                common.resolve(f, "ok")
                wait(lambda: not f.of(path, "MessageManager", "GetMessages"))
            counts = bridge_ussd.actions(f)
            for verb in ("CreateCall", "Start", "Hangup", "Create", "Send"):
                assert counts[verb] == 2, counts
            assert control(f, "Reads").get("Invoke") == 10
        assert owner(f) is None
        profile.blocked(retire=None)
        profile.check(profile.retire[:-1], "Usage")
        profile.check(profile.retire, "RETIRED")
        assert not profile.active.exists()
        with original(f):
            adapters.add(owner(f))
            assert set(names(f)) == {1, 2}
            assert f.bus.get_name_owner(MM) == original_mm
            assert counts == bridge_ussd.actions(f)
        assert len(adapters) == 3 and None not in adapters
        return dict(mm_connections=1, adapters=len(adapters), invocations=10, upstream_executions=9,
                    refusals=profile.denied, automatic_restarts=0, rollback="python")



def denied_client(options):
    # The unprivileged test bus has one actual Unix user. Select a different
    # local account *only in the fixture*. Do not alter host users or groups.
    with pair(options) as (f, mm, args), manager(f, mm.pid):
        selected = os.getuid() + 1
        profile = Profile(f, args[:-1] + [str(selected)])
        profile.init()
        profile.account(selected)
        profile.check(profile.prepare, "PREPARED")
        with bridge(f, profile.service):
            profile.record(profile.active)
            refused(f, FDO + "AccessDenied", "/", "Manager", "GetModems")
            epoch = str(f.bus.get_name_owner(MM)).split(".")[-1]
            lines = f.mm(MROOT, AUTHORITY, "GetSnapshot")[1]
            assert len(lines) == 2
            for modem, (_, slot, generation, _) in lines.items():
                radio = f"/a22x_sim{slot}_m{epoch}_g{generation}"
                for call in (("VoiceCallManager", "Dial", "ss", NUMBER, "default"),
                             ("MessageManager", "SendMessage", "ss", NUMBER, "synthetic"),
                             ("SupplementaryServices", "Initiate", "s", "*123#")):
                    refused(f, FDO + "AccessDenied", radio, *call)
                assert not bridge_ussd.actions(f)
                # Same Unix UID as the mock system service. We still aren't
                # org.ofono's pinned connection and cannot use Invoke directly.
                try:
                    data = dbus.Dictionary({"number": NUMBER, "text": "synthetic"}, signature="sv")
                    f.call(f.bus.get_name_owner(MM), MROOT, AUTHORITY, "Invoke", "otosav",
                           modem, generation, modem, "Create", [data])
                except dbus.DBusException as error:
                    assert error.get_dbus_name() == MM + ".Error.Core.Unauthorized", error
                else:
                    raise AssertionError("an unrelated peer used the service route")
            assert control(f, "Reads").get("Invoke") == 2
            assert not bridge_ussd.actions(f)
        profile.check(profile.retire, "RETIRED")
        return dict(ofono_denied=7, authority_denied=2, writes=0, separate_os_uids=False)


def preparation(options):
    with pair(options) as (f, mm, args):
        profile = Profile(f, args)
        profile.init()
        check = profile.check
        grant = profile.prepare
        check(grant, "Owner")
        for pid, state in ((mm.pid + 1, "active"), (mm.pid, "inactive")):
            with manager(f, pid, state):
                check(grant, "Owner")
        with manager(f, mm.pid):
            for value in ("0", "-1", "4294967295", "00" + args[-1], str(os.getuid()+1)):
                check(grant[:-1] + [value], "Policy")
            check(grant[:-3] + [str(mm.pid + 1)] + grant[-2:], "Owner")
            for marker in (profile.native, profile.enabled):
                marker.unlink()
                check(grant, "Policy")
                marker.write_text("0\n")
                check(grant, "Policy")
                marker.write_text("1")
                check(grant, "Policy")
                marker.write_text("1\n")
            profile.native.unlink()
            profile.native.symlink_to(profile.enabled)
            check(grant, "Policy")
            profile.native.unlink()
            profile.native.write_text("1\n")
            linked = profile.root / "other"
            linked.hardlink_to(profile.native)
            check(grant, "Policy")
            linked.unlink()
            profile.account(group="other")
            check(grant, "Policy")
            for path in (profile.passwd, profile.groups):
                profile.account()
                path.write_text(path.read_text() * 2)
                check(grant, "Policy")
            for name in ("wheel", "sudo", "a22x-phone"):
                profile.account(group=name, primary=True)
                check(grant, "PREPARED")
                check(profile.cancel, "DISCARDED")
            profile.account()
            check(grant, "PREPARED")
            profile.account(group="other")
            check(profile.service, "Policy")
            profile.account()
            profile.pending.write_text("1\n")
            check(profile.service, "Reconcile")
            assert not profile.active.exists()
            profile.pending.unlink()
            profile.pending.symlink_to(profile.passwd)
            check(profile.service, "Policy")
            profile.pending.unlink()
            assert not owner(f)
            plan(f, "wrong-version")
            check(grant, "Shape")
            plan(f, "during-check")
            check(grant, "Stale")
            check(grant, "PREPARED")
            plan(f, "replace2")
            check(profile.service, "Reconcile")
            check(profile.cancel, "DISCARDED")
            check(grant, "PREPARED")
            plan(f, "after-preflight")
            check(profile.service, "Reconcile")
            assert profile.active.exists() and not profile.pending.exists()
            profile.blocked()
            assert not bridge_ussd.actions(f)
            total = profile.denied
    for activatable in (MM, OF):
        with pair(options, activation=activatable) as (f, mm, args), manager(f, mm.pid):
            profile = Profile(f, args)
            profile.init()
            profile.check(profile.prepare, "Conflict")
            total += profile.denied
    with pair(options) as (f, mm, args), manager(f, mm.pid):
        profile = Profile(f, args)
        profile.init()
        plan(f, "legacy-sms")
        profile.check(profile.prepare, "Policy")
        total += profile.denied
    return dict(refusals=total, changed_before_claim=True, permitted_groups=3, unsolicited_writes=0)



def interrupted(options, scripts):
    attempts = 0
    for slot in (1, 2):
        for kind in ("sms", "answer", "ussd", "mm"):
            with fixture(start=False) as f:
                with provider(f, options) as (mm, args), manager(f, mm.pid):
                    profile = Profile(f, args)
                    profile.init()
                    profile.check(profile.prepare, "PREPARED")
                    with bridge(f, profile.service) as adapter:
                        radio = names(f)[slot]
                        if kind in ("sms", "mm"):
                            f.of(radio, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
                            common.submitted(f, slot, 1)
                            assert stats(f)["Create"] == stats(f)["Send"] == 1
                            if kind == "mm":
                                mm.terminate()
                                mm.wait(timeout=5)
                                assert adapter.wait(timeout=5) != 0
                        elif kind == "answer":
                            control(f, "Incoming", "ys", slot, "call")
                            call = wait(lambda: f.of(radio, "VoiceCallManager", "GetCalls"))[0][0]
                            f.of(call, "VoiceCall", "Answer")
                            assert stats(f)["Accept"] == 1
                        else:
                            with bridge_ussd.interactive(f, scripts, "initiate-ussd", radio,
                                                         "*123#") as client:
                                bridge_ussd.awaiting(f, slot, radio, "initiate")
                                adapter.kill()
                                adapter.wait(timeout=5)
                                assert client.wait(timeout=5) != 0
                        if adapter.poll() is None:
                            adapter.kill()
                            adapter.wait(timeout=5)
                    assert owner(f) is None
                    if kind != "mm":
                        before = bridge_ussd.actions(f)
                        profile.blocked()
                        assert before == bridge_ussd.actions(f)
                        if kind == "sms":
                            common.resolve(f, "timeout")
                            profile.blocked()
                            assert stats(f)["submit" + str(slot)] == 1
                        attempts += profile.denied
                if kind == "mm":
                    with provider(f, options) as (new, args2), manager(f, new.pid):
                        replacement = Profile(f, args2)
                        assert replacement.prepare[-5] != profile.prepare[-5]
                        assert sorted(line[2] for line in f.mm(MROOT, AUTHORITY,
                                                               "GetSnapshot")[1].values()) == [1, 1]
                        replacement.blocked(retire="Owner")
                        assert not bridge_ussd.actions(f)
                        attempts += replacement.denied
    return dict(adapter_deaths=6, mm_deaths=2, reused_generations=2, unknown_outcomes=2,
                replayed_actions=0, refused_commands=attempts)


def live_policy(options):
    for changed in ("group", "passwd", "selection"):
        with pair(options) as (f, mm, args), manager(f, mm.pid):
            profile = Profile(f, args)
            profile.init()
            profile.check(profile.prepare, "PREPARED")
            with bridge(f, profile.service) as adapter:
                path = names(f)[1]
                if changed == "group":
                    profile.groups.write_text("other:x:7444:example\n")
                elif changed == "passwd":
                    profile.passwd.write_text("")
                else:
                    profile.native.write_text("0\n")
                # Reuse an already admitted connection after revocation.
                try:
                    f.of(path, "MessageManager", "SendMessage", "ss", NUMBER, "synthetic")
                except dbus.DBusException as error:
                    assert error.get_dbus_name() in (FDO + "NoReply", FDO + "ServiceUnknown",
                                                      FDO + "Disconnected", FDO + "NameHasNoOwner"), error
                else:
                    raise AssertionError("an invalidated client retained access")
                assert adapter.wait(timeout=5) != 0
            assert not owner(f) and not bridge_ussd.actions(f)
            assert profile.active.exists() and not control(f, "Reads").get("Invoke")
    return dict(revoked_client_connections=3, writes=0, guard_retained=True)


def main():
    if not __debug__:
        raise SystemExit("test assertions are required")
    if os.getuid() == 0:
        raise SystemExit("run as an ordinary user on a private test bus")
    parser = arguments(argparse.ArgumentParser())
    parser.add_argument("archive", type=Path)
    parser.add_argument("--program", type=Path, default=PROGRAM)
    options = parser.parse_args()
    source = reference(options)
    scripts = clients(options.archive, ussd=True)
    data = options.program.read_bytes()
    for word in (b"org.a22x.Telephony1", b"org.a22x.Replay1", b"ProviderFixture",
                 b"--fixture-v1", b"/sys/kernel/debug", b"/dev/tty", b"StartUnit", b"StopUnit"):
        assert word not in data, word
    report = dict(roundtrip=roundtrip(options, scripts), policy=preparation(options),
                  client=denied_client(options), interrupted=interrupted(options, scripts),
                  revocation=live_policy(options))
    print(json.dumps(dict(result="OFFLINE_PASS", bus="private", manager="synthetic", physical="NOT_RUN",
                          qemu=bool(SYSROOT), authority=source.evidence(), upstream=ARCHIVE_SHA256,
                          program=hashlib.sha256(data).hexdigest(), results=report), sort_keys=True))


if __name__ == "__main__":
    main()
