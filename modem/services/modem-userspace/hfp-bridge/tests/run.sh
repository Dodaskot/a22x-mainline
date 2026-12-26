#!/bin/sh
# Offline: real media.c with a stand-in BTCVSD and PCM. Needs libsamplerate and alsa-lib.
set -e
cd "$(dirname "$0")"
cc -std=gnu11 -Wall -Wextra -Werror -g -fsanitize=address,undefined -pthread \
   -o "${TMPDIR:-/tmp}/a22x-warm-test.$$" test_warm.c ../media.c ../plc.c -lsamplerate -lm
"${TMPDIR:-/tmp}/a22x-warm-test.$$"; rc=$?; rm -f "${TMPDIR:-/tmp}/a22x-warm-test.$$"
[ $rc = 0 ] || exit $rc
cc -std=gnu11 -Wall -Wextra -Werror -g -DSOUND_TEST -D_GNU_SOURCE -fsanitize=address,undefined \
   -o "${TMPDIR:-/tmp}/a22x-sound-test.$$" test_sound.c ../sound.c -lsamplerate -lm
"${TMPDIR:-/tmp}/a22x-sound-test.$$"; rc=$?; rm -f "${TMPDIR:-/tmp}/a22x-sound-test.$$"
[ $rc = 0 ] || exit $rc
cc -std=gnu11 -Wall -Wextra -Werror -g -D_GNU_SOURCE -fsanitize=address,undefined \
   -o "${TMPDIR:-/tmp}/a22x-pcm-test.$$" test_pcm.c -lasound
"${TMPDIR:-/tmp}/a22x-pcm-test.$$"; rc=$?; rm -f "${TMPDIR:-/tmp}/a22x-pcm-test.$$"; exit $rc
