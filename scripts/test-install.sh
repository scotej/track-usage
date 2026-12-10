#!/bin/sh
# Tests install.sh end to end, without the network: builds a release binary,
# packages it the way a release does, and installs it into a throwaway home.
#
#   sh scripts/test-install.sh
#
# CI runs this on Linux and macOS. On Linux it builds the static musl binary,
# because that's the one people actually download.

# The tildes further down are literal text we expect to find, not paths.
# shellcheck disable=SC2088

set -eu

cd "$(dirname "$0")/.."

case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-musl ;;
    Linux-aarch64) target=aarch64-unknown-linux-musl ;;
    *) echo "no release target for this machine" >&2 && exit 1 ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
home=$work/home
mkdir -p "$home"

step() {
    printf '\n== %s\n' "$*"
}

# Everything below runs with a fake HOME and a bare PATH.
sandboxed() {
    env -i HOME="$home" PATH=/usr/bin:/bin NO_COLOR=1 "$@"
}

# expect "what should be true" command...
expect() {
    what=$1
    shift
    if ! "$@"; then
        echo "FAILED: $what" >&2
        exit 1
    fi
}

absent() {
    if [ -e "$1" ]; then
        echo "FAILED: $1 should not exist" >&2
        exit 1
    fi
}

step "build and package $target"
command -v rustup >/dev/null 2>&1 && rustup target add "$target" >/dev/null
cargo build --release --locked --target "$target"
sh scripts/package.sh "$target" "$work/dist" >/dev/null
base="file://$work/dist"

step "a corrupt download is refused"
mkdir "$work/bad"
cp "$work/dist"/* "$work/bad/"
echo tampered >>"$work/bad/track-usage-$target.tar.gz"
if sandboxed TRACK_USAGE_BASE_URL="file://$work/bad" sh install.sh 2>"$work/err"; then
    echo "FAILED: a tampered archive was installed" >&2
    exit 1
fi
expect "it says why" grep -q "match its checksum" "$work/err"
absent "$home/.local/bin/track-usage"
absent "$home/.claude/settings.json"

step "install, the way curl | sh runs it"
mkdir -p "$home/.claude"
printf '{\n  "model": "opus",\n  "statusLine": {\n    "type": "command",\n    "command": "old-status-line"\n  }\n}\n' >"$home/.claude/settings.json"
cp "$home/.claude/settings.json" "$work/settings.before"
sandboxed TRACK_USAGE_BASE_URL="$base" sh <install.sh
expect "the binary is installed" test -x "$home/.local/bin/track-usage"
expect "the hook is set" grep -q '"command": "~/.local/bin/track-usage statusline"' "$home/.claude/settings.json"
expect "other settings survive" grep -q '"model": "opus"' "$home/.claude/settings.json"

step "the hook renders a line"
now=$(date +%s)
payload=$(printf '{"session_id":"11111111-1111-4111-8111-111111111111","workspace":{"current_dir":"%s/code"},"cost":{"total_cost_usd":0.42,"total_duration_ms":3600000},"context_window":{"remaining_percentage":47},"rate_limits":{"five_hour":{"used_percentage":62,"resets_at":%s}}}' "$home" "$((now + 7230))")
hook=$(sed -n 's/.*"command": "\(.*\)".*/\1/p' "$home/.claude/settings.json")
line=$(printf '%s' "$payload" | sandboxed /bin/sh -c "$hook")
echo "$line"
expect "the line is right" test "$line" = "~/code | ctx 47% | 5h 38% left (2h00m) | \$0.42"

step "doctor agrees"
sandboxed "$home/.local/bin/track-usage" doctor

step "installing again updates in place"
sandboxed TRACK_USAGE_BASE_URL="$base" sh install.sh | tee "$work/again"
expect "it notices it's already hooked up" grep -q "already your Claude Code status line" "$work/again"

step "TRACK_USAGE_NO_HOOK and TRACK_USAGE_BIN_DIR are honoured"
other=$work/other-home
mkdir -p "$other"
env -i HOME="$other" PATH=/usr/bin:/bin TRACK_USAGE_NO_HOOK=1 TRACK_USAGE_BIN_DIR="$other/tools" \
    TRACK_USAGE_BASE_URL="$base" sh install.sh
expect "the binary went where it was told" test -x "$other/tools/track-usage"
absent "$other/.claude/settings.json"

step "uninstall puts everything back"
sandboxed "$home/.local/bin/track-usage" uninstall
expect "settings.json is back as it was" cmp -s "$home/.claude/settings.json" "$work/settings.before"
absent "$home/.local/bin/track-usage"
absent "$home/.config/track-usage"
absent "$home/.local/state/track-usage"

printf '\nThe installer works.\n'
