"""Run unmodified oFono 2.19 test clients exclusively on an ephemeral bus."""
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile

from private_fixture import fixture, MROOT, VOICE, MSG, CALL, SMS

ARCHIVE_SHA256 = "d554525ad2db1ccd2fe3ed733e437d76997e7f443c085b87e6be1fded020bc8f"
TARGETS = {"list-modems", "list-calls", "list-messages", "dial-number", "send-sms",
           "answer-calls", "hangup-call"}
RECIPIENT = "00000001"


def clients(archive, *, ussd=False, settings=False):
    with archive.open("rb") as source:
        payload = source.read(8 * 1024 * 1024)
        if source.read(1):
            raise RuntimeError("unexpected archive size")
    if hashlib.sha256(payload).hexdigest() != ARCHIVE_SHA256:
        raise RuntimeError("oFono archive hash mismatch")
    with tarfile.open(fileobj=io.BytesIO(payload), mode="r:xz") as bundle:
        scripts = {}
        names=TARGETS | ({"initiate-ussd","send-ussd","cancel-ussd"} if ussd else set())
        if settings:
            names |= {"enable-modem", "online-modem", "list-operators"}
        for name in sorted(names):
            member = bundle.getmember(f"ofono-2.19/test/{name}")
            if not member.isfile() or member.size > 65536:
                raise RuntimeError("invalid test client")
            scripts[name] = bundle.extractfile(member).read()
        return scripts


def run(scripts):
    passed = []
    with fixture() as f:
        def command(name, *args):
            if f.environment.get("DBUS_SYSTEM_BUS_ADDRESS") != f.address or not f.address.startswith("unix:path=/tmp/a22x-v5-bus-"):
                raise RuntimeError("dedicated test bus required")
            process = subprocess.run([sys.executable, "-I", "-B", "-", *args],
                                     input=scripts[name], env=f.environment, capture_output=True, timeout=8)
            if process.returncode:
                raise RuntimeError(f"{name} exited {process.returncode}: {process.stderr.decode().splitlines()[-1:]}")
            passed.append(name)
            return process.stdout.decode()

        f.line(1,8,"home")
        f.line(2,14,"roaming")
        output = command("list-modems")
        assert "Status = registered" in output and "Status = roaming" in output
        radios = [line.split()[1] for line in output.splitlines() if line.startswith("[ /")]
        assert len(radios) == 2 and len(set(radios)) == 2
        lines = dict(f.of("/", "Manager", "GetModems"))
        for slot,generation,mm_path in [(1,8,MROOT+"/Modem/42"), (2,14,MROOT+"/Modem/17")]:
            radio, = [name for name, props in lines.items() if props["Name"].endswith(str(slot))]
            assert radio in radios
            f.expect(slot,generation,"dial")
            dialed = command("dial-number",radio,RECIPIENT).splitlines()[-1]
            assert dialed.startswith(radio+"/voicecall")
            assert dialed in command("list-calls")
            call, = f.mm(mm_path,VOICE,"ListCalls")
            assert f.get(call,CALL,"State") == 1
            f.expect(slot,generation,"hangup")
            command("hangup-call",dialed)
            assert f.get(call,CALL,"State") == 7
            assert dialed not in command("list-calls")
            f.mm(mm_path,VOICE,"DeleteCall","o",call)

            incoming = f.test("IncomingCall","ytts",slot,generation,1,RECIPIENT)
            f.expect(slot,generation,"answer")
            assert "incoming" in command("answer-calls")
            assert f.get(incoming,CALL,"State") == 4
            f.test("Progress","os",incoming,"ended")
            f.mm(mm_path,VOICE,"DeleteCall","o",incoming)

            f.expect(slot,generation,"send","pending")
            queued = command("send-sms",radio,RECIPIENT,"test","0").splitlines()[-1]
            assert queued.startswith(radio+"/message_")
            listed = command("list-messages")
            assert queued in listed and "State = pending" in listed
            sms, = f.mm(mm_path,MSG,"List")
            assert f.get(sms,SMS,"State") == 4
            _,serial = f.test("Stats")
            f.test("Resolve","ts",serial,"ok" if slot==1 else "reject")
            assert queued not in command("list-messages")
            assert f.get(sms,SMS,"State") == (5 if slot==1 else 0)
            assert f.get(sms,SMS,"PduType") == 2
            changed = [data[1] for path,interface,member,_,data in f.take()
                       if path == queued and interface == "org.ofono.Message" and member == "PropertyChanged"]
            assert changed == ["sent" if slot==1 else "failed"]
        assert f.test("Stats") == (8,0)
    return dict(result="OFFLINE_PASS",source="oFono 2.19",archive_sha256=ARCHIVE_SHA256,
                clients=sorted(set(passed)),invocations=len(passed),slots=2,physical="NOT_RUN")


if __name__ == "__main__":
    if len(sys.argv) != 2 or not __debug__:
        raise SystemExit("use python3 -B tests/ofono_client.py PATH/TO/ofono-2.19.tar.xz")
    print(json.dumps(run(clients(Path(sys.argv[1]))), sort_keys=True))
