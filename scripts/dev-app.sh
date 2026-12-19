#!/bin/sh
# Runs a debug build as a minimal macOS app (bundle id dev.streambox.dev), so
# computer-use tools can see, screenshot and click it. Extra arguments go to
# the app (e.g. --demo). Output goes to target/dev/app.log.
#
#   scripts/dev-app.sh --demo
#   scripts/dev-app.sh --stop
set -e
cd "$(dirname "$0")/.."
APP="target/dev/Streambox Dev.app"
pkill -f "$APP/Contents/MacOS/" 2>/dev/null || true
[ "$1" = "--stop" ] && exit 0
cargo build
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/debug/streambox "$APP/Contents/MacOS/streambox-bin"
cp assets/icon/icon.icns "$APP/Contents/Resources/icon.icns"
LOG="$PWD/target/dev/app.log"
cat > "$APP/Contents/MacOS/streambox" <<SH
#!/bin/sh
STREAMBOX_DEBUG=1 exec "\$(dirname "\$0")/streambox-bin" "\$@" >>"$LOG" 2>&1
SH
chmod +x "$APP/Contents/MacOS/streambox"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Streambox Dev</string>
  <key>CFBundleIdentifier</key><string>dev.streambox.dev</string>
  <key>CFBundleExecutable</key><string>streambox</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
: > "$LOG"
open -g "$APP" --args "$@"
echo "Running $APP (bundle id dev.streambox.dev); log: target/dev/app.log"
