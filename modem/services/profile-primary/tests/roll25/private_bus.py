"""Supply only an explicitly scoped, non-activating local Unix endpoint."""
from pathlib import Path
import os
import subprocess as sp
import sys
import tempfile

root = Path(os.environ["TMPDIR"]).resolve()
assert str(root).startswith("/home/") and root.name == "tmp"
with tempfile.TemporaryDirectory(dir=root, prefix="", suffix="") as directory:
    path = Path(directory)
    sock = path / "s"
    if len(os.fsencode(sock)) > 96:
        sock = root / ("b" + path.name[:5])
    assert not sock.exists() and len(os.fsencode(sock)) <= 96
    address = f"unix:path={sock}"
    conf = path / "fixture.conf"
    conf.write_text(f"""<busconfig>
  <type>session</type><listen>{address}</listen>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus" send_member="Hello"/>
    <allow receive_sender="org.freedesktop.DBus"/>
  </policy>
</busconfig>""")
    env = {k:v for k,v in os.environ.items() if not k.startswith("DBUS_")}
    env["ROLL25_TEST_SOCKET"] = str(sock)
    p = sp.Popen(["dbus-daemon", "--nofork", "--nopidfile", "--print-address=1", "--config-file=" + str(conf)],
                 env=env, stdout=sp.PIPE, text=True)
    try:
        assert p.stdout.readline().strip().split(",")[0] == address
        sys.exit(sp.run(sys.argv[1:], env=env, timeout=100).returncode)
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except sp.TimeoutExpired:
            p.kill()
            p.wait()
