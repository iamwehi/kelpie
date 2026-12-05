#!/bin/sh
# Starts herdr and kelpie-bridge as user "dev", then sshd in the foreground.
set -eu
ssh-keygen -A >/dev/null
su dev -s /bin/sh -c "
    herdr server >/tmp/herdr.log 2>&1 &
    [ -e ~/.config/kelpie/config.toml ] || kelpie-bridge init --label '${HOST_LABEL:-linuxbox}'
    kelpie-bridge run >/tmp/bridge.log 2>&1 &
"
exec /usr/sbin/sshd -D -e -p "${SSH_PORT:-2222}" -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no
