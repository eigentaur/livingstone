#!/bin/sh
# Get a release ready: the checks, new pictures, the landing page and the browser demo.
#
#   tools/release.sh               # the version is the one in Cargo.toml
#
# Nothing leaves this Mac. It ends with the commands that publish, for you to run.
# GitHub builds the app itself, from the tag (.github/workflows/release.yml).
set -eu
cd "$(dirname "$0")/.."
# A Mac that falls asleep stalls the keyboard checks.
[ -n "${LIVINGSTONE_AWAKE:-}" ] || LIVINGSTONE_AWAKE=1 exec caffeinate -i "$0" "$@"

stop() { echo "release: $1" >&2; exit 1; }
step() { printf '\n== %s\n' "$1"; }

step "Ready to start?"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TAG=v$VERSION
[ "$(git branch --show-current)" = main ] || stop "not on main"
# The pictures may differ: an earlier run of this took them.
[ -z "$(git status --porcelain | grep -v ' site/img/customers')" ] || stop "there are uncommitted changes"
awk -v heading="## $VERSION" '$0 == heading { on = 1; next } /^## / { on = 0 } on' CHANGELOG.md | grep -q '[^[:space:]]' || stop "CHANGELOG.md has no notes under \"## $VERSION\""
REMOTE_TAG=$(git ls-remote --tags origin "$TAG") || stop "can't reach origin"
[ -z "$REMOTE_TAG$(git tag -l "$TAG")" ] || stop "$TAG exists already: set a new version in Cargo.toml"
for TOOL in cwebp timeout wasm-bindgen npx; do
    command -v $TOOL >/dev/null || stop "$TOOL missing"
done
[ -f demo/shop.sqlite ] || tools/make-demo.sh >/dev/null
echo "Livingstone $VERSION"

step "Checks"
tools/features.py --check
cargo clippy -q --locked --workspace --all-targets -- -D warnings
cargo test -q --locked --workspace
tools/keys-check.sh

step "Pictures"
tools/screenshots.sh

step "Landing page and browser demo"
tools/site.sh

step "Ready. Nothing is published yet"
[ -n "${LIVINGSTONE_TEST_PG:-}" ] || echo "Postgres tests skipped: LIVINGSTONE_TEST_PG isn't set (CONTRIBUTING.md)."
cat <<END
Look at the page and the demo:
    python3 -m http.server -d target/site 8766     # http://localhost:8766
END
if [ -n "$(git status --porcelain)" ]; then
    cat <<END
The pictures changed. Look at them, then commit them:
    git commit -m "Pictures for $VERSION" site/img
END
fi
cat <<END
Publish, in this order:
    git tag $TAG && git push origin main $TAG      # GitHub builds the app: a draft release
    gh release edit $TAG --draft=false             # once you have tried the app in the draft
    npx wrangler deploy                            # the landing page and the demo
END
