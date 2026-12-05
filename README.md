# Kelpie

Monitor and drive coding agents running in [herdr](https://herdr.dev) on several machines, from an
Android phone.

- **kelpie-bridge** (Rust) runs on each machine (Linux x86_64/aarch64, macOS aarch64), talks to herdr's
  socket API, and serves a small HTTP API on a unix socket that the app reaches over SSH
  (post-quantum key exchange preferred).
- **The Android app** (Kotlin, Jetpack Compose, Material 3) shows every agent on every paired machine,
  receives UnifiedPush notifications when an agent is blocked, done or failing, lets you reply, and
  opens a full terminal rendered with libghostty-vt.

No Google services, no Tailscale, no proprietary dependencies.

**Status:** early development (milestone M3.5: pairing, inbox, replying to agents, starting new
sessions, tablet and foldable layouts).

## Layout

| Path | What |
|---|---|
| `crates/kelpie-proto` | Bridge API types (v1) |
| `crates/kelpie-herdr` | herdr socket client |
| `crates/kelpie-bridge` | Bridge daemon and CLI |
| `crates/kelpie-core` | Client library for the app (UniFFI): transports, host manager, terminal |
| `crates/kelpie-cli` | Desktop test client |
| `android/` | Android app; Gradle builds `kelpie-core` with cargo-ndk |
| `tools/` | Demo agent and a podman test host (`tools/test-host`) |
| `assets/icon/` | Launcher icon sources (SVG); the Android vector drawables carry the same paths |
| `docs/` | [ROADMAP](docs/ROADMAP.md), [VERIFY](docs/VERIFY.md), [VERSIONS](docs/VERSIONS.md) |

## Building

Toolchain versions are listed in [docs/VERSIONS.md](docs/VERSIONS.md); `rust-toolchain.toml` pins Rust.

```sh
cargo build --workspace
cargo deny check                     # license / advisory gate

cd android
./gradlew check assembleDebug        # needs Android SDK 37, NDK r30 and cargo-ndk
```

## Pairing a machine with the app

The machine needs sshd running and reachable from the phone (on macOS: System Settings › General ›
Sharing › Remote Login, allowed for your user only).

```sh
kelpie-bridge init && kelpie-bridge run      # once; keep `run` going (service install comes in M6)
kelpie-bridge pair                           # add --via user@jump:22 for a jump host
```

`pair` prints a QR code. In the app: Add host, scan it (or paste the text under it). The app then
shows its own key: paste it into the waiting `pair`, which adds it to `~/.ssh/authorized_keys`
restricted to forwarding, so the phone can reach the bridge but never gets a shell.

The app's "+" starts a new agent session on a host: a new herdr workspace (or a tab in an existing
one) in a directory you pick, with an optional first message. "Close session" in an agent's menu
stops it and closes its pane (and its tab or workspace, if nothing else is open there). To turn
starting sessions off or limit the agents, edit the bridge's `config.toml`:

```toml
[sessions]
enabled = true
agents = ["claude", "codex"]    # default: every agent herdr can start
```

The paperclip next to the reply field sends an image or file to the host and puts its path there
into your reply, for the agent to read. Files travel in 1 MiB chunks, resuming where they stopped
if the connection drops, and go to a private temporary directory (`kelpie-uploads-<uid>` under
`$TMPDIR` or `/tmp`), where they are removed after a week. The size limit is set per host:

```toml
[uploads]
enabled = true
max_mb = 25
```

For Claude Code the app shows the conversation as messages instead of terminal text: the bridge
reads the transcript Claude Code keeps under `~/.claude/projects`. Other agents, and anything the
bridge cannot read, show the terminal as before, and a button in the agent's screen switches
between the two. To keep the bridge from reading transcripts:

```toml
[transcripts]
enabled = false
```

No real agent handy? Run `tools/demo-agent/demo-agent.sh` in a herdr pane: it works for a few
seconds, then waits for a y/n answer. `tools/test-host` builds a Linux container with sshd, herdr
and the bridge, to try several machines at once; it has a stand-in `claude` for trying new
sessions without a real agent.

## Trying it from a desktop

```sh
kelpie-bridge init && kelpie-bridge run      # on the machine running herdr
kelpie-cli local watch                       # same machine

kelpie-cli keygen ~/.config/kelpie/device    # prints the public key to authorize on each host
kelpie-cli ssh --key ~/.config/kelpie/device \
    --via ann@jump.example.org=SHA256:… \
    --socket /run/user/1000/kelpie/bridge.sock \
    ann@devbox.lan=SHA256:… watch
```

Host keys are pinned: get a fingerprint with `ssh-keyscan -t ed25519 HOST | ssh-keygen -lf -`.
Post-quantum key exchange (`mlkem768x25519-sha256`) is used whenever the server offers it;
`--require-pq` refuses anything else.

## License

AGPL-3.0-or-later. Dependencies are restricted to OSI-approved licenses, and CI enforces this.
