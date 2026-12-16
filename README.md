# Kelpie

Monitor and drive coding agents running in [herdr](https://herdr.dev), or in the Herdr desktop
app, on several machines, from an Android phone.

- **kelpie-bridge** (Rust) runs on each machine (Linux x86_64/aarch64, macOS aarch64), talks to herdr's
  socket API (or herdr-core's, behind the desktop app), and serves a small HTTP API on a unix socket that the app reaches over SSH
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
| `crates/kelpie-herdr` | herdr and herdr-core socket clients |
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

Tagged releases (`v0.1.0`) publish `kelpie-bridge` and `kelpie-cli` tarballs for Linux
x86_64/aarch64 and macOS arm64, a multi-arch `ghcr.io/<owner>/kelpie-bridge` image, and APKs.
Maintainers: see [.github/RELEASING.md](.github/RELEASING.md).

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

### herdr or the Herdr desktop app

herdr and the Herdr desktop app are separate programs: the desktop app runs its terminals in
herdr-core (`hc`), with its own socket. The bridge talks to one of them, chosen in `config.toml`:

```toml
backend = "auto"    # "herdr", "herdr-core", or "auto": herdr-core when it is installed, else herdr

[herdr_core]
# socket = "/path/to/default.sock"   # default: ~/.local/state/herdr-core/default/default.sock
# program = "/path/to/hc"            # for the live terminal; default: hc on PATH, else ~/.local/bin/hc
```

With herdr-core, the app shows every terminal whose program reports a status, under the desktop
app's space and tab names; sessions started from the phone open as new spaces or tabs there, and
the live terminal is `hc attach`. nanocode reports no status: the bridge shows the terminals it
runs in (however it was started, `nanocode` or `nc`), working while a turn is in flight and done
when one ends, as its session's log (`~/.nanocode/sessions`, or under `$NANOCODE_HOME`) says. herdr
does not know nanocode, so on herdr it is neither listed nor started. `kelpie-bridge doctor` says
which one the bridge uses and whether it answers.

### Sessions, files, transcripts, notifications

The app's "+" starts a new agent session on a host: a new herdr workspace (or a tab in an existing
one; on herdr-core a space or tab in the desktop app) in a directory you pick, with an optional
first message. It offers only the agents installed on the host: those the user's shell finds
(checked again after a minute). Agents that take a model on their command line (Claude Code, Codex,
opencode, pi, Gemini, Cursor, Copilot, Qwen, Hermes and nanocode) can be started with another model
than their default: the form suggests the ones named in the agent's own settings on the host (for
nanocode, the one `nanocode default` saved), or any name can be typed. nanocode is given the first
message on its command line, as it starts. When Hermes has several profiles (`~/.hermes/profiles`),
the form also offers a choice of profile, the one `hermes profile use` picked first. "Terminal"
opens a plain shell there instead, straight into the live terminal; it is listed with the agents
until it ends. "Close session" in an agent's menu stops it and closes its pane (and its tab or
workspace, if nothing else is open there); shells started from the app close the same way, other
shells cannot be closed from the phone. Holding a session in the inbox selects it; tap others to
add them, then close them all at once. To turn starting sessions off or limit what can be started,
edit the bridge's `config.toml`:

```toml
[sessions]
enabled = true
agents = ["claude", "codex", "shell"]   # default: every agent the backend can start, and a shell
```

On herdr the bridge keeps the shells it started in `shells.json` next to its `config.toml`, so
they stay listed after a restart; on herdr-core they carry a `kelpie.session` label instead.

The paperclip next to the reply field sends an image or file to the host and puts its path there
into your reply, for the agent to read. Files travel in 1 MiB chunks, resuming where they stopped
if the connection drops, and go to a private temporary directory (`kelpie-uploads-<uid>` under
`$TMPDIR` or `/tmp`), where they are removed after a week. The size limit is set per host:

```toml
[uploads]
enabled = true
max_mb = 25
```

For Claude Code, Codex, pi, opencode, Hermes and nanocode the app shows the conversation as
messages instead of terminal text: the bridge reads the record each agent keeps of it
(`~/.claude/projects`, `~/.codex/sessions`, `~/.pi/agent/sessions`, opencode's and Hermes'
databases, `~/.nanocode/sessions`; nanocode's is the session its process owns). herdr's integration
for the agent (`herdr integration`) tells the bridge which conversation a pane holds; without it
(and on herdr-core), the bridge finds it from the agent's process: the session file it has open, or
the newest one of its directory written since it started (for opencode, the session whose title it
shows; for Hermes, the session of its directory active since it started, in any profile's
database). Where a pi conversation was branched, a switcher shows the other branches. When Claude
Code asks questions (its multiple-choice picker), they show as a form: pick the answers and submit,
or "Chat about this" to talk them over instead. Other agents, and anything the bridge cannot read,
show the terminal as before, and a button in the agent's screen switches between the two. To keep
the bridge from reading transcripts:

```toml
[transcripts]
enabled = false
```

Notifications use [UnifiedPush](https://unifiedpush.org): install a distributor app such as
[ntfy](https://f-droid.org/packages/io.heckel.ntfy/) on the phone, and the app registers with
every host that offers push (Settings › Notifications shows each host and can send a test). Each
host keeps one endpoint per phone, so several phones are notified side by side. Messages are
encrypted for the phone (RFC 8291), so the push server cannot read them. A host notifies when an
agent needs you, fails or finishes, once that has lasted a few seconds:

```toml
[push]
enabled = true
notify = ["blocked", "error", "done"]
debounce_secs = 5
excerpt = true          # include the last lines of a blocked agent's screen
allow_http = false      # true to accept http:// endpoints, e.g. ntfy on the local network
# contact = "mailto:you@example.org"   # VAPID contact some push services ask for
```

The host's push key and the phones' endpoints are kept in `push.json` next to `config.toml`.

No real agent handy? Run `tools/demo-agent/demo-agent.sh` in a herdr pane: it works for a few
seconds, then waits for a y/n answer. `tools/test-host` builds a Linux container with sshd, herdr
and the bridge, to try several machines at once; it has a stand-in `claude` for trying new
sessions without a real agent.

## An agent that watches the others

`kelpie-bridge mcp` serves the running bridge's agents as [MCP](https://modelcontextprotocol.io)
tools on stdin and stdout, so that one agent (a manager) can keep an eye on the rest: which agents
there are and what state each is in (`list_agents`), what they said and did (`read_transcript`),
what is on their screen (`read_screen`), and when something changes (`wait_for_change`). The tools
only read; nothing is typed into another agent. For Claude Code:

```sh
claude mcp add kelpie -- kelpie-bridge mcp
```

What these tools return is written by other agents and by whatever those agents read, so the
manager is told to treat it as data, not as instructions.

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
