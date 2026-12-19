#!/bin/sh
# Linux only: copies the shared libraries the app loads at run time, with
# their dependencies, into target/linux-libs/ for scripts/package.sh (which
# ships them in lib/). Runs natively on Linux, in CI, and inside Docker
# (scripts/build-docker.sh) when developing on a Mac.
#
#   scripts/collect-linux-libs.sh [libmpv.so.2 ...]
#
# Without arguments it takes BUNDLE_LINUX_LIBS from packaging/bundle.env.
# Install the libraries' packages first (LINUX_PACKAGES there, e.g.
# `sudo apt install libmpv2`), and patchelf. The base system every desktop has (glibc, X11/Wayland, GL, audio
# servers, fontconfig, D-Bus) is left out: it must come from the user's system.
set -e
cd "$(dirname "$0")/.."
OUT="${OUT:-target/linux-libs}"
. packaging/bundle.env
[ $# -gt 0 ] || set -- $BUNDLE_LINUX_LIBS
BIN_OUT="${BIN_OUT:-target/linux-bin}"
[ $# -gt 0 ] || { echo "Nothing to collect (BUNDLE_LINUX_LIBS is empty)."; rm -rf "$OUT"; exit 0; }
command -v patchelf >/dev/null || { echo "error: patchelf is needed (apt install patchelf)"; exit 1; }
rm -rf "$OUT"
mkdir -p "$OUT"
skip="^(linux-vdso|ld-linux|libc\.|libm\.|libdl\.|libpthread\.|librt\.|libresolv|libnss|libutil\.|libanl|libgcc_s|libstdc\+\+|libX|libxcb|libwayland|libGL|libEGL|libGLX|libGLdispatch|libdrm|libgbm|libvulkan|libasound|libpulse|libpipewire|libjack|libdbus|libsystemd|libudev|libfontconfig|libfreetype|libexpat|libz\.)"
for name in "$@"; do
  path=$(/sbin/ldconfig -p | awk -v n="$name" '$1==n {print $NF; exit}')
  [ -n "$path" ] || { echo "error: $name is not installed (install its package)"; exit 1; }
  cp -L "$path" "$OUT/$name"
  ldd "$path" | awk '/=> \// {print $1, $3}' | while read -r so p; do
    echo "$so" | grep -Eq "$skip" || cp -Ln "$p" "$OUT/$so"
  done
done
# Helper programs (BUNDLE_LINUX_BINS, e.g. ffmpeg) go to bin/ with their
# libraries in lib/ (rpath $ORIGIN/../lib).
rm -rf "$BIN_OUT"
for name in $BUNDLE_LINUX_BINS; do
  path=$(command -v "$name") || { echo "error: $name is not installed (install its package)"; exit 1; }
  mkdir -p "$BIN_OUT"
  cp -L "$path" "$BIN_OUT/$name"
  ldd "$path" | awk '/=> \// {print $1, $3}' | while read -r so p; do
    echo "$so" | grep -Eq "$skip" || cp -Ln "$p" "$OUT/$so"
  done
  chmod u+w "$BIN_OUT/$name"
  patchelf --set-rpath '$ORIGIN/../lib' "$BIN_OUT/$name"
done
# Libraries opened at run time (dlopen) find their own dependencies through
# their own rpath, not the one of the executable: point each at its folder.
for f in "$OUT"/*; do chmod u+w "$f"; patchelf --set-rpath '$ORIGIN' "$f"; done
echo "Collected $(ls "$OUT" | wc -l | tr -d ' ') Linux libraries in $OUT."
