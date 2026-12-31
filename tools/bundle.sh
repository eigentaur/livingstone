#!/bin/sh
# Build target/release/Livingstone.app: release binary + icon + Info.plist.
#
#   tools/bundle.sh                # then: open target/release/Livingstone.app
#
# The icon is regenerated from assets/brand/livingstone-icon-1024.png (make that with
# tools/make-icon.swift from square artwork; Livingstone uses zoom 1.1).
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# Build number: the commit count, always rising (macOS compares it across updates).
BUILD=$(git rev-list --count HEAD 2>/dev/null || echo 0)
APP=target/release/Livingstone.app
ICON_SRC=assets/brand/livingstone-icon-1024.png

# What Info.plist promises. The C code (SQLite, the grammars) follows it too.
export MACOSX_DEPLOYMENT_TARGET=13.0
# Optimised as a whole and without symbols: 40 MB instead of 57. Here and not in
# Cargo.toml, because it takes about twice as long (tools/dev.sh --release).
export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_STRIP=true
cargo build --release --locked -p livingstone

# Icon: all sizes macOS asks for, then .icns.
ICONSET=target/livingstone.iconset
rm -rf "$ICONSET" && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -z $s $s "$ICON_SRC" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$ICON_SRC" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/livingstone "$APP/Contents/MacOS/livingstone"
cp LICENSE "$APP/Contents/Resources/"
# Help > Open Source Licenses.
tools/licenses.py aarch64-apple-darwin "$APP/Contents/Resources/Licenses.html"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/livingstone.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Livingstone</string>
    <key>CFBundleDisplayName</key><string>Livingstone</string>
    <key>CFBundleIdentifier</key><string>dev.eigentaur.livingstone</string>
    <key>CFBundleExecutable</key><string>livingstone</string>
    <key>CFBundleIconFile</key><string>livingstone</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${BUILD}</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# Sign so macOS treats every build as one app (keychain prompts, Gatekeeper on this Mac).
sh tools/sign.sh "$APP"

echo "Built $APP — open it with: open $APP"
