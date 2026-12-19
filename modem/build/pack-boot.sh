#!/bin/bash
# usage: PRIVATE=DIR pack-boot.sh NEW PREVIOUS
# Assembles $PRIVATE/r1-preview-NEW/boot.img (the A22x BOOT with the modem runtime) from the
# static programs of build-musl.sh and the owner's private inputs in $PRIVATE:
#   r1-inputs-PREVIOUS/   the previous input set (SHA256SUMS lists every member)
#   r1-inputs-l/SHA256SUMS the reference member list
#   pair11-dbc7ba5.img    the base BOOT (kernel 7.2.0-a22x-camid-r1-e4bt), pinned below
#   KO=…                  the modem kernel module (private until W12: it still carries values
#                         recorded from one phone), btmtk-radio/btmtk_stp.ko
# The packer itself is runtime/boot-r-native, built for the host.
set -eu; umask 077
M=$(cd "$(dirname "$0")/.." && pwd); R=$M/services; RT=$M/runtime
: "${PRIVATE:?set PRIVATE to the directory with the private inputs}"
N=$1; P=$2; IN=$PRIVATE/r1-inputs-$N
MUSL=${MUSL_OUT:-$M/target/aarch64-unknown-linux-musl/release}
PACK=${PACK:-$M/target/release/a22x-boot-r-native}
git -C "$M" diff --quiet HEAD -- . || { echo "uncommitted changes under modem/"; exit 1; }
C=$(git -C "$M" rev-parse HEAD)
rm -rf "$IN"; mkdir -m 700 "$IN"; cp -a "$PRIVATE/r1-inputs-$P/." "$IN/"
for f in a22x-runtime a22x-mm-launch a22x-modem a22x-system a22x-ofono-ready a22x-conn-select a22x-modemd \
         a22x-ofono-owner a22x-callaudio a22x-voice a22x-ims-net a22x-ims a22x-layout a22x-sms-writer \
         a22x-sim a22x-notify a22x-sim2-kick hfp-select; do
  file -b "$MUSL/$f" | grep -q "statically linked" || { echo "$f is not static"; exit 1; }
  install -m600 "$MUSL/$f" "$IN/$f"
done
install -m600 "$RT/portable/units/a22x-modemd-r1.service.in" "$IN/"
cmp "$RT/portable/units/a22x-modemd-r1.service.in" "$R/native/mm-daemon/profile/a22x-modemd-r1.service.in"
printf '%s %s\n' "$(sha256sum "$R/native/mm-daemon/Cargo.lock" | cut -d' ' -f1)" "$C" > "$IN/mm.build"
printf '%s %s\n' "$(sha256sum "$R/native/Cargo.lock" | cut -d' ' -f1)" "$C" > "$IN/ofono.build"
(cd "$IN"; { awk '{print $2}' "$PRIVATE/r1-inputs-l/SHA256SUMS"; echo a22x-system; echo a22x-sms-writer; } | LC_ALL=C sort | xargs sha256sum > SHA256SUMS); chmod 600 "$IN"/*
PIN=$(sha256sum "$IN/SHA256SUMS" | cut -d' ' -f1); O=$PRIVATE/r1-preview-$N; rm -rf "$O" "$O-check"
BASE=$PRIVATE/pair11-dbc7ba5.img
: "${KO:?set KO to the modem module}"; BT=${BT:-$PRIVATE/btmtk-radio/btmtk_stp.ko}
for o in "$O" "$O-check"; do "$PACK" pack "$BASE" 1cee1fadc23ea02f458748af2c69d068427b26d23b0c84b306e60fcf4a58342d "$IN" "$PIN" "$o" "$KO" "$(sha256sum "$KO" | cut -d' ' -f1)" "$BT" "$(sha256sum "$BT" | cut -d' ' -f1)"; done
diff -r "$O" "$O-check"; rm -rf "$O-check"; ! grep -iE 'python|reference' "$O/layout.tsv"
python3 -I -c "
import hashlib
b=open('$O/boot.img','rb').read(); print('boot',len(b),'free',33554432-len(b)); print('file',hashlib.sha256(b).hexdigest())"
