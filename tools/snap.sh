#!/bin/sh
# Snapshot a Livingstone window to PNG without it ever coming to the front.
#
#   tools/snap.sh out.png [KEY=VALUE ...]     e.g. tools/snap.sh /tmp/a.png LIVINGSTONE_OPEN=orders
#   LIVINGSTONE_SNAP_WINDOW=connections tools/snap.sh /tmp/c.png
#
# Builds with `--features shots` (GPUI test-support, dev only) into its own target dir,
# runs in LIVINGSTONE_BACKGROUND mode (no Dock icon, never activated, no window on
# screen) and LIVINGSTONE_SNAP: the app draws the window off-screen, saves it, quits.
# Unlike a screen capture this works while the window is covered (GPUI stops
# presenting frames to covered windows). The image has no title bar.
set -eu
cd "$(dirname "$0")/.."
OUT=$1; shift
cargo build -q -p livingstone --features shots --target-dir target/shots
env LIVINGSTONE_BACKGROUND=1 LIVINGSTONE_CONFIG="${LIVINGSTONE_CONFIG:-$PWD/demo/config.toml}" "LIVINGSTONE_AUTOCONNECT=Shop" \
    LIVINGSTONE_SNAP="$OUT" "$@" target/shots/debug/livingstone 2>&1 | grep '^snap:' || true
