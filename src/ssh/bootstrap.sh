# Fixed command, executed by the remote /bin/sh. Only the binary travels here.
set -eu
cd "$HOME"
dir="$HOME/.local/bin"
bin="$dir/whisk"
if [ -L "$bin" ] || [ -e "$bin" ]; then
    if [ -x "$bin" ] && [ "$("$bin" --whisk-protocol </dev/null 2>/dev/null)" = WHISK-7 ]; then
        # Protocol 7 includes senders that abort on named pipes.
        # Only refresh private installs on matching machines. Keep managed links.
        case "$("$bin" --version </dev/null 2>/dev/null || :)" in
            "whisk 0.2.0"|"whisk 0.2.1") ;;
            *) exec "$bin" --whisk-peer ;;
        esac
        if [ -L "$bin" ] ||
           [ "$(uname -sm)" != "${1:-}" ] || [ -z "$(find "$bin" -type f -perm 0700 -print)" ]; then
            exec "$bin" --whisk-peer
        fi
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
original_mask=$(umask)
umask 077
mkdir -p "$dir"
tmp=$(mktemp "$dir/.whisk-install.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
head -c "$size" > "$tmp"
[ "$(wc -c < "$tmp")" -eq "$size" ]
chmod 700 "$tmp"
if [ "$("$tmp" --whisk-protocol </dev/null)" != WHISK-7 ]; then
    echo "whisk: incompatible helper" >&2
    exit 1
fi
mv -f "$tmp" "$bin"
trap - EXIT
umask "$original_mask"
exec "$bin" --whisk-peer
