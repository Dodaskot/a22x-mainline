# Phosh rev4 for the A22x Debian D13 call screen

This optional change controls Phosh's proximity overlay. During an active telephone call, a confirmed speaker route lets the call controls stay visible. Returning to the earpiece restores proximity handling. Rev4 also notices a call in progress when the shell starts. A route request alone is insufficient. Missing or inconsistent route information keeps ear protection in place.

The reference pair was tested on a Samsung Galaxy A22 5G SM-A226B with kernel #166, the native JDI HX83112F panel and Debian arm64 Phosh `0.46.0-3+deb13u1`. The D13 configuration used the [single earpiece worker](../README.md) with SHA-256 `fcfb8d2b1f13c72b0560ec9b99e29cb1c6e2c9042748f7d09a32a4961f678492`, without D12, D14 or Bluetooth call routing (D16). The physical panel and sensor claim belong to that worker. The D13 CallAudio interface exposes speaker and mute. Wired headset detection in the worker does not provide Phosh a wired route signal. Check this case separately.

This is a source option for a shell built as one ELF at `usr/libexec/phosh`. The AA archive builder checks its own inputs independently. A later AA deployment requires its own test. Keep this option off by default. It requires the explicit `--confirm-a22x-debian-d13` acknowledgement. The checker only reads local files. It cannot detect hardware or approve installation. Other systems, panels, Phosh revisions or shared-library layouts need separate build and rollback evidence and their own opt-in. No override is provided.

## Verify the sources and rehearse rollback

Start in the root of the reviewed source archive. Use an unprivileged offline Debian build environment with Python 3, GNU patch and dpkg-dev. Prepare a fresh sibling directory `phosh-review` with the four files named in [verify.py](verify.py) under `pkg`. Obtain these from authenticated Debian archive metadata. Hash matching alone cannot authenticate a new source. Use private disposable copies throughout.

```sh
set -eu
route="$PWD/rootfs/a22x-audio/earpiece-aa/phosh-debian"
check_phosh_d13() {
    python3 -IB "$route/verify.py" --confirm-a22x-debian-d13 "$@"
}
cd ../phosh-review
check_phosh_d13 inputs pkg
test ! -e source
dpkg-source -x pkg/phosh_0.46.0-3+deb13u1.dsc source
check_phosh_d13 original source
patch --batch --forward --fuzz=0 -p1 -d source < "$route/route.patch"
check_phosh_d13 rev4 source
patch --batch --reverse --fuzz=0 -p1 -d source < "$route/route.patch"
check_phosh_d13 original source
```

The cumulative [route.patch](route.patch) SHA-256 is `f40aeb53933bf1b939d90cb6afada5876999e234f81ca5479744178dc3422fe0`. Apply it once after Debian's seven changes. Only `src/proximity.c` changes, from `c2e3dab271eacd07633574a6cb5d8a7569ef17380baa117ce5f6a0f22e1e74e1` to `7edbf3df226ba8e1e959547fca2384bff5fbb8e2471b4a8e95ce3d728f1d5699`. The checker compares paths and contents of 1,061 regular files and checks the upstream GVC symlink. It ignores dpkg-source's `.pc` directory. Run these checks before configuration creates additional files.

## Rebuild one executable

Continue from the restored source tree in the same shell. The reference environment used Debian cross-build tools for arm64, GCC 14.2.0, GNU ld 2.44, Meson 1.7.0, Ninja 1.12.1, debhelper and the Phosh build dependencies in `debian/control`. Include iso-codes, xmllint and target libaudit1 and libcap-ng0. The reference ran in an isolated build root without a running session bus. Only the shell target is required.

```sh
check_phosh_d13 original source
patch --batch --forward --fuzz=0 -p1 -d source < "$route/route.patch"
check_phosh_d13 rev4 source
test ! -e phosh.rev4
(
    cd source
    export LC_ALL=C.UTF-8 TZ=UTC SOURCE_DATE_EPOCH=1757573898
    export DEB_BUILD_OPTIONS="nocheck parallel=2" DEB_BUILD_PROFILES=nodoc
    export DEB_BUILD_MAINT_OPTIONS=hardening=+all
    opt='-Dphoc_tests=disabled -Dbindings-lib=false -Dgtk_doc=false -Dman=false -Dtests=false -Dlockscreen-plugins=false -Dquick-setting-plugins=false'
    dpkg-architecture -aarm64 -c make -f debian/rules override_dh_auto_configure CONFIGURE_OPTS="$opt"
    ninja -C obj-aarch64-linux-gnu -j2 src/phosh
    aarch64-linux-gnu-strip --remove-section=.comment --remove-section=.note \
        --strip-unneeded -o ../phosh.rev4 obj-aarch64-linux-gnu/src/phosh
)
check_phosh_d13 program phosh.rev4
```

The two reference builds recompiled the proximity object, rebuilt the static archive and relinked the shell in independently configured trees. The stripped files matched at 2,102,288 bytes, SHA-256 `eef7395e809e597c0657037b13d3e8f3312711f822802ca68a620a47a901a9c1`. A clean rebuild can differ with the build root, tools and generated resources. Stop on mismatch. Investigate and qualify the new result independently. A matching source digest alone does not establish executable identity.

## Preserve an independent rollback

Place the authenticated Debian arm64 package in `pkg`. Continue in the disposable review directory.

```sh
deb=pkg/phosh_0.46.0-3+deb13u1_arm64.deb
check_phosh_d13 deb "$deb"
test ! -e packaged
dpkg-deb -x "$deb" packaged
check_phosh_d13 rollback packaged/usr/libexec/phosh
```

The original packaged executable is 2,167,824 bytes, SHA-256 `e3b1008fe2e50b2b0565ecf9f148b634dfb17056b3da2d0a2d1b37d235eb6fdc`. A reversed local rebuild has a different hash and cannot replace this backup. Independently confirm the installed predecessor, preserve its actual bytes and metadata and rehearse restoring that copy before any deployment. If the predecessor differs, stop. Keep an independent recovery route available. The only shell file in scope is `usr/libexec/phosh`. A Debian upgrade can replace it.

Check near and far at the ear, speaker on and off, a call already active when the shell starts, hangup, a second call and ordinary screen locking. Test voice and screen behaviour together. This directory contains no binary, installer or service change.
