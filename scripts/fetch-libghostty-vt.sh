#!/bin/sh
# Downloads the pinned libghostty-vt release (source + Zig dependencies), checks it, and unpacks it
# into third_party/libghostty-vt/, where kelpie-core's `vt` feature builds it with Zig.
#
# The SHA-256 sums below were taken from tarballs whose minisign signatures were verified against
# Ghostty's release key. If minisign is installed, the signatures are checked again here.
set -eu

VERSION=1.0.2
SOURCE_SHA256=1dcafa8a3357f3a6bbf4f2696e61de611400c5469518716793dfffd35f008b3e
DEPS_SHA256=c56156dbea82fdf71f13bf0d704cdf4393b6a04208d7f9691e0d7f60c7f9ca4d
# Ghostty's release key (PACKAGING-LIBGHOSTTY.md).
PUBLIC_KEY=RWQlAjJC23149WL2sEpT/l0QKy7hMIFhYdQOFy0Z7z7PbneUgvlsnYcV
BASE=https://release.files.ghostty.org/libghostty-vt/$VERSION

root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/third_party/libghostty-vt
if [ -f "$dest/libghostty-vt-$VERSION/LIB_VERSION" ] && [ -d "$dest/libghostty-vt-$VERSION-deps" ]; then
    echo "libghostty-vt $VERSION is already in $dest"
    exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

fetch() { # name expected-sha256
    curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$1" "$BASE/$1"
    actual=$(sha256 "$work/$1")
    if [ "$actual" != "$2" ]; then
        echo "$1: SHA-256 mismatch (got $actual, want $2)" >&2
        exit 1
    fi
    if command -v minisign >/dev/null 2>&1; then
        curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$1.minisig" "$BASE/$1.minisig"
        minisign -Vq -P "$PUBLIC_KEY" -m "$work/$1"
    fi
}

fetch "libghostty-vt-$VERSION.tar.gz" "$SOURCE_SHA256"
fetch "libghostty-vt-$VERSION-deps.tar.gz" "$DEPS_SHA256"

rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$work/libghostty-vt-$VERSION.tar.gz" -C "$dest"
tar -xzf "$work/libghostty-vt-$VERSION-deps.tar.gz" -C "$dest"
echo "libghostty-vt $VERSION unpacked into $dest"
