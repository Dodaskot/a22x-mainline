#!/bin/bash
set -euo pipefail
ulimit -c 0
cd "$td"
mkdir -p config data cache state fonts fontcache plugins/provider/mm
mkdir -m 700 runtime
cp -- "$plugin" plugins/provider/mm/libmm.so
cp -- "$lib/calls/plugins/provider/mm/mm.plugin" plugins/provider/mm/
cp -- "$(fc-match -f '%{file}' sans-serif)" fonts/

# Keep the host's data, settings and font caches outside the application.
python3 - <<'PY'
from pathlib import Path
from xml.etree import ElementTree as ET

cfg = ET.Element("fontconfig")
for tag, folder in (("dir", "fonts"), ("cachedir", "fontcache")):
    ET.SubElement(cfg, tag).text = str(Path.cwd() / folder)
ET.ElementTree(cfg).write("fonts.conf", encoding="utf-8", xml_declaration=True)
PY
export FONTCONFIG_FILE="$td/fonts.conf" GTK_USE_PORTAL=0 GIO_USE_PORTALS=0 GTK_A11Y=none
export FOLKS_BACKEND_PATH="$lib/folks/26/backends" FOLKS_BACKENDS_ALLOWED=key-file
export GSETTINGS_SCHEMA_DIR="$sysroot/usr/share/glib-2.0/schemas" GSETTINGS_BACKEND=memory
export GDK_BACKEND=x11 GSK_RENDERER=cairo
export XDG_DATA_HOME="$td/data" XDG_CONFIG_HOME="$td/config" XDG_CACHE_HOME="$td/cache"
export XDG_STATE_HOME="$td/state" XDG_RUNTIME_DIR="$td/runtime" XDG_DATA_DIRS="$sysroot/usr/share"
export CALLS_PLUGIN_DIR="$td/plugins" G_MESSAGES_DEBUG=all LC_ALL=C

test -n "$DBUS_SYSTEM_BUS_ADDRESS" && test "$DBUS_SYSTEM_BUS_ADDRESS" != "$DBUS_SESSION_BUS_ADDRESS"
python3 "$fixture/fixture.py" serve "$scenario" >mock.log 2>&1 &
mock_pid=$!
app_pid=
cleanup() {
    if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
    kill "$mock_pid" 2>/dev/null || true
    wait "$mock_pid" 2>/dev/null || true
}
trap cleanup EXIT
for n in {1..100}; do
    if grep -qx ready mock.log; then break; fi
    kill -0 "$mock_pid" 2>/dev/null || { cat mock.log >&2; exit 1; }
    sleep .1
done
grep -qx ready mock.log

if [[ -n "$sysroot" ]]; then
    library_path="$lib:$lib/pulseaudio:$lib/samba:$lib/pkcs11"
    runner=(qemu-aarch64 -E LD_BIND_NOW=1 -E LD_DEBUG=libs "$lib/ld-linux-aarch64.so.1" --library-path "$library_path")
else
    runner=(env LD_BIND_NOW=1 LD_DEBUG=libs)
fi
if [[ $scenario == stale && $mode == stock ]]; then
    "${runner[@]}" "$app" --version >version.log 2>version-loader.log
    grep -Fxq 'calls 48.2' version.log
fi
"${runner[@]}" "$app" --daemon --plugins mm -vvvv >app.log 2>loader.log &
app_pid=$!
for n in {1..200}; do
    if grep -Fq 'Call waiting is disabled' app.log; then break; fi
    kill -0 "$app_pid" 2>/dev/null || { tail -20 app.log >&2; exit 1; }
    sleep .2
done
grep -Fq 'Call waiting is disabled' app.log
grep -Fq 'Watching for ModemManager' app.log
grep -Fq "calling init: $td/plugins/provider/mm/libmm.so" loader.log
python3 "$fixture/fixture.py" observe "$scenario" "$mode" mock.log
