# Test host

A Linux container with OpenSSH, herdr and kelpie-bridge, to try Kelpie with more than one
machine (or to try it at all without installing anything on a real one).

```sh
podman build -f tools/test-host/Containerfile -t kelpie-test-host .
podman run -d --name kelpie-host -e SSH_PORT=2222 -p 127.0.0.1:2222:2222 kelpie-test-host
podman exec -it -u dev kelpie-host kelpie-bridge pair --user dev --host <address the phone uses> --port 2222
```

The SSH port inside the container must equal the published port, because `pair` puts the port
it probes into the pairing code. From the Android emulator, the host machine is `10.0.2.2`.

To have an agent to look at, start the demo agent in a herdr pane:

```sh
podman exec -u dev kelpie-host herdr workspace create --label demo
podman exec -u dev kelpie-host herdr pane run <pane id> kelpie-demo-agent   # pane id from: herdr pane list
```

Or start one from the app with "+": the container has a stand-in `claude` (not the real one; it
only echoes, asks a yes/no question when a message contains "ask", and Claude Code's
multiple-choice questions when it contains "question"; it keeps a Claude-style transcript, so the
app shows its conversation as messages). Other agents are not
installed, so starting them reports that they did not start.
