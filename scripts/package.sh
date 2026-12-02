#!/bin/bash
# Build a release binary and package it as dist/Zero.app plus a disk image.
#
#   scripts/package.sh            # host architecture
#   scripts/package.sh universal  # arm64 + x86_64 (needs both rustup targets)
set -euo pipefail

cd "$(dirname "$0")/.."

NAME="Zero"
BIN="zero"
BUNDLE_ID="dev.zero.terminal"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
DIST="dist"
APP="$DIST/$NAME.app"

if [[ "${1:-}" == "universal" ]]; then
    cargo build --release --target aarch64-apple-darwin
    cargo build --release --target x86_64-apple-darwin
    mkdir -p target/universal
    lipo -create -output "target/universal/$BIN" \
        "target/aarch64-apple-darwin/release/$BIN" \
        "target/x86_64-apple-darwin/release/$BIN"
    BUILT="target/universal/$BIN"
    ARCH="universal"
else
    cargo build --release
    BUILT="target/release/$BIN"
    ARCH="$(uname -m)"
fi

# Icon: assets/zero.icns, made from assets/zero-icon.svg (the logo,
# zero-logo.svg, on a square canvas) whenever the SVG is newer, each size
# rendered from the vector. That needs rsvg-convert (brew install librsvg);
# without it, the .icns already in assets/ is used as it is.
ICNS="assets/zero.icns"
SVG="assets/zero-icon.svg"
if [[ -f "$SVG" && ( ! -f "$ICNS" || "$SVG" -nt "$ICNS" ) ]]; then
    if command -v rsvg-convert >/dev/null; then
        TMP="$(mktemp -d)"
        SET="$TMP/zero.iconset"
        mkdir "$SET"
        for size in 16 32 128 256 512; do
            double=$((size * 2))
            rsvg-convert -w "$size" -h "$size" "$SVG" -o "$SET/icon_${size}x${size}.png"
            rsvg-convert -w "$double" -h "$double" "$SVG" -o "$SET/icon_${size}x${size}@2x.png"
        done
        iconutil -c icns "$SET" -o "$ICNS"
        rm -rf "$TMP"
    elif [[ -f "$ICNS" ]]; then
        echo "warning: $SVG is newer than $ICNS, but rsvg-convert is missing; using $ICNS" >&2
    else
        echo "error: rendering $SVG needs rsvg-convert (brew install librsvg)" >&2
        exit 1
    fi
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BUILT" "$APP/Contents/MacOS/$BIN"
cp "$ICNS" "$APP/Contents/Resources/zero.icns"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$NAME</string>
    <key>CFBundleDisplayName</key><string>$NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key><string>$BIN</string>
    <key>CFBundleIconFile</key><string>zero</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
EOF

# Ad-hoc signature: enough to run locally (required on Apple silicon), but
# not notarized, so other Macs will show a Gatekeeper warning.
codesign --force --sign - "$APP"

DMG="$DIST/$NAME-$VERSION-$ARCH.dmg"
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "$NAME" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$STAGE"

echo "Built $APP"
echo "Built $DMG"
