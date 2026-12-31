#!/bin/sh
# Cargo's runner (see .cargo/config.toml): `cargo run -p livingstone` signs the app
# first (tools/sign.sh), so keychain access you've allowed stays allowed after a
# rebuild. Anything else cargo runs (tests, examples) runs as is.
case "$(basename "$1")" in
    livingstone) sh "$(dirname "$0")/sign.sh" "$1" ;;
esac
exec "$@"
