"""Exercise the real monotonic 30 second submission deadline on a private bus."""
import hashlib
import json
import subprocess
import time

from private_fixture import MM, MROOT, MSG, PROGRAM, SMS, fixture


def main():
    if not __debug__:
        raise SystemExit("use Python without -O")
    digest = hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
    with fixture() as f:
        f.line(1,8,"home")
        lines = f.get(MROOT,"org.a22x.Telephony1","Lines")
        modem, = lines
        sms = f.mm(modem,MSG,"Create","a{sv}",{"number":"00000001","text":"test"})
        f.expect(1,8,"send","pending")
        start = time.monotonic()
        result = subprocess.run(["mmcli","--test-session","--timeout=45","-s",sms,"--send"],
                                capture_output=True,text=True,env=f.environment,timeout=50)
        elapsed = time.monotonic()-start
        assert 29.99 <= elapsed < 44
        assert result.returncode != 0 and MM+".Error.Core.Timeout" in result.stderr
        assert f.get(sms,SMS,"State")==0 and f.get(sms,SMS,"DeliveryState")==0x100
        requests,serial = f.test("Stats")
        assert requests==1 and serial
        assert (f.socket.parent/"transaction.v1").is_file()
        f.test("Resolve","ts",serial,"ok")
        assert f.get(sms,SMS,"State")==5 and f.test("Stats")== (1,0)
        assert not (f.socket.parent/"transaction.v1").exists()
    assert hashlib.sha256(PROGRAM.read_bytes()).hexdigest() == digest
    print(json.dumps(dict(result="OFFLINE_PASS",seconds=round(elapsed,3),submissions=1,
                          late_receipt=True,physical="NOT_RUN",elf_sha256=digest),sort_keys=True))


if __name__=="__main__":
    main()
