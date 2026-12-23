# Fixed command, run by /bin/sh on the other computer. $1 names this exact
# version of Whisk, such as whisk/1.2.3/engine-4. This shell receives nothing
# but the binary, if it has none.
set -eu
cd "$HOME"
lib="$HOME/.local/lib"
dir="$lib/$1"
compatible() {
    [ -x "$2" ] && [ "$("$2" --whisk-engine-protocol </dev/null 2>/dev/null)" = "$1" ]
}
for bin in "$dir/whisk" "$HOME/.local/bin/whisk"; do
    if compatible "$1" "$bin"; then exec "$bin" --whisk-engine; fi
done
echo "INSTALL $(uname -s) $(uname -m)"
IFS= read -r size
case "$size" in ""|*[!0-9]*) exit 1;; esac
mask=$(umask)
umask 077
mkdir -p "$dir"
tmp=$(mktemp "$dir/.whisk-install.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
head -c "$size" > "$tmp"
[ "$(wc -c < "$tmp")" -eq "$size" ]
chmod 700 "$tmp"
if ! compatible "$1" "$tmp"; then
    echo "whisk: the helper does not run on this computer" >&2
    exit 1
fi
mv -f "$tmp" "$dir/whisk"
trap - EXIT
# Remove helpers of other versions that were installed over a month ago. A
# version that is still in use installs its helper again.
find "$lib/whisk" -type f -name whisk -mtime +30 ! -path "$dir/whisk" -exec rm -f {} + 2>/dev/null || true
umask "$mask"
exec "$dir/whisk" --whisk-engine
