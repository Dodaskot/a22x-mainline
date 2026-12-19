"""Static template checks plus systemd-analyze verify in an empty scratch root."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


UNIT = "a22x-ofono-native.service"
TEMPLATE = Path(__file__).resolve().parents[1] / "integration" / (UNIT + ".in")
PROGRAM = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner"
EXEC = PROGRAM + " --service --bus-socket /run/dbus/system_bus_socket"


def check():
    source = TEMPLATE.read_text()
    rows = [line.strip() for line in source.splitlines() if line.strip() and not line.startswith("#")]
    assert [row for row in rows if row.startswith("[")] == ["[Unit]", "[Service]"]
    assert hashlib.sha256(TEMPLATE.read_bytes()).hexdigest()=="a7e3f9d1ed89380321acb77e8384a6acbf090a567cd88f0fa39db82633bb5641"
    assert [row for row in rows if row.startswith("Exec")] == [
        "ExecStart=" + EXEC,
        "ExecStartPost=/usr/bin/python3 -IB /run/a22x/libexec/a22x-ofono-ready.py ${MAINPID}"]
    assert not any(row.startswith("BusName=") for row in rows)
    assert [row for row in rows if row.startswith("Condition")] == [
        "ConditionPathExists=/run/a22x-selected/ofono.enabled",
        "ConditionPathExists=/run/a22x-selected/ofono.native",
        "ConditionPathExists=/run/a22x-ofono-native/prepared.v1",
        "ConditionPathExists=!/var/lib/a22x-ofono-native/active.v1"]
    for field in ("User=root", "Group=root", "Type=exec", "Restart=no",
                  "Requisite=dbus.service a22x-modemd.service", "After=dbus.service a22x-modemd.service",
                  "ProtectSystem=strict", "NoNewPrivileges=yes", "RestrictAddressFamilies=AF_UNIX",
                  "ReadWritePaths=/run/a22x-ofono-native /var/lib/a22x-ofono-native"):
        assert [x for x in rows if x.startswith(field.split("=")[0] + "=")] == [field]
    for key in ("Requires", "Wants", "Conflicts", "BindsTo", "PartOf", "OnFailure", "OnSuccess",
                "WantedBy", "RequiredBy", "Alias", "EnvironmentFile", "Environment"):
        assert not any(row.startswith(key + "=") for row in rows)

    with tempfile.TemporaryDirectory(dir="/tmp", prefix="a22x-unit-") as directory:
        root = Path(directory)
        units = root / "etc/systemd/system"
        units.mkdir(parents=True)
        for name in ("basic.target", "sysinit.target", "shutdown.target", "sockets.target"):
            (units / name).write_text("[Unit]\nDescription=Synthetic\nDefaultDependencies=no\n")
        for name in ("dbus.service", "a22x-modemd.service"):
            (units / name).write_text("[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/false\n")
        (units / "dbus.socket").write_text(
            "[Unit]\nDefaultDependencies=no\n[Socket]\nListenStream=/run/dbus/system_bus_socket\n")
        (units / UNIT).write_text(source)
        # Include the disabled-by-selection Python unit in the load graph.
        # A second BusName=org.ofono would collide before conditions ran.
        stable = "a22x-ofono.service"
        (units / stable).write_text(
            "[Unit]\nConditionPathExists=!/run/a22x-selected/ofono.native\n"
            "[Service]\nType=dbus\nBusName=org.ofono\nExecStart=/bin/false\n")
        for stub in (PROGRAM, "/bin/false", "/usr/bin/python3"):
            path = root / stub.lstrip("/")
            path.parent.mkdir(parents=True)
            # A regular placeholder, never executed by the verifier.
            with open(path, "xb", opener=lambda name, flags: os.open(name, flags, 0o700)):
                pass
        result = subprocess.run(
            ["systemd-analyze", "verify", "--man=no", "--generators=no", "--root=" + directory, UNIT, stable],
            env={"PATH": os.defpath, "LANG": "C", "SYSTEMD_LOG_TARGET": "console",
                 "DBUS_SYSTEM_BUS_ADDRESS": "unix:path=" + directory + "/absent",
                 "DBUS_SESSION_BUS_ADDRESS": "unix:path=" + directory + "/absent"},
            timeout=10, capture_output=True, text=True)
        assert not result.returncode and not result.stderr.strip(), result
    return dict(result="OFFLINE_PASS", template=hashlib.sha256(TEMPLATE.read_bytes()).hexdigest(),
                verifier="systemd-analyze verify", manager="NOT_RUN", host_install=False)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    print(json.dumps(check(), sort_keys=True))
