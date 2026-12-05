#!/bin/sh
# Downloads the pinned Zig release, checks it, and unpacks it into $ZIG_HOME (default
# ~/.local/share/zig/<version>); prints the path of the `zig` binary. kelpie-core's `vt` feature
# needs it to build libghostty-vt: pass it as ZIG, or as zig.path in android/local.properties.
#
# The SHA-256 sums below are those of ziglang.org's download index, whose tarballs are signed
# with Zig's release key. If minisign is installed, the signature is checked again here.
set -eu

VERSION=0.17.1
# Zig's release key (ziglang.org/download).
PUBLIC_KEY=RWSGOq2NVecA2UPNdBUZykf1CCb147pkmdtYxgb3Ti+JO/wCYvhbAb/U

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) platform=x86_64-linux sum=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;;
    Linux-aarch64) platform=aarch64-linux sum=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;;
    Darwin-arm64) platform=aarch64-macos sum=75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d ;;
    Darwin-x86_64) platform=x86_64-macos sum=9af07b20319fbd0c92ee46ad23e81d6a782b1aaea2cfb8dcbff35f1d2c7ddbb7 ;;
    *) echo "no pinned Zig $VERSION for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

dest=${ZIG_HOME:-$HOME/.local/share/zig/$VERSION}
if [ -x "$dest/zig" ] && [ "$("$dest/zig" version)" = "$VERSION" ]; then
    echo "$dest/zig"
    exit 0
fi

name=zig-$platform-$VERSION.tar.xz
url=https://ziglang.org/download/$VERSION/$name
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$name" "$url"
actual=$(sha256 "$work/$name")
if [ "$actual" != "$sum" ]; then
    echo "$name: SHA-256 mismatch (got $actual, want $sum)" >&2
    exit 1
fi
if command -v minisign >/dev/null 2>&1; then
    curl -fsSL --proto '=https' --tlsv1.2 -o "$work/$name.minisig" "$url.minisig"
    minisign -Vq -P "$PUBLIC_KEY" -m "$work/$name"
fi

mkdir -p "$work/unpacked"
tar -xJf "$work/$name" -C "$work/unpacked"
rm -rf "$dest"
mkdir -p "$(dirname "$dest")"
mv "$work/unpacked/zig-$platform-$VERSION" "$dest"
echo "$dest/zig"
