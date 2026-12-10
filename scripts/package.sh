#!/bin/sh
# Packages a release build the way install.sh expects to find it:
#
#   scripts/package.sh <target> [out-dir]
#
# produces <out-dir>/track-usage-<target>.tar.gz and its .sha256 beside it.
# Used by the release workflow, and by CI to test the installer end to end.

set -eu

target=$1
out=${2:-dist}
binary="target/$target/release/track-usage"
[ -f "$binary" ] || binary="target/release/track-usage"
[ -f "$binary" ] || {
    echo "no release build found; run: cargo build --release" >&2
    exit 1
}

asset="track-usage-$target.tar.gz"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "$binary" "$stage/track-usage"
cp LICENSE "$stage/LICENSE"

mkdir -p "$out"
tar -czf "$out/$asset" -C "$stage" track-usage LICENSE
cd "$out"
if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$asset" >"$asset.sha256"
else
    shasum -a 256 "$asset" >"$asset.sha256"
fi
echo "$out/$asset"
