"""Replay only synthetic File observations against unmodified Python methods.

Use the supplied development source path when testing an archive. The selected
functions see an in-memory implementation of os and a fake monotonic clock.
The native helper creates only local synthetic files in its private TMPDIR.
"""
import argparse
import ast
from collections import Counter
import hashlib
import ipaddress
from itertools import product
from pathlib import Path
import re
import stat
import subprocess
from types import SimpleNamespace
import sys

DEFAULT = Path(__file__).resolve().parents[2] / "modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py"
STATE = "pdn=5 stop=0 finished=0 blocked=0 error=0 registered=12 state=2 t_first=20 t_def=50 t_act=60 t_cfg=70 t_rs=7 t_ra=8 t_up=100\n"
LANE = "lane=0 phase=5 want=0 step=0 fail=0 switches=7\n"
ALIAS = "fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53\n"
DNS = "2001:db8::53\n"
IFACE = "fixture"
ALIAS_KEY = f"/sys/class/net/{IFACE}/ifalias"


def as_bytes(x):
    return x if isinstance(x, bytes) else x.encode()


def encode(x):
    return "-" if x is None else as_bytes(x).hex()


class Mock:
    O_RDONLY, O_CLOEXEC, O_NOFOLLOW, O_NONBLOCK = 1, 2, 4, 8
    O_WRONLY, O_CREAT, O_TRUNC = 16, 32, 64

    def __init__(self):
        self.data = {}
        self.mono = 0
        self.apn = None

    def raw(self, key):
        value = self.data.get(key)
        if value is None:
            raise FileNotFoundError
        return as_bytes(value)

    def text(self, key):
        return self.raw(key).decode()

    def open(self, name, flags, mode=None):
        assert name in ("choice.new", "dns")
        if flags & self.O_CREAT:
            self.data[name] = b""
        self.raw(name)
        return name

    def fstat(self, name):
        return SimpleNamespace(st_mode=stat.S_IFREG | 0o600)

    def read(self, name, n):
        return self.raw(name)[:n]

    def write(self, name, payload):
        self.data[name] = payload
        return len(payload)

    def replace(self, src, dest):
        self.data[dest] = self.data.pop(src)

    def fsync(self, name):
        assert name == "choice.new"

    def close(self, name):
        pass


def reference(source, mock):
    tree = ast.parse(source.read_bytes(), str(source))
    functions = {"data_choice", "data_owner", "_v4_epoch", "session_addresses", "dns64_resolvers"}
    classes = {"Modemd": {"_data_lane", "_fresh_primary_data", "_sim2_apn"},
               "Sim2Data": {"file_choice", "store"}}
    body = []
    for node in tree.body:
        if isinstance(node, ast.FunctionDef) and node.name in functions:
            body.append(node)
        if isinstance(node, ast.ClassDef) and node.name in classes:
            node.body = [f for f in node.body if isinstance(f, ast.FunctionDef)
                         and f.name in classes[node.name]]
            assert len(node.body) == len(classes[node.name])
            body.append(node)
    assert len(body) == len(functions) + len(classes)
    env = dict(
        re=re, ipaddress=ipaddress, stat=stat, os=mock, _read_text=mock.text,
        time=SimpleNamespace(monotonic_ns=lambda: mock.mono * 1_000_000),
        STATE="state", DATA_SIM_FILE="choice", DATA_LANE="lane", DNS64_FILE="dns",
        IFACE=IFACE, APN_TYPES={"ip": 2, "ipv6": 5, "ipv4v6": 6},
        apn_auto=lambda _: mock.apn,
    )
    exec(compile(ast.Module(body, []), str(source), "exec"), env)
    return SimpleNamespace(**env)


def slot(index):
    return str(index + 1) if index is not None else "0"


def read_case(ref, mock, choice=None, lane=LANE, state=STATE, alias=ALIAS, dns=DNS,
              mono=500, flags=16, removed=None):
    mock.mono = mono
    mock.data = {"lane": lane, "state": state, "dns": dns, "choice": choice, ALIAS_KEY: alias}
    args = ["R", *map(encode, [choice, lane, state, alias, dns]), str(mono), str(flags),
            "-" if removed is None else str(removed)]
    modem = ref.Modemd()
    modem._data_managed = bool(flags & 4)
    modem._data_removed_ms = removed
    modem.primary_missing = bool(flags & 8)
    modem.sim_prev = "READY" if flags & 16 else None
    parsed = modem._data_lane()
    if lane is not None and not parsed:
        return [*args, "invalid"]
    fields = {k: int(v, 0) for k, v in (w.split("=") for w in state.split())}
    available = fields.get("pdn") == 5 and alias is not None
    session = "-"
    if available:
        v6, v4 = ref.session_addresses()
        session = "/".join((v6 or "", v4["address"] if v4 else "",
                            ",".join(v4["dns"]) if v4 else ""))
    parts = "-"
    if parsed:
        parts = ",".join([slot(parsed["lane"]), *(str(parsed[k]) for k in ("phase", "want", "step", "fail", "switches"))])
    result = "|".join((parts, slot(ref.data_choice()), ref.Sim2Data.file_choice() or "0",
                       slot(ref.data_owner(parsed)), str(int(not flags & 1)), str(int(not flags & 2)),
                       session, ",".join(ref.dns64_resolvers()),
                       str(int(available and modem._fresh_primary_data(fields)))))
    return [*args, result]


def cases(ref, mock):
    choices = [None, "", b"\xff", "1", "2", " 2\r\n", "3", "12"]
    lanes = [None, LANE, LANE.replace("lane=0", "lane=1"), LANE.replace("lane=0", "lane=2"),
             LANE.replace("want=0", "want=1"), LANE.replace("phase=5", "phase=4"),
             LANE.replace("step=0", "step=3"), LANE.replace("fail=0", "fail=123"),
             LANE.replace("switches=7", "switches=9999999999"),
             LANE.replace("lane=0", "lane=0 lane=1"), LANE.replace("fail=0", "fail=foo"),
             LANE.replace("switches=7", "switches=10000000000")]
    for choice, lane, flags in product(choices, lanes, range(16, 20)):
        yield read_case(ref, mock, choice=choice, lane=lane, flags=flags)
    # Keep one LF at the end and vary line breaks inside a single state read.
    n084 = ("stop=0 finished=0 error=0 blocked=0 t_first=20\n"
            "d17q_v=1 d17d_v=1 d17e_run=20000000 d17d_run=20000000\n"
            "registered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n"
            "call=0xabc fs_total=18446744073709551615\n"
            "pdn=5 t_def=50 t_act=60 t_cfg=70 t_rs=7 t_ra=8 t_up=100\n")
    for record, pdn, mono, removed in product(
            [n084, STATE.replace(" ", "\n")], [0, 3, 5], [122, 123, 500], [None, 69, 70]):
        yield read_case(ref, mock, state=record.replace("pdn=5", f"pdn={pdn}"),
                        mono=mono, removed=removed)
    for field, numeric in [
        ("t_first", [0, 1, 21]), ("t_def", [8, 9, 60]), ("t_act", [50, 51, 70]),
        ("t_cfg", [60, 100]), ("t_up", [70, 71, 8069, 8070]),
        ("t_rs", [0, 8, 50]), ("t_ra", [0, 7, 51]), ("registered", [0]),
        ("state", [1, 2, 6]), ("pdn", [0, 3, 5]), ("stop", [1]), ("finished", [1]),
        ("error", [1]), ("blocked", [1]),
    ]:
        for value, removed in product(numeric, [None, 69, 70]):
            row = re.sub(rf"\b{field}=\d+", f"{field}={value}", STATE)
            yield read_case(ref, mock, state=row, removed=removed, mono=9000)
    for mono, flags, removed in product([119, 120, 121, 122, 123, 2**32-1, 2**32],
                                        [0, 4, 8, 16, 20, 24], [None, 69, 70]):
        yield read_case(ref, mock, mono=mono, flags=flags, removed=removed)
    aliases = [None, "", "\n", "fixture ::\n", "fixture 2001:db8::1\n", ALIAS,
               "fixture :: v4=192.0.2.1 dns4=192.0.2.53,0.0.0.0,192.0.2.54\n",
               ALIAS.replace(" v4=", " extra=x v4="), ALIAS.replace("192.0.2.1", "0.0.0.0")]
    resolvers = [None, "", DNS, "2001:db8::53\r\n2001:db8::54\r\n", DNS*2,
                 "2001:db8::1\n::1", "::", "::1", "fe80::1", "::ffff:c000:201",
                 "ff02::1", "invalid", "x"*257, b"\xff"]
    for alias, dns in product(aliases, resolvers):
        yield read_case(ref, mock, alias=alias, dns=dns)
    for initial, selected in product(choices, ["1", "2"]):
        mock.data = {"choice": initial}
        assert ref.Sim2Data.store(selected)
        yield ["S", encode(initial), selected, encode(mock.data["choice"])]
    yield ["W", "1", "0", "", "", "", encode("0")]
    modem = ref.Modemd()
    modem.sim2 = SimpleNamespace(profile=SimpleNamespace(home="00101"))
    for kind, name, user, password in product(
        [2, 5, 6, 9], ["", "fixture", "f"*99, "f"*100, "bad value"], ["", "u"], ["", "p"]
    ):
        mock.apn = (kind, name, user, password)
        yield ["W", "2", str(kind), encode(name), encode(user), encode(password), encode(modem._sim2_apn())]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT)
    parser.add_argument("program", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    mock = Mock()
    all_cases = list(cases(reference(args.source, mock), mock))
    payload = "".join("\t".join(case) + "\n" for case in all_cases)
    result = subprocess.run(args.program, input=payload, text=True, capture_output=True)
    if result.returncode:
        sys.exit(f"helper failed with exit {result.returncode} after {len(result.stdout.splitlines())} cases")
    verdicts = result.stdout.splitlines()
    assert len(verdicts) == len(all_cases)
    for i, verdict in enumerate(verdicts):
        if verdict != "1":
            sys.exit(f"mismatch at synthetic case {i} in group {all_cases[i][0]}")
    print("python_source_sha256", hashlib.sha256(args.source.read_bytes()).hexdigest())
    print("corpus_sha256", hashlib.sha256(payload.encode()).hexdigest())
    print("results_sha256", hashlib.sha256(result.stdout.encode()).hexdigest())
    print("OFFLINE_PASS", len(verdicts), dict(Counter(case[0] for case in all_cases)))


if __name__ == "__main__":
    main()
