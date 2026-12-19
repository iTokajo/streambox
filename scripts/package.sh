#!/bin/sh
# Packages releases into dist/, for every platform built so far, with a
# SHA256SUMS.txt. Works on the OS it runs on:
# - macOS: target/release/<App>.app (scripts/bundle-macos.sh); plus the
#   Docker builds in target/docker/ (scripts/build-docker.sh), if any.
# - Linux: target/release/<crate> (`cargo build --release`), with the
#   libraries from scripts/collect-linux-libs.sh in lib/.
# - Windows (Git Bash): target/release/<crate>.exe (`cargo build --release`),
#   with the DLLs from scripts/fetch-windows-libs.sh next to it.
# Every package carries packaging/licenses/ (third-party licenses).
set -e
cd "$(dirname "$0")/.."
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
N="Streambox"
case "$(uname -s)" in
  Darwin) HOST=macos ;;
  Linux) HOST=linux ;;
  MINGW*|MSYS*|CYGWIN*) HOST=windows ;;
  *) HOST=other ;;
esac
case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;;
  arm64|aarch64) ARCH=arm64 ;;
  *) ARCH=$(uname -m) ;;
esac
# Replace only this script's outputs (dist/arch/ is scripts/build-arch.sh's).
mkdir -p dist
rm -rf dist/stage dist/*.zip dist/*.tar.gz dist/SHA256SUMS.txt
mkdir -p dist/stage

zipdir() { # zipdir <folder in dist/stage> <zip name in dist/>
  if command -v zip >/dev/null; then
    (cd dist/stage && zip -qr "../$2" "$1")
  elif command -v 7z >/dev/null; then
    (cd dist/stage && 7z a -tzip "../$2" "$1" >/dev/null)
  else
    powershell -NoProfile -Command "Compress-Archive -Path 'dist/stage/$1' -DestinationPath 'dist/$2'"
  fi
}

# macOS
APP="target/release/Streambox.app"
if [ "$HOST" = macos ] && [ -d "$APP" ]; then
  if [ -d packaging/licenses ]; then
    rm -rf "$APP/Contents/Resources/licenses"
    cp -R packaging/licenses "$APP/Contents/Resources/licenses"
  fi
  MARCH=$(lipo -archs "$APP/Contents/MacOS/streambox" 2>/dev/null | tr ' ' '\n' | sort | tr '\n' ' ')
  case "$MARCH" in *arm64*x86_64*) MARCH=universal ;; *x86_64*) MARCH=x86_64 ;; *) MARCH=arm64 ;; esac
  ditto -c -k --keepParent "$APP" "dist/$N-$V-macos-$MARCH.zip"
fi

# Windows
if [ "$HOST" = windows ]; then WEXE=target/release/streambox.exe; WARCH=x64
  [ "$ARCH" = arm64 ] && WARCH=arm64
else WEXE=target/docker/x86_64-pc-windows-gnu/release/streambox.exe; WARCH=x64; fi
if [ -f "$WEXE" ]; then
  W="$N-$V-windows-$WARCH"
  mkdir -p "dist/stage/$W"
  cp "$WEXE" "dist/stage/$W/$N.exe"
  cp packaging/README.txt "dist/stage/$W/README.txt"
  for f in packaging/windows/*.dll packaging/windows/*.exe; do [ -f "$f" ] && cp "$f" "dist/stage/$W/"; done
  [ -d packaging/licenses ] && cp -R packaging/licenses "dist/stage/$W/licenses"
  zipdir "$W" "$W.zip"
fi

# Linux
if [ "$HOST" = linux ]; then LBIN=target/release/streambox; LARCH=$ARCH
else LBIN=target/docker/x86_64-unknown-linux-gnu/release/streambox; LARCH=x86_64; fi
if [ -f "$LBIN" ]; then
  L="$N-$V-linux-$LARCH"
  mkdir -p "dist/stage/$L"
  cp "$LBIN" "dist/stage/$L/streambox"
  cp assets/icon/icon-256.png "dist/stage/$L/streambox.png"
  cp packaging/linux/streambox.desktop packaging/linux/install.sh "dist/stage/$L/"
  cp packaging/README.txt "dist/stage/$L/README.txt"
  if [ -d target/linux-libs ] && [ -n "$(ls target/linux-libs)" ]; then
    mkdir -p "dist/stage/$L/lib" && cp target/linux-libs/* "dist/stage/$L/lib/"
  fi
  if [ -d target/linux-bin ] && [ -n "$(ls target/linux-bin)" ]; then
    mkdir -p "dist/stage/$L/bin" && cp target/linux-bin/* "dist/stage/$L/bin/"
  fi
  [ -d packaging/licenses ] && cp -R packaging/licenses "dist/stage/$L/licenses"
  tar -C dist/stage -czf "dist/$L.tar.gz" "$L"
fi

rm -rf dist/stage
FILES=$(cd dist && ls *.zip *.tar.gz 2>/dev/null || true)
if [ -n "$FILES" ]; then
  if command -v sha256sum >/dev/null; then (cd dist && sha256sum $FILES > SHA256SUMS.txt)
  else (cd dist && shasum -a 256 $FILES > SHA256SUMS.txt); fi
fi
ls -la dist
