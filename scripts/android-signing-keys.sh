#!/bin/sh
# Creates Kelpie's Android release signing identity, hybrid post-quantum from the first release
# (APK Signature Scheme v3.2, Android 17+):
#
#   K0    RSA-4096    signs for Android 10-16 (v3.0 block); the root of the lineage
#   C1    RSA-4096    } sign together for Android 17+ (v3.2 block); both must verify
#   PQC1  ML-DSA-65   }
#
# v3.2 needs C1 and PQC1 to descend from K0, so this also writes the lineages K0 -> C1 and
# K0 -> PQC1. K0 gets no rollback capability: an update signed by K0 alone cannot replace a
# hybrid-signed install on Android 17+, so breaking RSA does not let anyone take over those.
#
# Usage: scripts/android-signing-keys.sh <directory for the private keys>
#
# The private keys (k0.pk8, c1.pk8, pqc1.pk8: unencrypted PKCS#8 DER) go into that directory,
# which must be outside the repository. Back them up offline: without them no update can be
# installed over the app. The certificates and lineages are public (every signed APK carries
# them) and go into android/signing/, to be committed; scripts/sign-apk.sh signs with them.
#
# Needs OpenSSL 3.5 or later (ML-DSA; $OPENSSL, default `openssl`) and apksigner from Android
# build-tools 37 or later ($APKSIGNER, default: build-tools 37.0.0 in $ANDROID_HOME or in the
# sdk.dir of android/local.properties).
set -eu

if [ $# -ne 1 ]; then
    echo "usage: $0 <directory for the private keys, outside the repository>" >&2
    exit 2
fi
root=$(cd "$(dirname "$0")/.." && pwd)
public=$root/android/signing
openssl=${OPENSSL:-openssl}

created=
[ -d "$1" ] || created=1
mkdir -p "$1"
keys=$(cd "$1" && pwd)
case "$keys/" in
    "$root"/*)
        [ -z "$created" ] || rmdir "$keys"
        echo "$keys is inside the repository; put the private keys elsewhere" >&2
        exit 1
        ;;
esac
for f in "$keys/k0.pk8" "$keys/c1.pk8" "$keys/pqc1.pk8" "$public/k0.cert.pem"; do
    if [ -e "$f" ]; then
        echo "$f already exists; refusing to replace a signing identity" >&2
        exit 1
    fi
done

if ! "$openssl" list -signature-algorithms 2>/dev/null | grep -q 'ML-DSA-65'; then
    echo "$openssl has no ML-DSA-65; install OpenSSL 3.5+ and set OPENSSL" >&2
    exit 1
fi

apksigner=${APKSIGNER:-}
if [ -z "$apksigner" ]; then
    sdk=${ANDROID_HOME:-}
    if [ -z "$sdk" ] && [ -f "$root/android/local.properties" ]; then
        sdk=$(sed -n 's/^sdk\.dir=//p' "$root/android/local.properties")
    fi
    apksigner=$sdk/build-tools/37.0.0/apksigner
fi
if [ ! -x "$apksigner" ]; then
    echo "no apksigner at '$apksigner'; set APKSIGNER (build-tools 37+)" >&2
    exit 1
fi

umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# name algorithm-options subject
make_key() {
    # shellcheck disable=SC2086 # $2 is a list of options
    "$openssl" genpkey -quiet $2 -out "$work/$1.key.pem"
    "$openssl" pkcs8 -topk8 -nocrypt -in "$work/$1.key.pem" -outform DER -out "$keys/$1.pk8"
    # Android ignores certificate validity; ~27 years keeps other tools quiet.
    "$openssl" req -x509 -new -key "$work/$1.key.pem" -subj "$3" -days 10000 \
        -out "$work/$1.cert.pem"
}
make_key k0 "-algorithm RSA -pkeyopt rsa_keygen_bits:4096" "/CN=Kelpie/OU=K0 (Android 10-16)"
make_key c1 "-algorithm RSA -pkeyopt rsa_keygen_bits:4096" "/CN=Kelpie/OU=C1 (hybrid classical)"
make_key pqc1 "-algorithm ML-DSA-65" "/CN=Kelpie/OU=PQC1 (hybrid ML-DSA-65)"

for new in c1 pqc1; do
    "$apksigner" rotate --out "$work/$new.lineage" \
        --old-signer --key "$keys/k0.pk8" --cert "$work/k0.cert.pem" \
        --new-signer --key "$keys/$new.pk8" --cert "$work/$new.cert.pem"
done

umask 022
mkdir -p "$public"
for f in k0.cert.pem c1.cert.pem pqc1.cert.pem c1.lineage pqc1.lineage; do
    install -m 0644 "$work/$f" "$public/$f"
done

cat <<EOF

Private keys (back these up offline, then keep them out of the repository):
  $keys/k0.pk8
  $keys/c1.pk8
  $keys/pqc1.pk8

Public certificates and lineages, to commit:
  android/signing/{k0,c1,pqc1}.cert.pem
  android/signing/{c1,pqc1}.lineage

Give the release workflow the keys:
  base64 < "$keys/k0.pk8" | gh secret set ANDROID_SIGNING_K0
  base64 < "$keys/c1.pk8" | gh secret set ANDROID_SIGNING_C1
  base64 < "$keys/pqc1.pk8" | gh secret set ANDROID_SIGNING_PQC1
EOF
