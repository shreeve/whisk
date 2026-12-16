#!/bin/zsh
# Compare worker counts, then restore through zstd, ring, and system tar.
emulate -L zsh
set -euo pipefail
cd "${0:A:h:h}"
cargo build --locked --release --bin whisk --examples --target-dir target
bin=$PWD/target/release/examples

tmp=$(mktemp -d "${TMPDIR:-/tmp}/whisk-check.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
mkdir -p "$tmp/tree/empty" "$tmp/out"
printf 'four readers\n' > "$tmp/tree/a file"
printf 'hidden\n' > "$tmp/tree/.hidden"
ln "$tmp/tree/a file" "$tmp/tree/z hardlink"
ln -s 'a file' "$tmp/tree/link"
long=$(printf '%0120d' 0)
printf 'long path\n' > "$tmp/tree/$long"
printf 'unicode\n' > "$tmp/tree/"$'café\nnotes'
dd if=/dev/zero of="$tmp/tree/data" bs=65536 count=145 2>/dev/null

for j in 1 4; do
  "$bin/ptar" -j "$j" --batch 1 -C "$tmp" tree > "$tmp/$j.tar"
done
cmp "$tmp/1.tar" "$tmp/4.tar"
zstd -1 -T0 -c < "$tmp/4.tar" | "$bin/ring" -m 16m -b 1m > "$tmp/check.zst"
zstd -t "$tmp/check.zst"
zstd -dc "$tmp/check.zst" | /usr/bin/tar -tf - > /dev/null
zstd -dc "$tmp/check.zst" | /usr/bin/tar -xpf - -C "$tmp/out"
diff -r "$tmp/tree" "$tmp/out/tree"
[[ "$tmp/out/tree/a file" -ef "$tmp/out/tree/z hardlink" ]]
[[ -L "$tmp/out/tree/link" && $(readlink "$tmp/out/tree/link") == 'a file' ]]
[[ -d "$tmp/out/tree/empty" ]]

# Exercise block recycling and the final partial write without compression.
"$bin/ring" -m 2m -b 1m < "$tmp/4.tar" > "$tmp/relay.tar"
cmp "$tmp/4.tar" "$tmp/relay.tar"
# The copy engine must work without any executables on PATH.
PATH='' "$PWD/target/release/whisk" -q "$tmp/tree" "$tmp/local"
diff -r "$tmp/tree" "$tmp/local"
[[ "$tmp/local/a file" -ef "$tmp/local/z hardlink" ]]
[[ -L "$tmp/local/link" && -d "$tmp/local/empty" ]]
echo 'PASS: identical tar streams, compressed restore, buffered relay, and native copy.'
