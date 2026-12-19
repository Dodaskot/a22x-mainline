"""Two synthetic modems on a private D-Bus. All commands go to a private local FIFO."""
import argparse
import json
from pathlib import Path

from functools import partial
from audio import pair as audio_pair
from io_fixture import Deferred
from n084 import VOICE, CALL, CORE, NUMBER, own
from selected import encoded, put
from staged import M1, M2, PROGRAM, SYSROOT, card, refused, secondary, sha, snapshot, wait
from voice_fixture import row

pair = partial(audio_pair, stable_events=True)


def rewrite(root, change, marker=b"1\n"):
    current = root/"run/a22x-selected"
    receipt = current/"selection.json"
    put(receipt, change(json.loads(receipt.read_bytes())))
    put(root/"run/a22x-selector.lock", sha(receipt).encode(), 0o600)
    flag = current/"mm.cs.multi"
    if marker is not None:
        put(flag, marker)
    else:
        flag.unlink(missing_ok=True)


def grant(root):
    rewrite(root, lambda x: encoded(dict(x, mm_cs_multi=True)))


def pending(root):
    return {p.name for p in (root/"var/lib/a22x-mm-native").glob("pending.*")}


def profile(options):
    refused_count = 0
    with pair(options) as (f, n, root):
        for modem in (M1, M2):
            assert not f.get(modem, VOICE, "A22xCallManagement")
            for command in ("HoldAndAccept", "HangupAndAccept"):
                own(f, modem, VOICE, command, CORE+"Unsupported")
        n.quiet(.03)
        # Replacing a profile cannot elevate the owner that already holds the name.
        grants = root/"run/a22x-selected"
        flag = grants/"mm.cs.multi"
        put(flag, b"1\n")
        wait(lambda: f.service.poll() is not None)
        assert f.service.returncode == 73
        f.shutdown()
        cases = [
            (encoded, b"1\n"),
            (lambda x: encoded(dict(x, mm_cs_multi=True)), None),
            (lambda x: encoded(dict(x, mm_cs_multi=True)), b"0\n"),
            (lambda x: encoded(dict(x, mm_cs_multi=True)), b"1"),
            (lambda x: encoded(dict(x, mm_cs_multi=True)).replace(
                b'"mm_cs_multi":true,', b'"mm_cs_multi":true,"mm_cs_multi":true,'), b"1\n"),
            (lambda x: encoded(dict(x, ofono=True, mm_cs_multi=True)), b"1\n"),
            *((lambda x, v=v: encoded(dict(x, mm_cs_multi=v)), b"1\n")
              for v in (False, 1, "true", None)),
        ]
        original = (grants/"selection.json").read_bytes()
        for change, marker in cases:
            put(grants/"selection.json", original)
            rewrite(root, change, marker)
            refused(f)
            n.quiet(.01)
            refused_count += 1
        put(grants/"selection.json", original)
        grant(root)
        flag.chmod(0o600)
        refused(f)
        flag.unlink()
        flag.symlink_to("mm.native")
        refused(f)
        flag.unlink()
        grant(root)
        desc = grants/"libexec/a22x-mm/component.json"
        put(desc, encoded(dict(json.loads(desc.read_bytes()), version="0.1.5")))
        rewrite(root, lambda x: encoded(dict(x, mm_native_sha256=sha(desc))))
        refused(f)
        assert not pending(root)
        n.quiet(.02)
        refused_count += 3
    return refused_count


def table(n, slot, *rows):
    n.call(slot, "020602" + (bytes([len(rows)]) + b"".join(rows)).hex())


def one(f, n, root, slot, modem):
    assert f.get(modem, VOICE, "A22xCallManagement")
    call = f.mm(modem, VOICE, "CreateCall", "a{sv}", {"number":NUMBER})
    assert not f.get(call, CALL, "A22xCanHold")
    f.mm(call, CALL, "Start")
    assert n.read(slot, "dial", False) == b" "+NUMBER.encode()
    table(n, slot, row(1, 1, 1))
    wait(lambda: f.get(call, CALL, "State") == 4 and f.get(call, CALL, "A22xCanHold"))
    wait(lambda: (root/"voice.pid").exists())
    assert snapshot(f)[1][call] == (slot, 1, False)
    return call


def dual(f, n, root, slot, modem):
    active = one(f, n, root, slot, modem)
    n.call(slot, "020203")
    assert not n.read(slot, "020602")
    table(n, slot, row(1, 1, 1), row(2, 0, 6, b"00000002"))
    wait(lambda: len(f.mm(modem, VOICE, "ListCalls")) == 2)
    waiting, = [c for c in f.mm(modem, VOICE, "ListCalls") if c != active]
    assert f.get(waiting, CALL, "State") == 6 and f.get(waiting, CALL, "Direction") == 1
    assert not f.get(active, CALL, "A22xCanHold") and not f.get(waiting, CALL, "A22xCanHold")
    return active, waiting


def read(n, slot, op, ident=255):
    assert n.read(slot, "0c0703") == bytes([op, ident]) + bytes(83)


def hold(options, slot, modem):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        call = one(f, n, root, slot, modem)
        for held, phase, expected in ((True, 2, 5), (False, 1, 4)):
            f.mm(call, CALL, "A22xSetHeld", "b", not held)
            n.quiet(.03)
            request = Deferred(f, call, CALL, "A22xSetHeld", "b", held)
            read(n, slot, 4)
            assert snapshot(f)[1][call] == (slot, 1, True)
            assert not f.get(call, CALL, "A22xCanHold")
            request.waiting()
            n.sec(slot, "8001/2", "0c07030080")
            n.quiet(.06)
            request.waiting()
            table(n, slot, row(1, 1, phase))
            request.end()
            assert f.get(call, CALL, "State") == expected
            wait(lambda: f.get(call, CALL, "A22xCanHold"))
            assert snapshot(f)[1][call] == (slot, 1, False)
        f.mm(modem, VOICE, "DeleteCall", "o", call)
        assert not n.read(slot, "hangup", False)
        wait(lambda: not pending(root))
        n.quiet(.1)


def paired(options, slot, modem, other, release):
    member = "HangupAndAccept" if release else "HoldAndAccept"
    with pair(options, prepare_inputs=grant) as (f, n, root):
        active, waiting = dual(f, n, root, slot, modem)
        before = pending(root)
        own(f, other, VOICE, member, CORE+"WrongState")
        n.quiet(.02)
        request = Deferred(f, modem, VOICE, member)
        read(n, slot, 2 if release else 4)
        for call in (active, waiting):
            assert snapshot(f)[1][call] == (slot, 1, True)
        assert len(pending(root)-before) == 1
        request.waiting()
        own(f, modem, VOICE, member, CORE+"InProgress")
        n.quiet(.03)
        request.waiting()
        rows = [] if release else [row(1, 1, 2)]
        table(n, slot, *rows, row(2, 0, 1, b"00000002"))
        request.end()
        assert f.get(active, CALL, "State") == (7 if release else 5)
        assert f.get(waiting, CALL, "State") == 4
        assert not snapshot(f)[1][waiting][2]
        n.quiet(.05)
        n.call(slot, "02050300000204")
        wait(lambda: f.get(waiting, CALL, "State") == 7)
        if not release:
            assert not n.read(slot, "020602")
            n.call(slot, "02050300000104")
            wait(lambda: f.get(active, CALL, "State") == 7)
        wait(lambda: not pending(root))
        n.quiet(.05)


def refusal(options, slot, modem, source):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        active, waiting = dual(f, n, root, slot, modem)
        before = pending(root)
        # A stale negative from this SIM must not poison the next action.
        n.sec(slot, "8001/2", "0c07032481")
        snapshot(f)
        req = Deferred(f, modem, VOICE, "HangupAndAccept")
        read(n, slot, 2)
        n.sec(3-slot, "8001/2", "0c07032481")
        n.quiet(.08)
        req.waiting()
        if source == "sec":
            n.sec(slot, "8001/2", "0c07032481")
        else:
            n.call(slot, "8001020c07032481")
        req.end(CORE+"Failed")
        assert not n.read(slot, "020602")
        table(n, slot, row(1, 1, 1), row(2, 0, 6, b"00000002"))
        assert f.get(active, CALL, "State") == 4 and f.get(waiting, CALL, "State") == 6
        assert pending(root) == before
        n.quiet(.1)


def lost(options, slot, modem, mode):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        active, waiting = dual(f, n, root, slot, modem)
        before = pending(root)
        req = Deferred(f, modem, VOICE, "HangupAndAccept")
        read(n, slot, 2)
        if mode == "swap":
            if slot == 1:
                card(n.root, event=9)
            else:
                secondary(n.root, epoch=9, boundary=20)
            req.end(CORE+"WrongState")
            assert not snapshot(f)[1]
        else:
            if mode == "partial":
                # This is a valid hold-and-accept, but NOT the requested release.
                table(n, slot, row(1, 1, 2), row(2, 0, 1, b"00000002"))
                wait(lambda: f.get(waiting, CALL, "State") == 4)
                assert snapshot(f)[1][active] == (slot, 1, True)
                req.waiting()
            else:
                # The two inventory reads are allowed. The switch is never retried.
                for _ in range(2):
                    assert not n.read(slot, "020602")
                    req.waiting()
            req.end(CORE+"Timeout")
            own(f, modem, VOICE, "HangupAndAccept", CORE+"InProgress")
        # A late success indication must not reopen an unresolved journal.
        n.sec(slot, "8001/2", "0c07030080")
        n.quiet(.15)
        assert len(pending(root)-before) >= 1
        f.shutdown()
        refused(f)
        n.quiet(.05)


def closing(options, slot, modem, method):
    with pair(options, prepare_inputs=grant) as (f, n, root):
        active, waiting = dual(f, n, root, slot, modem)
        req = (Deferred(f, modem, VOICE, "DeleteCall", "o", waiting) if method == "DeleteCall"
               else Deferred(f, modem, VOICE, method) if method == "HangupAll"
               else Deferred(f, waiting, CALL, method))
        accept = method == "Accept"
        read(n, slot, 4 if accept else 1)
        req.waiting()
        if accept:
            table(n, slot, row(1, 1, 2), row(2, 0, 1, b"00000002"))
            req.end()
            assert f.get(active, CALL, "State") == 5 and f.get(waiting, CALL, "State") == 4
        else:
            if method == "HangupAll":
                own(f, modem, VOICE, method, CORE+"InProgress")
                # Only a solicited table of the same surviving leg authorizes the final release.
                n.call(slot, "02050300000204")
                assert not n.read(slot, "020602")
                req.waiting()
                n.quiet(.05)
            table(n, slot, row(1, 1, 1))
            if method == "HangupAll":
                assert not n.read(slot, "hangup", False)
                req.end()
                assert f.get(active, CALL, "State") == 7
                wait(lambda: not pending(root))
            else:
                req.end()
                assert f.get(active, CALL, "State") == 4
                if method == "DeleteCall":
                    assert f.mm(modem, VOICE, "ListCalls") == [active]
                else:
                    assert f.get(waiting, CALL, "State") == 7
        n.quiet(.08)


def limits(options):
    rejected, valid = 0, 0
    with pair(options, prepare_inputs=grant) as (f, n, root):
        for slot, modem in ((1, M1), (2, M2)):
            for number in ("0"*31, "+"+"1"*30, "2"*80, "+"+"3"*80, "4"*30, "+"+"5"*29):
                call = f.mm(modem, VOICE, "CreateCall", "a{sv}", {"number":number})
                assert f.get(call, CALL, "State") == 0
                assert f.get(call, CALL, "Number") == number
                before = pending(root)
                n.quiet(.03)
                if len(number) > 30:
                    own(f, call, CALL, "Start", CORE+"InvalidArgs")
                    assert f.get(call, CALL, "State") == 0
                    assert not snapshot(f)[1][call][2]
                    assert pending(root) == before
                    rejected += 1
                else:
                    f.mm(call, CALL, "Start")
                    assert n.read(slot, "dial", False) == b" "+number.encode()
                    assert f.get(call, CALL, "State") == 1
                    n.call(slot, "02050300000104")
                    wait(lambda: f.get(call, CALL, "State") == 7)
                    valid += 1
                f.mm(modem, VOICE, "DeleteCall", "o", call)
                wait(lambda: not pending(root))
                n.quiet(.03)
    return rejected, valid


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit(2)
    parser = argparse.ArgumentParser()
    parser.add_argument("--contract", type=Path, required=True)
    args = parser.parse_args()
    rejected, valid = limits(args)
    denied = profile(args)
    for slot_, modem_, other_ in ((1, M1, M2), (2, M2, M1)):
        for method in ('Accept', 'Hangup', 'DeleteCall', 'HangupAll'):
            closing(args, slot_, modem_, method)
        for source in ('sec', 'calls'):
            refusal(args, slot_, modem_, source)
        for mode in ('swap', 'partial', 'timeout'):
            lost(args, slot_, modem_, mode)
        hold(args, slot_, modem_)
        for release_ in (False, True):
            paired(args, slot_, modem_, other_, release_)
    print(json.dumps(dict(program=sha(PROGRAM), qemu=bool(SYSROOT), slots=2, result="OFFLINE_PASS",
                          refused=denied, paired=4, holds=4, closures=8, negative=4, lost=6,
                          dial_refused=rejected, dial_accepted=valid, physical="NOT_RUN", retries=0),
                     sort_keys=True))
