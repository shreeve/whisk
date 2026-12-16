# Fixed command, executed by the remote /bin/sh. Only the binary travels here.
set -eu
cd "$HOME"
dir="$HOME/.local/bin"
bin="$dir/whisk"
if [ -L "$bin" ] || [ -e "$bin" ]; then
    if [ -x "$bin" ] && [ "$("$bin" --whisk-protocol </dev/null 2>/dev/null)" = WHISK-2 ]; then
        exec "$bin" --whisk-peer
    fi
    # Never replace a symlink, a directory or an unrelated command.
    if [ -L "$bin" ] || [ ! -f "$bin" ] || ! "$bin" --version </dev/null 2>/dev/null | grep -q "^whisk [0-9]"; then
        echo "whisk: refusing to replace $bin" >&2
        exit 1
    fi
fi
echo "INSTALL $(uname -s) $(uname -m)"
IFS= read -r size
case "$size" in ""|*[!0-9]*) exit 1;; esac
umask 077
mkdir -p "$dir"
tmp=$(mktemp "$dir/.whisk-install.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
head -c "$size" > "$tmp"
[ "$(wc -c < "$tmp")" -eq "$size" ]
chmod 700 "$tmp"
if [ "$("$tmp" --whisk-protocol </dev/null)" != WHISK-2 ]; then
    echo "whisk: incompatible helper" >&2
    exit 1
fi
mv -f "$tmp" "$bin"
trap - EXIT
exec "$bin" --whisk-peer
