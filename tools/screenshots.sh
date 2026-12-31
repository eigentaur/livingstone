#!/bin/sh
# Take the README's and the landing page's pictures again, light and dark: site/img/.
#
#   tools/screenshots.sh           # needs cwebp: brew install webp
#
# On a demo database of its own, made afresh, and without showing a window. The same
# app gives the same files, so git shows a change only when the app looks different.
set -eu
cd "$(dirname "$0")/.."
command -v cwebp >/dev/null || { echo "cwebp missing: brew install webp" >&2; exit 1; }

WORK=$PWD/target/screenshots
rm -rf "$WORK"
tools/make-demo.sh "$WORK" >/dev/null
for THEME in light dark; do
    # A customer picked in the table, with the record beside it. 1280x821 is the size
    # the page and the README give the picture, at two pixels a point.
    LIVINGSTONE_CONFIG="$WORK/config.toml" tools/snap.sh "$WORK/$THEME.png" LIVINGSTONE_THEME=$THEME \
        LIVINGSTONE_SIZE=1280x821 LIVINGSTONE_OPEN=customers LIVINGSTONE_CLICK=4:2 LIVINGSTONE_SNAP_DELAY=6000
    [ -f "$WORK/$THEME.png" ] || { echo "no $THEME picture: the app didn't draw one" >&2; exit 1; }
    SIZE=$(sips -g pixelWidth -g pixelHeight "$WORK/$THEME.png" | awk '/pixel/ { printf "%s ", $2 }')
    [ "$SIZE" = "2560 1642 " ] || { echo "the $THEME picture is $SIZE, not 2560 1642: take it on a Retina screen" >&2; exit 1; }
done
cwebp -quiet -q 90 "$WORK/light.png" -o site/img/customers.webp
cwebp -quiet -q 90 "$WORK/dark.png" -o site/img/customers-dark.webp
ls -l site/img/customers.webp site/img/customers-dark.webp
