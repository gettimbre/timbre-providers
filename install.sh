#!/bin/sh
# Install the prebuilt Timbre provider plugins on Linux x86_64 or macOS arm64.
#
#   curl -fsSL https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.sh | sh -s -- --print-toml
#
# --print-toml       after installing, print one [providers.plugins.<id>] block
#                    per plugin to stdout, ready to append to timbre.toml;
#                    progress goes to stderr
#
# TIMBRE_PROVIDERS_VERSION
#                    release tag to install (default: the latest release)
# TIMBRE_PLUGINS_DIR where the plugins go
#                    (default: ${XDG_DATA_HOME:-$HOME/.local/share}/timbre/plugins)
# TIMBRE_PROVIDERS_BASE_URL
#                    a directory holding the archives and SHA256SUMS.txt, used
#                    instead of the release downloads; for testing this script

set -eu

repo=gettimbre/timbre-providers
print_toml=0

for arg in "$@"; do
    case "$arg" in
        --print-toml) print_toml=1 ;;
        -h | --help)
            sed -n '2,/^$/s/^# \{0,1\}//p' "$0" 2>/dev/null || true
            exit 0
            ;;
        *) printf 'timbre-providers install: unknown argument %s\n' "$arg" >&2; exit 2 ;;
    esac
done

say() {
    printf '%s\n' "$*" >&2
}

fail() {
    say "timbre-providers install: $*"
    exit 1
}

os=$(uname -s)
arch=$(uname -m)
# A shell under Rosetta reports x86_64 on an arm64 Mac.
if [ "$os" = Darwin ] && [ "$arch" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
    arch=arm64
fi
case "$os/$arch" in
    Linux/x86_64 | Linux/amd64) target=x86_64-unknown-linux-gnu ;;
    Darwin/arm64 | Darwin/aarch64) target=aarch64-apple-darwin ;;
    *) fail "no prebuilt plugins for $os $arch; build from source: https://github.com/$repo" ;;
esac

command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar >/dev/null 2>&1 || fail "tar is required"

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
    fail "sha256sum or shasum is required to verify the download"
fi

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t timbre-providers)
trap 'rm -rf "$tmp"' EXIT INT TERM

get() {
    code=$(curl -sSL -o "$2" -w '%{http_code}' "$1") || code=000
    case "$code" in
        2??) ;;
        *) fail "could not download $1 (HTTP $code)" ;;
    esac
}

version=${TIMBRE_PROVIDERS_VERSION:-}
case "$version" in "" | v*) ;; *) version=v$version ;; esac
if [ -z "$version" ] && [ -z "${TIMBRE_PROVIDERS_BASE_URL:-}" ]; then
    # github.com/<repo>/releases/latest redirects to the latest tag; unlike the
    # API it has no anonymous rate limit.
    latest=$(curl -sSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") ||
        fail "could not reach github.com"
    case "$latest" in
        */releases/tag/*) version=${latest##*/} ;;
        *) fail "$repo has no release yet" ;;
    esac
fi
[ -n "$version" ] || fail "set TIMBRE_PROVIDERS_VERSION together with TIMBRE_PROVIDERS_BASE_URL"

fetch() {
    if [ -n "${TIMBRE_PROVIDERS_BASE_URL:-}" ]; then
        get "$TIMBRE_PROVIDERS_BASE_URL/$1" "$tmp/$1"
    else
        get "https://github.com/$repo/releases/download/$version/$1" "$tmp/$1"
    fi
}

archive="timbre-providers-$version-$target.tar.gz"
say "Downloading $archive"
fetch "$archive"
fetch SHA256SUMS.txt

expected=$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1 }' "$tmp/SHA256SUMS.txt")
[ -n "$expected" ] || fail "$archive is not listed in SHA256SUMS.txt"
actual=$(sha256 "$tmp/$archive")
[ "$actual" = "$expected" ] || fail "SHA-256 mismatch for $archive: expected $expected, got $actual"
say "SHA-256 verified"

mkdir "$tmp/unpacked"
tar -xzf "$tmp/$archive" -C "$tmp/unpacked"

dir=${TIMBRE_PLUGINS_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/timbre/plugins}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd -P)

ids=
for bin in "$tmp"/unpacked/provider-*; do
    [ -f "$bin" ] || continue
    name=${bin##*/}
    # The id becomes a TOML table name below.
    case "${name#provider-}" in
        "" | [!a-z]* | *[!a-z0-9_]*) fail "unexpected file in the archive: $name" ;;
    esac
    # Copy next to the target, then rename: a running plugin keeps its old inode.
    cp "$bin" "$dir/.$name.new"
    chmod 755 "$dir/.$name.new"
    mv -f "$dir/.$name.new" "$dir/$name"
    say "Installed $dir/$name"
    ids="$ids ${name#provider-}"
done
[ -n "$ids" ] || fail "the archive holds no provider-* binaries"

# toml_str S: S as a TOML basic string.
toml_str() {
    printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g')"
}

if [ "$print_toml" = 1 ]; then
    case "$dir" in
        *[[:cntrl:]]*) fail "the plugins directory name has a control character; it cannot go into timbre.toml" ;;
    esac
    # Each id matched [a-z][a-z0-9_]* above, so splitting $ids is safe.
    for id in $ids; do
        bin="$dir/provider-$id"
        printf '[providers.plugins.%s]\nbinary = %s\nsha256 = "%s"\n\n' "$id" "$(toml_str "$bin")" "$(sha256 "$bin")"
    done
else
    say "Run again with --print-toml for the [providers.plugins.<id>] blocks to add to timbre.toml"
fi
