# Releasing Kelpie

A release is a `vMAJOR.MINOR.PATCH` tag. Pushing it runs
[`release.yml`](workflows/release.yml), which re-runs the checks, builds the binaries and APKs,
pushes the container image, and creates the GitHub release.

## Cut a release

1. Bump `version` in `[workspace.package]` in `Cargo.toml`, refresh `Cargo.lock` and
   `fuzz/Cargo.lock` (`cargo update --workspace`, once at the root and once in `fuzz/`; the
   fuzz crate has its own lock file, and CI's `--locked` fails on a stale one), and bump the
   Android defaults (`versionCode`/`versionName` in `android/app/build.gradle.kts`, used by
   local and F-Droid builds; the release workflow overrides both from the tag). Commit all of it.
   The workflow refuses a tag whose base version does not match.
2. Tag the commit (normally on `main`) and push the tag:

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. Watch the **Release** workflow. If a job failed after the tag was pushed, fix the problem
   and re-run the workflow from the Actions tab (**Run workflow**, same tag). Re-running
   re-uploads the files to the existing release with `--clobber`.

Prerelease tags (`v0.2.0-rc.1`) are allowed: the release is marked as a prerelease and does
not move the `latest` container tag. The Android `versionCode` is derived from the tag as
`major*10,000,000 + minor*100,000 + patch*100 + stage`, where `stage` is `99` for a final
release and the prerelease number (capped at `98`) otherwise.

## Artifacts

| Artifact | Contents |
|---|---|
| `kelpie-<version>-<target>.tar.gz` | `kelpie-bridge`, `kelpie-cli` and `LICENSE` for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and `aarch64-apple-darwin` |
| `kelpie-<version>.apk` | Release APK (signed when the secrets below are set, otherwise `kelpie-<version>-unsigned.apk`) |
| `kelpie-<version>-debug.apk` | Debug APK, signed with the debug key |
| `SHA256SUMS` | Hashes of every file above |
| `ghcr.io/<owner>/kelpie-bridge:<version>` | Multi-arch image for `linux/amd64` and `linux/arm64`; `latest` follows the newest final release |

## Android signing

The release APK carries a hybrid post-quantum signature
([APK Signature Scheme v3.2](https://source.android.com/docs/security/features/apksigning/v3-2)),
made with three keys:

| Key | Algorithm | Signs for |
|---|---|---|
| K0 | RSA-4096 | Android 10–16 (v3.0 block); the root of the lineage |
| C1 | RSA-4096 | Android 17+ (v3.2 block), together with PQC1 |
| PQC1 | ML-DSA-65 | Android 17+ (v3.2 block), together with C1 |

On Android 17 and later both C1 and PQC1 must verify, so a forged RSA signature alone is not
enough. Older Android versions ignore the v3.2 block and check K0. The lineages (K0 → C1 and
K0 → PQC1) give K0 no rollback capability: an update signed by K0 alone cannot replace a
hybrid-signed install on Android 17+.

The certificates and lineages are public and committed in `android/signing/`. The private keys
exist only offline and in repository secrets. Gradle builds the release APK unsigned and the
workflow signs it with apksigner's hybrid options, through
[`scripts/sign-apk.sh`](../scripts/sign-apk.sh) (apksigner from build-tools 37), which also
checks every signer against the committed certificates.

### Creating the keys (once)

Needs OpenSSL 3.5+ (for ML-DSA) and the Android SDK's build-tools 37.

```sh
scripts/android-signing-keys.sh ~/kelpie-signing   # any directory outside the repository
```

1. Back up the three `.pk8` files offline (for example in a password manager). Without them no
   update can be installed over the app; anyone who has them can publish updates as Kelpie.
2. Commit `android/signing/`.
3. Add the keys as repository secrets (Settings → Secrets and variables → Actions), using the
   commands the script prints:

| Secret | Value |
|---|---|
| `ANDROID_SIGNING_K0` | `base64 < k0.pk8` |
| `ANDROID_SIGNING_C1` | `base64 < c1.pk8` |
| `ANDROID_SIGNING_PQC1` | `base64 < pqc1.pk8` |

Without them the workflow still succeeds, but attaches the release APK as
`kelpie-<version>-unsigned.apk`. Android refuses to install an unsigned APK; it is there for
reproducible builds and for builders such as F-Droid that sign from source.

To sign a release APK by hand: `scripts/sign-apk.sh app-release-unsigned.apk kelpie.apk ~/kelpie-signing`.

## Container package visibility

The first push creates a private GHCR package. To let anyone pull the image, open the
`kelpie-bridge` package in the account's or organisation's **Packages** settings and change
its visibility. The workflow authenticates with `GITHUB_TOKEN` and the `packages: write`
permission, so no personal access token is needed.

## Running the image

The image contains the bridge daemon and herdr 0.9.5 (which the live terminal runs), but not
sshd. Mount the herdr socket, a config directory, and a directory for the bridge's API socket;
the default API socket is `$XDG_RUNTIME_DIR/kelpie/bridge.sock` with
`XDG_RUNTIME_DIR=/run/kelpie`:

```sh
# The bridge runs as uid 1000 inside the image; make the host socket directory writable by it.
sudo install -d -o 1000 -g 1000 /run/kelpie
docker volume create kelpie-config
docker run --rm -v kelpie-config:/home/kelpie/.config/kelpie \
  ghcr.io/iamwehi/kelpie-bridge:latest init --label my-server
docker run -d --name kelpie-bridge --restart unless-stopped \
  -v kelpie-config:/home/kelpie/.config/kelpie \
  -v /run/kelpie:/run/kelpie \
  -v /run/user/1000/herdr:/run/herdr \
  -e HERDR_SOCKET_PATH=/run/herdr/herdr.sock \
  ghcr.io/iamwehi/kelpie-bridge:latest
```

The host path in the API socket must be the same inside and outside the container, because
`kelpie-bridge pair` puts it in the pairing code the phone uses. Create a host directory that
matches, and run `pair` with the same mounts:

```sh
docker run --rm -it \
  -v kelpie-config:/home/kelpie/.config/kelpie \
  -v /run/kelpie:/run/kelpie \
  -v "$HOME/.ssh/authorized_keys:/home/kelpie/.ssh/authorized_keys" \
  ghcr.io/iamwehi/kelpie-bridge:latest \
  pair --user "$USER" --host <address the phone uses> --port 22
```

For a turnkey Linux machine with sshd, herdr and the bridge already wired together, use
`tools/test-host` (README) as a starting point instead.
