#!/bin/sh
# Dev loop: build, run, and rebuild + restart whenever a source file changes.
# No extra tools needed (polls file timestamps once a second).
#
#   tools/dev.sh                       # demo database (./demo, created if missing)
#   tools/dev.sh --real                # your real config
#   tools/dev.sh --release             # optimized build (slower to rebuild)
#   LIVINGSTONE_OPEN=orders,query tools/dev.sh   # any LIVINGSTONE_* variables pass through
#
# A failed build keeps the previous version running; fix the error and save again.
# A restart comes to the front only if the app was there. Ctrl-C stops everything.
set -u
cd "$(dirname "$0")/.."

PROFILE_FLAG=""
BIN=target/debug/livingstone
USE_DEMO=1
for arg in "$@"; do
    case "$arg" in
        --release) PROFILE_FLAG="--release"; BIN=target/release/livingstone ;;
        --real) USE_DEMO=0 ;;
        *) echo "unknown option: $arg"; exit 2 ;;
    esac
done

if [ "$USE_DEMO" = 1 ]; then
    [ -f demo/config.toml ] || sh tools/make-demo.sh demo >/dev/null
    export LIVINGSTONE_CONFIG="$PWD/demo/config.toml"
    : "${LIVINGSTONE_AUTOCONNECT=Shop}"
    export LIVINGSTONE_AUTOCONNECT
fi

fingerprint() {
    find crates Cargo.toml -name '*.rs' -o -name 'Cargo.toml' 2>/dev/null | xargs stat -f '%m %N' | md5 -q
}

APP_PID=""
stop_app() {
    if [ -n "$APP_PID" ] && kill -0 "$APP_PID" 2>/dev/null; then
        kill "$APP_PID" 2>/dev/null
        wait "$APP_PID" 2>/dev/null
    fi
    APP_PID=""
}
trap 'stop_app; exit 0' INT TERM

# Whether the running app is the one in front.
in_front() {
    [ -n "$APP_PID" ] && lsappinfo info -only pid "$(lsappinfo front)" | grep -qE "pid\"? *= *$APP_PID( |$)"
}

build_and_run() {
    printf '\n\033[1m── building %s ──\033[0m\n' "$(date +%H:%M:%S)"
    if cargo build $PROFILE_FLAG -p livingstone; then
        # Restarted while another app is in use: behind it, not on top.
        if [ -n "$APP_PID" ] && ! in_front; then export LIVINGSTONE_BEHIND=1; else unset LIVINGSTONE_BEHIND; fi
        stop_app
        sh tools/sign.sh "$BIN"
        "$BIN" &
        APP_PID=$!
        printf '\033[32m── running (pid %s) — watching for changes ──\033[0m\n' "$APP_PID"
    else
        printf '\033[31m── build failed — previous version still running; fix and save ──\033[0m\n'
    fi
}

LAST=$(fingerprint)
build_and_run
while true; do
    sleep 1
    NOW=$(fingerprint)
    if [ "$NOW" != "$LAST" ]; then
        LAST=$NOW
        sleep 0.3   # let an editor finish writing several files
        LAST=$(fingerprint)
        build_and_run
    fi
done
