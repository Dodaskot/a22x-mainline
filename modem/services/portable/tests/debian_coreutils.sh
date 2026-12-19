#!/bin/dash
# SPDX-License-Identifier: GPL-2.0-or-later
# Exercise the exact storage primitives in an isolated throwaway directory.
set -eu
umask 077
dir=$(mktemp -d)
cd "$dir"
mkdir inbox
tmp=$(mktemp inbox/.temp.XXXXXX)
printf '%s' abc >"$tmp"
sync "$tmp"
test "$(wc -c <"$tmp")" = 3
digest=$(sha256sum "$tmp" | cut -d ' ' -f 1)
test "$digest" = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
mv -nT -- "$tmp" inbox/message
test ! -e "$tmp"
sync inbox/message
test "$(sha256sum inbox/message | cut -d ' ' -f 1)" = "$digest"
other=$(mktemp inbox/.temp.XXXXXX)
printf '%s' second >"$other"
mv -nT -- "$other" inbox/message
test -f "$other"
test "$(wc -c <"$other")" = 6
test "$(sha256sum inbox/message | cut -d ' ' -f 1)" = "$digest"
sync inbox
rm -- "$other" inbox/message
test ! -e "$other" && test ! -e inbox/message
rmdir inbox
cd /
rmdir "$dir"
printf '%s\n' 'OFFLINE_PASS coreutils staged=1 kept_existing=1 duplicate_source_retained=1 synced=1'
