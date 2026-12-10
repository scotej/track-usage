#!/bin/sh
# Installs track-usage, a status line for Claude Code.
# https://github.com/scotej/track-usage
#
#   curl -fsSL https://raw.githubusercontent.com/scotej/track-usage/main/install.sh | sh
#
# It downloads the build for this machine from GitHub Releases, checks it
# against the published checksum, puts it in ~/.local/bin and points Claude
# Code at it. Nothing needs sudo. Running it again updates in place.
#
# A few environment variables change what it does:
#
#   TRACK_USAGE_VERSION    a release tag such as v0.1.0 (default: the latest)
#   TRACK_USAGE_BIN_DIR    where the binary goes (default: ~/.local/bin)
#   TRACK_USAGE_NO_HOOK    set to 1 to leave Claude Code's settings alone
#   TRACK_USAGE_BASE_URL   fetch the files from here instead of GitHub

set -eu

REPO="scotej/track-usage"

fail() {
    printf 'track-usage: %s\n' "$*" >&2
    exit 1
}

have() {
    command -v "$1" >/dev/null 2>&1
}

# Works out which build this machine needs, e.g. aarch64-apple-darwin.
detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin)
            os=apple-darwin
            # A shell running under Rosetta says x86_64 on Apple silicon.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
                arch=arm64
            fi
            ;;
        Linux)
            os=unknown-linux-musl
            ;;
        *)
            fail "there's no build for $os yet. It runs on macOS and Linux."
            ;;
    esac
    case "$arch" in
        arm64 | aarch64) arch=aarch64 ;;
        x86_64 | amd64) arch=x86_64 ;;
        *)
            fail "there's no build for $arch yet. If you have Rust, this works anywhere:
  cargo install --git https://github.com/$REPO"
            ;;
    esac
    printf '%s-%s\n' "$arch" "$os"
}

download() {
    if have curl; then
        curl -fsSL --retry 2 "$1" -o "$2"
    elif have wget; then
        wget -q "$1" -O "$2"
    else
        fail "this needs curl or wget to download the release."
    fi
}

# Shows a path the way people write it, with ~ for the home directory.
pretty() {
    case "$1" in
        "$HOME"/*) printf '~%s' "${1#"$HOME"}" ;;
        *) printf '%s' "$1" ;;
    esac
}

sha256() {
    if have sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif have shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

main() {
    [ -n "${HOME:-}" ] || fail "HOME isn't set, so there's nowhere to install to."
    target=$(detect_target)
    version=${TRACK_USAGE_VERSION:-latest}
    bin_dir=${TRACK_USAGE_BIN_DIR:-$HOME/.local/bin}
    asset="track-usage-$target.tar.gz"

    if [ -n "${TRACK_USAGE_BASE_URL:-}" ]; then
        base=${TRACK_USAGE_BASE_URL%/}
    elif [ "$version" = latest ]; then
        base="https://github.com/$REPO/releases/latest/download"
    else
        base="https://github.com/$REPO/releases/download/$version"
    fi

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t track-usage)
    trap 'rm -rf "$tmp"' EXIT

    download "$base/$asset" "$tmp/$asset" ||
        fail "couldn't download $base/$asset
Check your connection, or that this release exists: https://github.com/$REPO/releases"
    download "$base/$asset.sha256" "$tmp/$asset.sha256" ||
        fail "couldn't download the checksum for $asset, so the download can't be verified."

    expected=$(cut -d ' ' -f 1 <"$tmp/$asset.sha256")
    actual=$(sha256 "$tmp/$asset")
    if [ -z "$actual" ]; then
        fail "this needs sha256sum or shasum to verify the download."
    elif [ "$expected" != "$actual" ]; then
        fail "the download doesn't match its checksum, so nothing was installed.
  expected $expected
  got      $actual"
    fi

    tar -xzf "$tmp/$asset" -C "$tmp"
    [ -f "$tmp/track-usage" ] || fail "the release archive didn't contain track-usage."

    # Copy next to the destination, then rename over it. A status line that's
    # mid-render keeps the old file and the next one gets the new.
    mkdir -p "$bin_dir"
    cp "$tmp/track-usage" "$bin_dir/.track-usage.$$"
    chmod 755 "$bin_dir/.track-usage.$$"
    mv -f "$bin_dir/.track-usage.$$" "$bin_dir/track-usage"

    installed=$("$bin_dir/track-usage" --version) ||
        fail "$bin_dir/track-usage was installed but won't run on this machine."
    printf 'Installed %s to %s\n\n' "$installed" "$(pretty "$bin_dir/track-usage")"

    if [ "${TRACK_USAGE_NO_HOOK:-0}" = 1 ]; then
        printf 'Left Claude Code alone, as asked. To hook it up later:\n\n  %s install\n' "$(pretty "$bin_dir/track-usage")"
    else
        "$bin_dir/track-usage" install
    fi

    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *)
            # Written with $HOME so the line still works if the profile is shared.
            case "$bin_dir" in
                "$HOME"/*) shown="\$HOME${bin_dir#"$HOME"}" ;;
                *) shown=$bin_dir ;;
            esac
            printf '\n%s is not on your PATH yet. The status line works without it,\n' "$(pretty "$bin_dir")"
            printf 'but to run track-usage by name, add this to your shell profile:\n\n'
            case "${SHELL:-}" in
                */fish) printf '  fish_add_path %s\n' "$shown" ;;
                # The $PATH here is meant literally: it's a line for their profile.
                # shellcheck disable=SC2016
                *) printf '  export PATH="%s:$PATH"\n' "$shown" ;;
            esac
            ;;
    esac
}

main "$@"
