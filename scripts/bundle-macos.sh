#!/bin/sh
# Wraps the release binary in a macOS .app bundle (ad-hoc signed), with every
# native library it loads copied into Contents/Frameworks: the app must not
# depend on Homebrew or anything else on the user's Mac.
# Pass --universal for an Apple Silicon + Intel binary (needs both rustup targets).
#
# The libraries come from packaging/bundle.env (BUNDLE_DYLIBS, e.g.
# "libmpv.2.dylib"): looked up in Homebrew's lib folders and bundled with
# their dependencies (needs `brew install dylibbundler $BREW_PACKAGES`).
set -e
cd "$(dirname "$0")/.."
. packaging/bundle.env
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
if [ "$1" = "--universal" ]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p target/release
  lipo -create -output target/release/streambox \
    target/aarch64-apple-darwin/release/streambox target/x86_64-apple-darwin/release/streambox
else
  cargo build --release
fi
APP="target/release/Streambox.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
cp assets/icon/icon.icns "$APP/Contents/Resources/icon.icns"
cp target/release/streambox "$APP/Contents/MacOS/streambox"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Streambox</string>
  <key>CFBundleDisplayName</key><string>Streambox</string>
  <key>CFBundleIdentifier</key><string>dev.streambox</string>
  <key>CFBundleExecutable</key><string>streambox</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundleShortVersionString</key><string>$V</string>
  <key>CFBundleVersion</key><string>$V</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
FW="$APP/Contents/Frameworks"
for name in $BUNDLE_DYLIBS; do
  SRC=""
  for d in /opt/homebrew/lib /usr/local/lib /opt/local/lib; do
    [ -f "$d/$name" ] && SRC="$d/$name" && break
  done
  [ -n "$SRC" ] || { echo "error: $name not found (install it with Homebrew)"; exit 1; }
  command -v dylibbundler >/dev/null || { echo "error: brew install dylibbundler"; exit 1; }
  cp "$SRC" "$FW/$name"
  chmod u+w "$FW/$name"
  # (With spaces in the app name, dylibbundler's own signing step prints
  # "No such file or directory"; harmless, everything is re-signed below.)
  dylibbundler -of -b -x "$FW/$name" -d "$FW/" -p @loader_path/ >/dev/null
  install_name_tool -id "@loader_path/$name" "$FW/$name" 2>/dev/null
done
# Helper programs (BUNDLE_BINS, e.g. ffmpeg) go next to the app's binary,
# with their libraries in Frameworks (shared with the ones above).
for name in $BUNDLE_BINS; do
  SRC=""
  for d in /opt/homebrew/bin /usr/local/bin /opt/local/bin; do
    [ -f "$d/$name" ] && SRC="$d/$name" && break
  done
  [ -n "$SRC" ] || { echo "error: $name not found (install it with Homebrew)"; exit 1; }
  command -v dylibbundler >/dev/null || { echo "error: brew install dylibbundler"; exit 1; }
  cp "$SRC" "$APP/Contents/MacOS/$name"
  chmod u+w "$APP/Contents/MacOS/$name"
  dylibbundler -of -b -x "$APP/Contents/MacOS/$name" -d "$FW/" -p @executable_path/../Frameworks/ >/dev/null
  codesign --force -s - "$APP/Contents/MacOS/$name" 2>/dev/null
done
if [ -n "$(ls "$FW")" ]; then
  # dylibbundler can add the same rpath twice; current dyld refuses such a
  # library ("duplicate LC_RPATH") and the app then silently loads the
  # system's copy instead. Keep one.
  for f in "$FW/"*.dylib; do
    n=$(otool -l "$f" | grep -c "path @loader_path/ " || true)
    while [ "$n" -gt 1 ]; do
      install_name_tool -delete_rpath @loader_path/ "$f" 2>/dev/null
      n=$((n - 1))
    done
  done
  codesign --force -s - "$FW/"*.dylib 2>/dev/null
  # Nothing in the bundle may point outside it (or the OS).
  BAD=$(for f in "$APP/Contents/MacOS/"* "$FW/"*.dylib; do otool -L "$f" | tail -n +2; done \
        | grep -E "/opt/homebrew|/usr/local|/opt/local" || true)
  if [ -n "$BAD" ]; then echo "error: bundle still links outside itself:"; echo "$BAD"; exit 1; fi
  echo "Bundled $(ls "$FW" | wc -l | tr -d ' ') libraries."
else
  rmdir "$FW"
fi
codesign --force --deep -s - "$APP" 2>/dev/null || true
echo "Built $APP"
