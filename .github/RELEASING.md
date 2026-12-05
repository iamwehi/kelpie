# Releasing Kelpie

A release is a `vMAJOR.MINOR.PATCH` tag. Pushing it runs
[`release.yml`](workflows/release.yml), which re-runs the checks, builds the binaries and APKs,
pushes the container image, and creates the GitHub release.

## Cut a release

1. Bump `version` in `[workspace.package]` in `Cargo.toml`, refresh `Cargo.lock` (any
   `cargo` command with `--locked` will tell you if it is stale), and bump the Android
   defaults (`versionCode`/`versionName` in `android/app/build.gradle.kts`, used by local
   and F-Droid builds; the release workflow overrides both from the tag). Commit all of it.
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

Release builds are signed when these repository secrets exist (Settings → Secrets and
variables → Actions). Create the keystore once and keep it backed up: Android only accepts
updates signed by the same key.

| Secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | `base64 < release.jks \| tr -d '\n'` |
| `ANDROID_KEYSTORE_PASSWORD` | Keystore password |
| `ANDROID_KEY_ALIAS` | Key alias |
| `ANDROID_KEY_PASSWORD` | Key password |

Without them the workflow still succeeds, but attaches the release APK as
`kelpie-<version>-unsigned.apk`. Android refuses to install an unsigned APK; it is there for
reproducible builds and for builders such as F-Droid that sign from source.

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
