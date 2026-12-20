# Fixed command, executed by the remote /bin/sh. Only the binary travels here.
set -eu
cd "$HOME"
# The pinned PairSync connection gets a private peer. Never change a
# standalone Whisk installation just to service an app-bundled client.
dir="$HOME/.local/bin"
case "$1" in pairsync/*) dir="$HOME/.local/lib/$1";; esac
bin="$dir/whisk"
compatible() {
    [ "$("$2" --whisk-protocol </dev/null 2>/dev/null)" = WHISK-8 ] || return 1
    case "$1" in
        pairsync/*/stage-*) [ "$("$2" --whisk-stage-protocol </dev/null 2>/dev/null)" = "$1" ];;
        *) return 0;;
    esac
}
if [ -L "$bin" ] || [ -e "$bin" ]; then
    if [ -x "$bin" ] && compatible "$1" "$bin"; then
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
original_mask=$(umask)
umask 077
mkdir -p "$dir"
tmp=$(mktemp "$dir/.whisk-install.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
head -c "$size" > "$tmp"
[ "$(wc -c < "$tmp")" -eq "$size" ]
chmod 700 "$tmp"
if ! compatible "$1" "$tmp"; then
    echo "whisk: incompatible helper" >&2
    exit 1
fi
mv -f "$tmp" "$bin"
trap - EXIT
umask "$original_mask"
exec "$bin" --whisk-peer
