"""D's isolated aarch64 virt guest only. Never run this fixture on a device.

The guest launcher has already mounted a new empty tmpfs for synthetic
inputs. The test owns only its newly created directory and files.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess

HERE = Path("/lab/native")
BASE = Path("/sys/kernel/debug")
PROGRAM = HERE/"a22x-observe"
RUN = 41333789012
START = RUN//1_000_000
STATE = (f"stop=0 finished=0 error=0 blocked=0 t_first={START}\n"
         f"d17d_v=1 d17q_v=1 d17e_run={RUN} d17d_run={RUN}\n"
         "call=0x0 rsrp=-113 d17c_ready=1 d17c_uncertain=0\n").encode()
ROW = (f"version=2 run_ns={RUN} channel=195 boundary=9 card_event=9 cs_event=16 ps_event=19 "
       "epoch=5 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n").encode()


def guest_only():
    if (not __debug__ or Path(__file__).resolve().parent!=HERE or
            platform.machine()!="aarch64" or os.getuid()!=0 or os.geteuid()!=0):
        raise SystemExit("test guest required")
    model = Path("/proc/device-tree/model").read_bytes().rstrip(b"\0")
    if (model!=b"linux,dummy-virt" or Path("/sys/module/a22x_ccci_runtime_probe").exists()
            or Path("/run/a22x").exists()):
        raise SystemExit("unqualified guest")
    # Refuse even a valid guest if the directory is real debugfs.
    entries = [line.split(" - ",1)[1].split()[0]
               for line in Path("/proc/self/mountinfo").read_text().splitlines()
               if line.split()[4] == str(BASE)]
    if entries!=["tmpfs"] or BASE.resolve()!=BASE or any(BASE.iterdir()):
        raise SystemExit("fresh guest tmpfs required")


def main():
    guest_only()
    root = BASE/"a22x_sms"
    root.mkdir(mode=0o700,exist_ok=False)
    state,slot = [os.open(root/name,os.O_WRONLY|os.O_NOFOLLOW|os.O_CREAT|os.O_EXCL,0o400)
                  for name in ("state","sim2_v2")]
    def exercise(raw=STATE,row=ROW,start=START,count=1,error=None):
        for fd,value in ((state,raw),(slot,row)):
            os.ftruncate(fd,0)
            assert os.pwrite(fd,value,0)==len(value)
        command = [PROGRAM,"--n084","--startup-ms",str(start),"--samples",str(count),"--interval-ms","250"]
        result = subprocess.run(command,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=30)
        for data in (result.stdout,result.stderr):
            assert b"run_ns=" not in data and b"status=" not in data and b"t_first=" not in data
        if error is not None:
            assert not result.stdout and result.returncode!=0
            assert json.loads(result.stderr)["error"]==error
            return
        assert result.returncode==0 and not result.stderr
        summary = json.loads(result.stdout)
        assert summary["result"]=="OBSERVED" and summary["sample_only"]
        assert summary["samples"]==count and summary["state_reads"]==3*count
        assert summary["sim2_reads"]==2*count and summary["same_run"]
        assert summary["mm_registration"]==5 and summary["access_technologies"]==16384
        assert summary["prerequisite"]=="ps" and summary["changes"]==0
        assert summary["process_cpu_ns"]>=summary["sampling_cpu_ns"]>0
        return summary
    try:
        sample = exercise(count=3)
        exercise(start=START+1,error="Health(Generation)")
        exercise(raw=STATE.replace(b"blocked=0",b"blocked=1"),error="Health(Unhealthy)")
        exercise(raw=STATE+b"stop=0\n",error="Health(State)")
        exercise(row=ROW.replace(b"channel=195",b"channel=193"),error="Health(Record)")
        exercise(row=ROW.replace(str(RUN).encode(),str(RUN+1).encode()),error="Health(Generation)")
        exercise(row=ROW+b"x"*512,error="Oversize")
        exercise(raw=b"x"*8193,error="Oversize")
        exercise(count=32,error="Usage")
        digest = hashlib.sha256(PROGRAM.read_bytes()).hexdigest()
        print("A22X_PASSIVE",json.dumps(dict(status="OFFLINE_PASS",arch=platform.machine(),
              sha256=digest,kernel=platform.release(),positive=1,negative=8,
              sample=sample,physical="NOT_RUN"),sort_keys=True),flush=True)
    finally:
        os.close(state)
        os.close(slot)


if __name__=="__main__":
    main()
