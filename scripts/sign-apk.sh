#!/bin/sh
# Signs a release APK with Kelpie's hybrid post-quantum identity (scripts/android-signing-keys.sh),
# then checks the result: the v3.0 block signed by K0 for Android 10-16, and the v3.2 block signed
# by C1 (RSA) and PQC1 (ML-DSA-65) for Android 17+, each by the committed certificate.
#
# Usage: scripts/sign-apk.sh <unsigned.apk> <signed.apk> <private key directory>
#
# The private key directory holds k0.pk8, c1.pk8 and pqc1.pk8. Certificates and lineages come
# from android/signing/ ($KELPIE_SIGNING_DIR). Needs apksigner from build-tools 37 or later
# ($APKSIGNER, default: build-tools 37.0.0 in $ANDROID_HOME).
set -eu

if [ $# -ne 3 ]; then
    echo "usage: $0 <unsigned.apk> <signed.apk> <private key directory>" >&2
    exit 2
fi
in=$1 out=$2 keys=$3
root=$(cd "$(dirname "$0")/.." && pwd)
public=${KELPIE_SIGNING_DIR:-$root/android/signing}
apksigner=${APKSIGNER:-${ANDROID_HOME:?set ANDROID_HOME or APKSIGNER}/build-tools/37.0.0/apksigner}

# Never leave an APK behind that failed to sign or to check.
done=
trap '[ -n "$done" ] || rm -f "$out"' EXIT

"$apksigner" sign --in "$in" --out "$out" \
    --key "$keys/k0.pk8" --cert "$public/k0.cert.pem" \
    --next-signer --key "$keys/c1.pk8" --cert "$public/c1.cert.pem" \
    --signer-lineage "$public/c1.lineage" --hybrid-signer-role classical \
    --next-signer --key "$keys/pqc1.pk8" --cert "$public/pqc1.cert.pem" \
    --signer-lineage "$public/pqc1.lineage" --hybrid-signer-role pqc

# SHA-256 of a PEM certificate's DER encoding, as apksigner prints it. No OpenSSL: older ones
# can't parse an ML-DSA certificate.
digest() {
    der=$(mktemp)
    sed '/-----/d' "$1" | base64 -d > "$der"
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$der" | cut -d' ' -f1
    else shasum -a 256 "$der" | cut -d' ' -f1; fi
    rm -f "$der"
}

fail() {
    echo "sign-apk: $1" >&2
    printf '%s\n' "$report" >&2
    exit 1
}

report=$("$apksigner" verify -v --print-certs "$out") || fail "the signed APK does not verify"
for line in \
    "Verified using v3 scheme (APK Signature Scheme v3): true" \
    "Verified using v3.2 scheme (APK Signature Scheme v3.2): true" \
    "V3.0 Signer: certificate SHA-256 digest: $(digest "$public/k0.cert.pem")"; do
    printf '%s\n' "$report" | grep -qxF "$line" || fail "expected \"$line\""
done
for role in "Classical c1" "PQC pqc1"; do
    set -- $role
    want=$(digest "$public/$2.cert.pem")
    printf '%s\n' "$report" |
        grep -qE "^V3\.2 Hybrid $1 Signer: .* certificate SHA-256 digest: $want\$" ||
        fail "expected the v3.2 $1 signer to be $2 ($want)"
done

# Android 10-16 must accept it without v3.2.
"$apksigner" verify --min-sdk-version 29 --max-sdk-version 36 "$out" ||
    fail "does not verify for Android 10-16"

printf '%s\n' "$report" | grep -E '^(Verified using v3|V3\.0 Signer: certificate (DN|SHA-256)|V3\.2 Hybrid .* certificate (DN|SHA-256))'
done=1
