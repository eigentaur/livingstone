#!/bin/sh
# Sign a built Livingstone (the bare binary or Livingstone.app) so macOS sees every build as
# the same app, and "Always Allow" on a keychain prompt lasts across rebuilds.
#
# Uses a "Livingstone Development" certificate in the login keychain when there is one: a
# self-signed code-signing certificate, local to this Mac. Otherwise signs ad hoc, which
# works but changes with every build.
#
#   tools/sign.sh target/release/livingstone
#   tools/sign.sh target/release/Livingstone.app
set -u
TARGET="$1"
IDENTITY="Livingstone Development"
if security find-certificate -c "$IDENTITY" >/dev/null 2>&1; then
    codesign --force --deep --sign "$IDENTITY" --identifier dev.eigentaur.livingstone "$TARGET" >/dev/null 2>&1 && exit 0
    echo "note: signing with \"$IDENTITY\" failed; signing ad hoc" >&2
fi
codesign --force --deep --sign - "$TARGET" >/dev/null 2>&1 || echo "note: ad-hoc signing failed; the app still runs" >&2
