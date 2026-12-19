"""Golden decisions from the original Python code with synthetic profiles only.

The Python profile format has no interface pin. The native side adds the exact
matching port. Crossed/missing ports are tested as a separate intentional rule.
"""
from pathlib import Path
import runpy

fixture = runpy.run_path(str(Path(__file__).resolve().parents[2] /
                             "profile-policy/tests/differential.py"))
ref = fixture["ref"]
base = fixture["P"]
owner = fixture["OWNER"]
devices = ("a22x-modem", "a22x-slot2")
home = "00101"


def online(rows, device, roaming, drift):
    """Feed the original asynchronous reader one fake return per callback."""
    bus, result = fixture["FakeBus"](), []
    reader = ref.ReadSettings(bus, None, lambda: 0, lambda _, value: result.append(value))
    reader.start(device, home, roaming)
    calls = passes = 0
    while bus.pending:
        target, method, path, callback = bus.pending
        bus.pending = None
        calls += 1
        if method == "GetNameOwner":
            value = owner
        elif method == "ListConnections":
            assert target == owner
            passes += 1
            value = list(reversed(rows))
        else:
            assert target == owner and method == "GetSettings"
            value = rows[path]
            if drift and passes == 2 and path == base + "2":
                value = dict(value, extra={"synthetic": True})
        callback(bus, value)
    assert reader.closed and len(result) == 1
    return calls, int(result[0] is not None)


def generate(slot, flags):
    def bit(i):
        return bool(flags & (1 << i))

    device = devices[slot]
    managed = bit(0)
    roaming = bit(1)
    g = {
        "device-id": device,
        "home-only": bit(2),
        "auto-config": not bit(4),
        "initial-eps-bearer-configure": bit(7),
    }
    if bit(8):
        g["sim-operator-id"] = "00102"
    elif not managed:
        g["sim-operator-id"] = home
    v = {
        "connection": {"type": "gsm", "autoconnect": bit(3)},
        "gsm": g,
        "user": {"data": {ref.MARKER: ref.VALUE} if managed else {}},
        "ipv4": {"method": "auto", "never-default": bit(5)},
        "ipv6": {"method": "manual" if bit(6) else "auto"},
    }
    peer = dict(v, gsm=dict(g, **{"device-id": devices[1 - slot]}))
    rows = {base + "1": v, base + "2": peer}
    if bit(10):
        rows[base + "3"] = v
    kind, _ = ref.prefer(rows, device, home=home, roaming=roaming,
                         active=base + "1" if bit(9) else None)
    accepted = ref.accepted(rows, device, home, roaming)
    calls, allowed = online(rows, device, roaming, bit(11))
    print(int(ref.marked(v)), int(ref.auto(v, device)), kind,
          int(accepted is not None), calls, allowed)


for slot in range(2):
    for flags in range(4096):
        generate(slot, flags)
