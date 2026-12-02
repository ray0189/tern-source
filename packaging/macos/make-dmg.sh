#!/bin/bash
# Builds dist/Tern-<version>.dmg from dist/Tern.app (run build-app.py first).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"; DIST="$ROOT/dist"; APP="$DIST/Tern.app"
VER=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$APP/Contents/Info.plist")
DMG="$DIST/Tern-$VER-macOS-arm64.dmg"; STAGE="$DIST/dmg-stage"; RW="$DIST/tern-rw.dmg"; VOL="Tern $VER"
rm -rf "$STAGE" "$RW" "$DMG"; mkdir -p "$STAGE/.background"
cp -R "$APP" "$STAGE/"; ln -s /Applications "$STAGE/Applications"
swiftc -O "$ROOT/packaging/macos/make-dmg-background.swift" -o "$DIST/mkbg" 2>/dev/null
"$DIST/mkbg" "$STAGE/.background/background.png"
hdiutil create -quiet -srcfolder "$STAGE" -volname "$VOL" -fs HFS+ -format UDRW -size 400m "$RW"
DEV=$(hdiutil attach -readwrite -noverify -noautoopen "$RW" | awk '/Apple_HFS/ {print $1}')
sleep 1
# Window layout (needs Finder automation permission; skipped gracefully if denied).
osascript <<OSA || echo "note: Finder layout skipped (automation not permitted); DMG uses the default view"
tell application "Finder"
  tell disk "$VOL"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 120, 860, 540}
    set opts to the icon view options of container window
    set arrangement of opts to not arranged
    set icon size of opts to 112
    set background picture of opts to file ".background:background.png"
    set position of item "Tern.app" of container window to {170, 215}
    set position of item "Applications" of container window to {490, 215}
    close
    open
    update without registering applications
    delay 1
    close
  end tell
end tell
OSA
chmod -Rf go-w "/Volumes/$VOL" || true
sync; hdiutil detach -quiet "$DEV"
hdiutil convert -quiet "$RW" -format UDZO -imagekey zlib-level=9 -o "$DMG"
rm -rf "$RW" "$STAGE" "$DIST/mkbg"
codesign --force --sign - "$DMG"
echo "built $DMG ($(du -h "$DMG" | cut -f1))"
