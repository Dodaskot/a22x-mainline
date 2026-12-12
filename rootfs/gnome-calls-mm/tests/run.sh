#!/bin/bash
# Test the installed GNOME Calls application against both provider binaries.
set -euo pipefail
ulimit -c 0

if (( $# < 1 || $# > 2 )); then
    echo "Usage: bash tests/run.sh patched-libmm.so [unmodified-libmm.so]" >&2
    exit 2
fi
fixed=$(realpath -e "$1")
fixture=$(dirname "$(realpath "$0")")
sysroot=${CALLS_TEST_SYSROOT:-}
if [[ -n "$sysroot" ]]; then
    sysroot=$(realpath -e "$sysroot")
fi
lib="$sysroot/usr/lib/aarch64-linux-gnu"
stock=$(realpath -e "${2:-$lib/calls/plugins/provider/mm/libmm.so}")
if cmp -s "$stock" "$fixed"; then
    echo "Stock and patched providers are identical" >&2
    exit 1
fi

app="$sysroot/usr/bin/gnome-calls"
results=$(mktemp -d)
trap 'rm -rf -- "$results"' EXIT
export fixture sysroot lib app
for mode in stock fixed; do
    plugin=$stock
    if [[ $mode == fixed ]]; then plugin=$fixed; fi
    for scenario in stale secondary; do
        td="$results/$mode-$scenario"
        mkdir "$td"
        export mode plugin td scenario
        # The outer bus is a fresh system bus for the mock and the application.
        # The inner bus hosts the real application's UI and GTK action objects.
        xvfb-run -a -s "-screen 0 640x480x24 -extension GLX" dbus-run-session --config-file="$fixture/bus.conf" -- \
            bash -c 'export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
                     exec dbus-run-session --config-file="$fixture/bus.conf" -- bash "$fixture/session.sh"'
    done
done
