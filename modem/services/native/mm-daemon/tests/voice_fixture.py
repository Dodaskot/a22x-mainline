"""Versioned voice operations on a private D-Bus. No audio devices or radio."""
import json
import dbus

from operations import (CALL, CORE, EXT, M1, M2, MROOT, NUMBER, OF, PROGRAM, SYSROOT,
                        VOICE, Deferred, own, pair, secondary, sha, snapshot, wait)
from refusals import closed


def invoke(f, modem, active, member, arg, *, generation=1, fail=None):
    call = (MROOT, EXT, "Invoke")
    args = ("otosav", modem, generation, active, member, [arg])
    if fail:
        own(f, *call, CORE+fail, *args)
        return
    return Deferred(f, *call, *args)


def authorize(f):
    own(f, MROOT, EXT, "VoiceOperations", CORE+"Unauthorized")
    assert f.bus.request_name(OF, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == 1
    reply = f.mm(MROOT, EXT, "VoiceOperations")
    assert isinstance(reply, dbus.Struct) and reply == (1, 7)
    assert all(type(value) is dbus.UInt32 for value in reply)


def row(index, direction, phase, number=b""):
    return bytes([0, 0, index, direction, phase, 0, len(number), 0]) + number


def live(f, p, slot, modem):
    active = f.mm(modem, VOICE, "CreateCall", "a{sv}", {"number":NUMBER})
    start = Deferred(f, active, CALL, "Start")
    assert p.read(1, slot) == NUMBER.encode()
    p.ack()
    start.end()
    assert snapshot(f)[1][active] == (slot, 1, True)
    p.event(2, 0x0206, b"\x01" + row(1, 1, 1), seq=1, tag=0)
    wait(lambda:f.get(active, CALL, "State")==4)
    assert snapshot(f)[1][active] == (slot, 1, False)
    return active


def waiter(f, p, slot, modem, active):
    p.event(3, 0x0202, seq=2, tag=0)
    assert p.read(7, slot) == b""
    p.event(2, 0x0206, b"\x02"+row(1, 1, 1)+row(2, 0, 6, b"00000002"), seq=3, tag=0)
    wait(lambda:len(f.mm(modem, VOICE, "ListCalls")) == 2)
    waiting, = [x for x in f.mm(modem, VOICE, "ListCalls") if x!=active]
    assert f.get(waiting, CALL, "State") == 6 and f.get(waiting, CALL, "Direction") == 1
    assert snapshot(f)[1][waiting] == (slot, 1, False)
    return waiting


def trial(slot, release, mode="ok"):
    modem, other = (M1, M2) if slot==1 else (M2, M1)
    member = "HangupAndAccept" if release else "HoldAndAccept"
    with pair(voice=True) as (f,p,root):
        authorize(f)
        active = live(f,p,slot,modem)
        original = p.markers()
        assert len(original) == 1
        for key in ["", "a", "1,", "Ω", "1"*4097]:
            invoke(f,modem,active,"SendDtmf",key,fail="InvalidArgs")
        invoke(f,other,active,"SendDtmf","A",fail="WrongState")
        invoke(f,modem,active,"SendDtmf","A",generation=2,fail="WrongState")
        invoke(f,modem,active,"SendDtmf",dbus.ObjectPath(active),fail="InvalidArgs")
        invoke(f,modem,active,member,dbus.ObjectPath(active),fail="WrongState")
        p.quiet()
        if mode=="ok":
            request=invoke(f,modem,active,"SendDtmf","A#")
            for key in b"A#":
                assert p.read(8,slot)==bytes([2,8,3,1,key])
                assert p.read(8,slot)==bytes([2,8,3,2,0])
            request.end(([],))
            # The receiver can read the last datagram while its durable
            # journal entry still exists. Sync with the event loop first.
            assert snapshot(f)[1][active] == (slot,1,False)
            assert p.markers() == original
        waiting=waiter(f,p,slot,modem,active)
        invoke(f,modem,active,"SendDtmf","A",fail="WrongState")
        invoke(f,modem,waiting,member,dbus.ObjectPath(active),fail="WrongState")
        invoke(f,modem,active,member,dbus.String(waiting),fail="InvalidArgs")
        p.quiet()
        request=invoke(f,modem,active,member,dbus.ObjectPath(waiting))
        assert p.read(9,slot)==bytes([2 if release else 4,255])+bytes(83)
        assert len(p.markers())==2
        for path in [active,waiting]:
            assert snapshot(f)[1][path]==(slot,1,True)
        request.waiting()
        if mode=="swap":
            secondary(root,epoch=8,boundary=21)
            p.ack()
            request.end(CORE+"WrongState")
            assert not snapshot(f)[1]
            closed(f,p,2)
            return
        if mode=="unknown":
            p.ack(3)
            request.end(CORE+"Timeout")
            p.ack()
            assert f.mm(MROOT,EXT,"VoiceOperations")== (1,0)
            invoke(f,modem,active,member,dbus.ObjectPath(waiting),fail="InProgress")
            closed(f,p,2)
            return
        if mode=="refusal":
            p.ack(2)
            request.end(CORE+"Failed")
            assert p.read(7,slot)==b""
            assert snapshot(f)[1][active] == (slot,1,False)
            assert p.markers() == original
            p.quiet()
            return
        p.ack()
        request.end(([],))
        invoke(f,modem,active,member,dbus.ObjectPath(waiting),fail="InProgress")
        p.quiet()
        assert len(p.markers())==2
        rows=b"\x01" if release else b"\x02"+row(1,1,2)
        p.event(2,0x0206,rows+row(2,0,1,b"00000002"),seq=4,tag=0)
        wait(lambda:f.get(waiting,CALL,"State")==4)
        assert f.get(active,CALL,"State")== (7 if release else 5)
        for path in [active,waiting]:
            assert snapshot(f)[1][path]==(slot,1,False)
        invoke(f,modem,active,member,dbus.ObjectPath(waiting),fail="WrongState")
        p.quiet()
        assert [x[0] for x in p.log]==[1,8,8,8,8,7,9]
        if slot==1:
            closed(f,p,1 if release else 2)
        else:
            # Unsolicited empty inventories cannot release the survivor.
            p.event(2,0x0206,b"\x00",seq=5,tag=0)
            p.quiet()
            assert f.get(waiting,CALL,"State")==4 and p.markers()
            p.event(3,0x0205,b"\x00\x00\x02\x04",seq=6,tag=0)
            wait(lambda:f.get(waiting,CALL,"State")==7)
            if not release:
                assert p.read(7,slot)==b"" and p.markers()
                p.event(3,0x0205,b"\x00\x00\x01\x04",seq=7,tag=0)
                wait(lambda:f.get(active,CALL,"State")==7)
            wait(lambda:not p.markers())


def main():
    with pair() as (f,p,_):
        assert f.bus.request_name(OF,dbus.bus.NAME_FLAG_DO_NOT_QUEUE)==1
        own(f,MROOT,EXT,"VoiceOperations","org.freedesktop.DBus.Error.UnknownMethod")
        invoke(f,M1,M1,"SendDtmf","A",fail="Unsupported")
        p.quiet()
    for slot in [1,2]:
        for release in [False, True]:
            trial(slot,release)
        trial(slot,False,"unknown")
        trial(slot,True,"refusal")
    trial(2,False,"swap")
    print(json.dumps({"result":"OFFLINE_PASS","physical":"NOT_RUN","qemu":bool(SYSROOT),
                      "program":sha(PROGRAM),"pairs":4,"dtmf":8,"unknown":2,"refusal":2,
                      "swap":1,"retry":0},sort_keys=True))


if __name__=="__main__":
    main()
