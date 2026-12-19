#!/bin/sh
# SPDX-License-Identifier: MIT
# CI-only: build a UI backport chain inside the target container (Debian/Ubuntu family).
set -eu
[ "${A22X_BUILD_CONTAINER:-0}" = 1 ] && [ -f /.dockerenv ] && [ "$(id -u)" -eq 0 ] || { echo "CI container only" >&2; exit 2; }
target=${1:?usage: container-build.sh TARGET}
case "$target" in debian-13|ubuntu-26.04) ;; *) exit 2 ;; esac
[ "$(dpkg --print-architecture)" = arm64 ]
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends build-essential devscripts quilt apt-utils equivs fakeroot python3 ca-certificates dpkg-dev
python3 -I /src/packaging/a22x/ui/backport-build.py "$target" "/out/$target"
cd "/out/$target/repo" && sha256sum Packages Release *.deb > SHA256SUMS && ls -l
