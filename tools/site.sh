#!/bin/sh
# Put the landing page and the browser demo together in target/site/, as they go online.
#
#   tools/site.sh            # builds the demo first (several minutes)
#   tools/site.sh --no-demo  # with the demo as last built
#   npx wrangler deploy      # then puts it on livingstone.eigentaur.dev (wrangler.jsonc)
#
# Built here and not at Cloudflare: the demo needs the Rust toolchain of tools/web.sh.
set -eu
cd "$(dirname "$0")/.."

[ "${1:-}" = "--no-demo" ] || tools/web.sh
[ -f target/web-demo/livingstone_bg.1.wasm ] || { echo "no demo in target/web-demo: run without --no-demo" >&2; exit 1; }
OUT=target/site
rm -rf $OUT
mkdir -p $OUT
cp site/index.html $OUT/
cp -R site/img $OUT/img
cp -R target/web-demo $OUT/demo
find $OUT -name .DS_Store -delete
find $OUT -type f -size +25600k | grep . && { echo "over Cloudflare's 25 MB a file" >&2; exit 1; }
du -sh $OUT
