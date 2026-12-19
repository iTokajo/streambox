#!/bin/sh
# Downloads the Windows DLLs listed in packaging/windows/libs.txt into
# packaging/windows/, verifying each download's SHA-256. Runs on Windows
# (Git Bash, the release workflow) and on macOS/Linux.
# .7z archives (and .zip without unzip) need 7-Zip (`7z`; preinstalled on GitHub's Windows runners).
set -e
cd "$(dirname "$0")/.."
LIST=packaging/windows/libs.txt
DL=target/win-download
mkdir -p "$DL"
sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}
n=0
grep -Ev '^[[:space:]]*(#|$)' "$LIST" | while read -r url sum files; do
  f="$DL/$(basename "${url%%\?*}")"
  [ -f "$f" ] || curl -fsSL -o "$f" "$url"
  if [ "$(sha256 "$f")" != "$sum" ]; then
    echo "error: checksum mismatch for $url"; rm -f "$f"; exit 1
  fi
  case "$f" in
    *.zip|*.7z)
      x="$DL/x"; rm -rf "$x"; mkdir -p "$x"
      # Git Bash on Windows has no unzip; 7-Zip reads both formats.
      if [ "${f##*.}" = zip ] && command -v unzip >/dev/null; then unzip -q -o "$f" -d "$x"
      else 7z x -y "-o$x" "$f" >/dev/null; fi
      for p in $files; do cp "$x/$p" packaging/windows/; done ;;
    *) cp "$f" packaging/windows/ ;;
  esac
  n=$((n + 1))
  echo "fetched $(basename "$f")"
done
echo "Windows libraries: $(ls packaging/windows/*.dll packaging/windows/*.exe 2>/dev/null | wc -l | tr -d ' ') files in packaging/windows/"
