#!/bin/bash
# Run all tests against a private loopback-only SSH server. Optional arguments
# (e.g. --filter RemoteTests) are forwarded to swift test.
set -euo pipefail

cd "$(dirname "$0")/.."
source Scripts/build-whisk.sh
dir=$(mktemp -d /tmp/whisk-sshd.XXXXXXXX)
server=""
cleanup() {
    if [[ -n "$server" ]]; then
        /usr/bin/ssh -F "$dir/ssh_config" -o "ControlPath=/tmp/whisk-$(id -u)/%C" \
            -O exit whisk-test >/dev/null 2>&1 || true
        kill "$server" 2>/dev/null || true
        wait "$server" 2>/dev/null || true
    fi
    rm -r "$dir"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP PIPE

ssh-keygen -q -t ed25519 -N '' -f "$dir/host_key"
ssh-keygen -q -t ed25519 -N '' -f "$dir/client_key"
cp "$dir/client_key.pub" "$dir/authorized_keys"
mkdir -p "$dir/home/subfolder" "$dir/engine-home"
mkdir "$dir/forbidden"
# Whisk moves files itself. Starting one of these fails the run.
for tool in rsync sftp; do
    cat > "$dir/forbidden/$tool" <<EOF
#!/bin/sh
echo "$tool" >> "$dir/unexpected-tool"
exit 70
EOF
    chmod 700 "$dir/forbidden/$tool"
done

# Keep the listener as a child so cleanup never has to trust a stale pid file.
for attempt in 1 2 3 4 5; do
    port=$((20000 + RANDOM % 10000))
    cat > "$dir/sshd_config" <<EOF
ListenAddress 127.0.0.1
Port $port
HostKey $dir/host_key
AuthorizedKeysFile $dir/authorized_keys
PasswordAuthentication no
KbdInteractiveAuthentication no
StrictModes no
AllowUsers $(id -un)
ForceCommand export HOME="$dir/engine-home" PATH="$dir/forbidden:\$PATH"; cd "$dir/home" && { if test -f "$dir/delay"; then /bin/sleep 0.8; fi; exec /bin/sh -c "\$SSH_ORIGINAL_COMMAND"; }
PidFile $dir/sshd.pid
EOF
    /usr/sbin/sshd -D -f "$dir/sshd_config" -E "$dir/sshd.log" &
    server=$!
    for _ in {1..50}; do
        if [[ -s "$dir/sshd.pid" ]] || ! kill -0 "$server" 2>/dev/null; then break; fi
        sleep 0.02
    done
    if kill -0 "$server" 2>/dev/null && [[ -s "$dir/sshd.pid" ]]; then break; fi
    kill "$server" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
    server=""
done
if [[ -z "$server" ]]; then cat "$dir/sshd.log" >&2; exit 1; fi

echo "[127.0.0.1]:$port $(cat "$dir/host_key.pub")" > "$dir/known_hosts"
echo "[localhost]:$port $(cat "$dir/host_key.pub")" >> "$dir/known_hosts"
echo "[localhost]:$port $(cat "$dir/client_key.pub")" > "$dir/changed_hosts"
cat > "$dir/ssh_config" <<EOF
Host whisk-test
  HostName 127.0.0.1
  IdentityFile $dir/client_key
Host whisk-test-unknown
  UserKnownHostsFile /dev/null
Host whisk-test-changed
  UserKnownHostsFile $dir/changed_hosts
Host whisk-test-*
  # Keep these negative checks off the authenticated control socket.
  HostName localhost
  AddressFamily inet
  IdentityFile none
  IdentityAgent none
Host whisk-test whisk-test-*
  Port $port
  User $(id -un)
  IdentitiesOnly yes
  StrictHostKeyChecking yes
  GlobalKnownHostsFile /dev/null
  UserKnownHostsFile $dir/known_hosts
  LogLevel ERROR
EOF

PATH="$dir/forbidden:$PATH" WHISK_TEST_ENGINE="$helper" WHISK_TEST_HOST=whisk-test WHISK_TEST_SSH_CONFIG="$dir/ssh_config" \
    WHISK_TEST_HOME="$dir/home" swift test -Xswiftc "-D$whisk_stamp" "$@"
if [[ -e "$dir/unexpected-tool" ]]; then
    echo "Unexpected transfer subprocess:" >&2
    cat "$dir/unexpected-tool" >&2
    exit 1
fi
