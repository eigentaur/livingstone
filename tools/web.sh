#!/bin/sh
# Build Livingstone for the browser, opened on a demo SQLite database: target/web-demo/.
#
#   tools/web.sh                   # DB=other.sqlite tools/web.sh for another database
#   tools/web.sh --fast            # quicker to build, bigger download: for trying changes
#   tools/web.sh --check           # cargo check for the browser target, nothing more
#   python3 -m http.server -d target/web-demo 8765   # then open http://localhost:8765
#
# Not target/web: that is cargo's own folder for the `web` profile, with the build's
# compiled macros and build scripts in it.
#
# Needs: rustup target add wasm32-unknown-unknown; rustup component add llvm-tools;
# cargo install wasm-bindgen-cli at the version in Cargo.lock.
set -eu
cd "$(dirname "$0")/.."

TARGET=wasm32-unknown-unknown
SYSROOT=$(rustc --print sysroot)
HOST=$(rustc -vV | sed -n 's/^host: //p')
LLVM_AR="$SYSROOT/lib/rustlib/$HOST/bin/llvm-ar"
[ -x "$LLVM_AR" ] || { echo "llvm-ar missing: rustup component add llvm-tools" >&2; exit 1; }
REGISTRY=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/ | head -1)

# C code (tree-sitter grammars, SQLite) built with the system clang. Apple's ar
# writes no symbol index for wasm objects, so archives come from llvm-ar. The
# grammars expect a libc: tree-sitter's small wasm one. SQLite brings its own.
TS_LIBC=$(ls -d "$REGISTRY"tree-sitter-language-*/wasm/include | tail -1)
mkdir -p target/web-tools
# tree-sitter-sequel (SQL) also compiles tree-sitter-language's libc shims for
# tree-sitter 0.26, which now only stop the build; 0.27 has those functions, so
# compile an empty file in their place.
: > target/web-tools/empty.c
cat > target/web-tools/cc.sh <<EOF
#!/bin/sh
case "\$*" in
  *shim/musl*) exec clang "\$@" ;;
  *unsupported/tree-sitter-0.26/*)
    for a; do shift; case "\$a" in *unsupported/tree-sitter-0.26/*.c) set -- "\$@" "$PWD/target/web-tools/empty.c" ;; *) set -- "\$@" "\$a" ;; esac; done
    exec clang -I$TS_LIBC "\$@" ;;
  *) exec clang -I$TS_LIBC "\$@" ;;
esac
EOF
chmod +x target/web-tools/cc.sh
export CC_wasm32_unknown_unknown="$PWD/target/web-tools/cc.sh"
export AR_wasm32_unknown_unknown="$LLVM_AR"

# A small demo database: it is downloaded with the page, and in the browser every
# query runs on the page's one thread, so a big table would freeze the app.
# Made afresh each time but replaced only when it differs: the page builds it in,
# so a new file means compiling the app again.
if [ -z "${DB:-}" ]; then
    rm -rf target/web-tools/demo-new
    CUSTOMERS=300 ORDERS=3000 tools/make-demo.sh target/web-tools/demo-new >/dev/null
    mkdir -p target/web-tools/demo
    cmp -s target/web-tools/demo-new/shop.sqlite target/web-tools/demo/shop.sqlite || mv target/web-tools/demo-new/shop.sqlite target/web-tools/demo/shop.sqlite
    rm -rf target/web-tools/demo-new
    DB=target/web-tools/demo/shop.sqlite
fi
[ -f "$DB" ] || { echo "no database at $DB" >&2; exit 1; }
# Built into the page; opened from SQLite's memory VFS.
export LIVINGSTONE_WEB_DB="$(cd "$(dirname "$DB")" && pwd)/$(basename "$DB")"

if [ "${1:-}" = "--check" ]; then
    exec cargo check -p livingstone --target $TARGET
fi

tools/licenses.py $TARGET target/web-tools/licenses.html

# The kit shows shortcuts as ⌘R only when built for macOS, and as Win-R everywhere
# else, the browser included. The demo is of the Mac app, so build it a copy of the
# kit's kbd.rs that counts the browser as a Mac. Cargo writes the patch into
# Cargo.lock, so keep the Mac app's lockfile as it was. The copy is made again only
# when the kit's version changes, or cargo would compile it and the app every time.
KIT=$(cargo metadata --format-version 1 | python3 -c 'import json,sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"] == "gpui-component"))')
if [ "$(cat target/web-tools/gpui-component.from 2>/dev/null)" != "$KIT" ]; then
    rm -rf target/web-tools/gpui-component && cp -R "$(dirname "$KIT")" target/web-tools/gpui-component
    sed -i '' 's/target_os = "macos"/any(target_os = "macos", target_arch = "wasm32")/' target/web-tools/gpui-component/src/kbd.rs
    echo "$KIT" > target/web-tools/gpui-component.from
fi
cp Cargo.lock target/web-tools/Cargo.lock.mac
trap 'cp target/web-tools/Cargo.lock.mac Cargo.lock' EXIT
PROFILE=web
[ "${1:-}" = "--fast" ] && PROFILE=web-fast
cargo build --profile $PROFILE -p livingstone --target $TARGET --config "patch.crates-io.gpui-component.path='$PWD/target/web-tools/gpui-component'"
OUT=target/web-demo
rm -rf $OUT
wasm-bindgen --target web --no-typescript --out-dir $OUT --out-name livingstone target/$TARGET/$PROFILE/livingstone.wasm
# No wasm-opt: it makes the file a quarter smaller but not the download, which is
# what counts, and V8 compiles lazily, so start-up is no faster either. Measured
# 2026-12-21 on the release build: raw 32.1 MB against 24.0 MB with -Oz, gzip 7.7
# against 7.8 MB, brotli 5.0 against 5.4 MB, compile about 25 ms either way.
# Where the bytes are (a linker map, -C link-arg=--Map=...): half the file is
# read-only data, 12.7 MB of it the SQL grammar's parse tables, but those are mostly
# zeros and brotli to 0.24 MB. The download is about 70% code (3.5 of 5 MB), most of
# it GPUI, the kit and wgpu.
# The icons are built in (crates/app/build.rs), so the page needs no assets folder.
cp crates/app/web/index.html crates/app/web/hat.webp target/web-tools/licenses.html $OUT/
ls -l $OUT/livingstone_bg.wasm
# In two halves, which the page joins: Cloudflare takes no file over 25 MB.
split -n 2 $OUT/livingstone_bg.wasm $OUT/half-
mv $OUT/half-aa $OUT/livingstone_bg.1.wasm
mv $OUT/half-ab $OUT/livingstone_bg.2.wasm
rm $OUT/livingstone_bg.wasm
