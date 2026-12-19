# SPDX-License-Identifier: GPL-2.0-or-later
"""Systemd lifecycle with a transport-free ARM64 owner in a disposable RAM guest."""
from pathlib import Path
import fcntl
import hashlib
import os
import subprocess
import sys
import time

if Path(__file__) != Path("/lab/portable/tests/mm_inbox_guest.py"):
    raise SystemExit("disposable guest required")
sys.path.insert(0, "/lab/portable/tests")
import mm_guest as g  # Enforces model, architecture, root, RAM, namespace and synthetic marker.
from mm_guest import LAB, LOCK, SELECTED, ROOT, MEDIA, p, rt, put
import exec_selector as handoff

GUESTS = {
    "784febe6265e48e7326cfd01ebda63d52f6dc15e1fefae4e4d4be337604e0110":
        ("36898722d7742d4e90cddc0d25fcf69bb8ab1d86",
         "21d2d8adde0a579b21735ca52fde41b0619ec0acceb9efcd7751f9cbec285a2c", p.MM_INBOX),
    "ee9e4951bda3b31c23a2d018d7b0de764eb3b1d0d3dcd483752d65552c8a8636":
        ("fbdcf5511c9f92deb242696d081cc8149668240f",
         "b7f669cb1806747859dcc96aaa2ab6b0f38cde770bdd58d157f176194307f0e5", p.MM_DATA),
    "29431df96b4508fd817a753b539eea66a1825b29f3c5ca9be0e7a48782b88cb2":
        ("5d991a3ef69949123add7ce7e484485dda19be80",
         "34b5249885bc12be9c9444dfa6658a3182d72a385eea3964702c73ff4fff2a65", p.MM_RADIO),
    "51182d501cabe05f01d4a9fb66b740d7cba31f7b54678f5dd9b55e5699e5142c":
        ("8d98f5ecdb9fc3fc99f5dce8f43f35f622583d7a",
         "d9a067161a8ead5d72c769db870edf98f0ab9ffda542fc56160e2a35f5970537", p.MM_USSD),
}
PIN = p.digest((LAB / "guest-elf").read_bytes())
GUEST = (PIN, *GUESTS[PIN])
DATA = GUEST[-1] in p.MM_DATA_VERSIONS
SELECTOR = "67c2f1502292b44f42f54e489949b26e5346d1824f480663157bbe3a08403598"
AUDIO = {
    p.VOICE: "cc4e67738ec69cee6fdadc6547e018004eee7fdd236897a2ce8e050fee476106",
    p.BRIDGE: "ddf9f3e4f692ada2616157c7929f1bb1e12e53892c29560b4fcab6f30f869a1e",
    p.HFP_SELECT: "bb27fb5cf838b73e383403738dc5d48073a5b79be4b82c86e3b605ee26748b5c",
}
WRITER = Path("/run/a22x-sms-writer.lock")
REPORT = LAB / "legacy.pid"
UAPI = "a22x-uapi.service"
LEGACY = b"""#!/bin/sh
set -eu
test "$(cat /lab/mm-only)" = 'Single disposable manager test'
echo "$$" > /lab/legacy.pid
exec /usr/bin/sleep 600
"""


def start_once(index, manager):
    """Wait for one exact PID 1 job across all three ordered units.

    An outer 100 s systemctl budget could expire before the end of the last
    phase even when each dependency was within its own systemd budget.
    No timeout here authorizes a second StartUnit or changes a service timeout.
    """
    assert not g.call("NameHasOwner", rt.MM)
    service = "org.freedesktop.systemd1"
    peer = g.call("GetNameOwner", service)
    assert peer.startswith(":") and g.call("GetConnectionUnixProcessID", peer) == 1
    path = "/org/freedesktop/systemd1"
    interface = service + ".Manager"
    units = (UAPI, rt.STORE_UNIT, g.MM)
    loop = g.GLib.MainLoop()
    results = []
    started = time.monotonic_ns()

    def call(method, params=None, reply="()"):
        return g.BUS.call_sync(peer, path, interface, method, params,
                               g.GLib.VariantType.new(reply), g.Gio.DBusCallFlags.NO_AUTO_START,
                               15000, None).unpack()

    def removed(bus, sender, obj, iface, signal, data):
        serial, job, name, status = data.unpack()
        if name in units:
            elapsed = (time.monotonic_ns() - started) // 1_000_000
            results.append((name, job, status))
            print("INBOX_JOB", index, name, serial, status, elapsed, flush=True)
            if name == g.MM:
                loop.quit()

    def expired():
        print("INBOX_UNCERTAIN_NO_RETRY", index, flush=True)
        loop.quit()
        return g.GLib.SOURCE_REMOVE

    subscription = g.BUS.signal_subscribe(peer, interface, "JobRemoved", path, None,
                                          g.Gio.DBusSignalFlags.NONE, removed)
    try:
        call("Subscribe")
        try:
            timer = g.GLib.timeout_source_new_seconds(330)
            timer.set_callback(lambda *_: expired())
            timer.attach(loop.get_context())
            try:
                requested, = call("StartUnit", g.GLib.Variant("(ss)", (g.MM, "fail")), "(o)")
                print("INBOX_START_ONCE", index, requested, flush=True)
                loop.run()
            finally:
                timer.destroy()
        finally:
            call("Unsubscribe")
    finally:
        g.BUS.signal_unsubscribe(subscription)
    assert tuple(row[0] for row in results) == units, results
    assert results[-1] == (g.MM, requested, "done") and results[0][2] == "done", results
    assert results[1][2] in (("skipped", "done") if manager else ("done",)), results
    assert g.call("GetNameOwner", service) == peer


def admission(root, action, preference=None):
    boot = bytes.fromhex((LAB / "boot-pin").read_text())
    return handoff.admission(root, action, 14, boot, preference,
                             *(hashlib.sha256(MEDIA[name]).digest() for name in p.MEDIA))


def select():
    assert os.getppid() == 1 and not SELECTED.exists() and not LOCK.exists()
    request = p.read(ROOT, rt.PREFERENCE, owner=0, limit=1024)
    options = rt.preference(request)
    rt.mm_ready(ROOT, 0, inbox=True)
    rt.kick_layout(ROOT, 0)
    assert not rt.native_layout(ROOT, 0)
    rt.native_idle(ROOT, 0)
    rt.mm_idle(ROOT, 0)
    rt.check_names(options)
    rt.store_inactive()
    job, = rt.unit_fields(rt.STORE_UNIT, "Job")
    assert job and job != "0", job
    put(LAB / "queued", job.encode())
    fd = os.open(ROOT, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    record = admission(fd, "select", hashlib.sha256(request).digest())
    handoff.exec_checked(LAB / "a22x-selector", bytes.fromhex(SELECTOR), "select", fd, record)


def verify():
    boot = (LAB / "boot-pin").read_text()
    receipt = rt.verify_snapshot(SELECTED, 0, MEDIA, boot_pin=boot)
    fd = os.open(ROOT, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    proof = handoff.readonly_record(admission(fd, "verify"))
    try:
        result = subprocess.run([LAB / "a22x-selector", "verify", str(fd), str(proof)],
                                pass_fds=(fd, proof), capture_output=True, timeout=30)
        assert result.returncode == 0 and not result.stderr, result.stderr
        assert result.stdout == p.canonical(receipt)
    finally:
        os.close(fd)
        os.close(proof)
    assert LOCK.read_text() == p.digest(result.stdout)
    return receipt


def writer_lock(held):
    with WRITER.open("r+b") as lock:
        st = os.fstat(lock.fileno())
        assert st.st_uid == st.st_size == 0 and st.st_nlink == 1 and st.st_mode & 0o7777 == 0o600
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            assert held
        else:
            assert not held


def during(pid, manager):
    assert (LAB / "queued").stat().st_size
    receipt = verify()
    assert receipt["source"] == ("package" if manager else "boot")
    assert receipt.get("mm_inbox_native", False) is manager
    assert (SELECTED / rt.INBOX_MARKER).exists() is manager
    assert (SELECTED / rt.MM_MARKER).exists() is manager
    data = manager and DATA
    assert receipt.get("mm_data_native", False) is data
    assert (SELECTED / rt.DATA_MARKER).exists() is data
    assert set(os.listdir("/sys/class/net")) == {"lo"}
    assert not g.call("NameHasOwner", "org.freedesktop.NetworkManager")
    if data:
        assert (SELECTED / rt.DATA_MARKER).read_bytes() == b"1\n"
        print("INBOX_DATA_EXPLICIT no_nm=1 only_lo=1", flush=True)
    if manager:
        rt.store_skipped()
        assert not REPORT.exists()
        assert p.digest(Path(f"/proc/{pid}/exe").read_bytes()) == GUEST[0]
        holder = pid
    else:
        for _ in range(50):
            if REPORT.exists() and REPORT.stat().st_size:
                break
            time.sleep(0.1)
        holder = int(REPORT.read_text())
        assert rt.unit_fields(rt.STORE_UNIT, "ActiveState", "MainPID", "NRestarts") == (
            "active", str(holder), "0")
        assert Path(f"/proc/{holder}/exe").samefile("/usr/bin/sleep")
    assert any(fd.samefile(WRITER) for fd in Path(f"/proc/{holder}/fd").iterdir()
               if fd.exists())
    writer_lock(True)
    print("INBOX_HELD", "native" if manager else "legacy", "queued=1 pid_proof=1", flush=True)


def exercise(index, choice, *, manager):
    put(ROOT / rt.PREFERENCE, p.canonical(choice), 0o600)
    g.owner(manager=manager, store_check=rt.store_skipped,
            start=lambda: start_once(index, manager),
            during=lambda pid: during(pid, manager))
    subprocess.run(["/usr/bin/systemctl", "--system", "--no-ask-password", "stop",
                    rt.STORE_UNIT, UAPI], check=True, timeout=40)
    rt.store_inactive()
    assert rt.unit_fields(rt.STORE_UNIT, "NRestarts") == ("0",)
    writer_lock(False)
    receipt = LOCK.read_bytes()
    archive = SELECTED.parent / f"inbox-fixture-{index}"
    archive.mkdir(mode=0o700)
    for path in (LOCK, SELECTED, LAB / "queued", ROOT / rt.PREFERENCE):
        # /lab and /run are different mounts.
        path.rename((archive if path in (LOCK, SELECTED) else LAB) / f"{index}-{path.name}")
    if not manager:
        REPORT.rename(LAB / f"{index}-legacy.pid")
    print("INBOX_RELEASED", index, "restart=0", flush=True)
    return receipt


def run():
    assert sys.argv[1:] == [] and not os.path.lexists(WRITER)
    files = {"lib/a22x-modem/sms_store.sh": LEGACY}
    for path, digest in AUDIO.items():
        files[path] = (LAB / Path(path).name).read_bytes()
        assert p.digest(files[path]) == digest
    assert p.digest((LAB / "a22x-selector").read_bytes()) == SELECTOR
    assert p.digest((LAB / "a22x-sms-writer").read_bytes()) == rt.WRITER_SHA256
    put(ROOT / ".a22x-selector-fixture", b"synthetic-selector-mm-v2\n", 0o600)
    boot, package, component = g.setup(fixtures=files, inbox=GUEST)
    put(LAB / "boot-pin", boot.encode())
    previous = {"source": "boot", "ofono": False, "mode": "standalone"}
    native = {**previous, "source": "package", "manifest_sha256": package, "fallback": "refuse",
              "mm_native_sha256": component, "mm_inbox_native": True}
    if DATA:
        native["mm_data_native"] = True
    before = exercise(0, previous, manager=False)
    assert exercise(1, native, manager=True) != before
    assert exercise(2, previous, manager=False) == before
    print("MM_INBOX_GUEST_OFFLINE_PASS rollback=python writer=legacy restart=0 physical=NOT_RUN", flush=True)


if __name__ == "__main__":
    if sys.argv[1:] == ["--select"]:
        select()
    else:
        run()
