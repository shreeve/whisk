#!/bin/zsh
# Usage: scripts/bench.zsh readers|compress|backup [workers...]
emulate -L zsh
set -euo pipefail
mode=${1:-}
case $mode in
  readers|compress|backup) shift ;;
  *) print -u2 'Usage: scripts/bench.zsh readers|compress|backup [workers...]'; exit 1 ;;
esac
: "${PTAR_TREE:?Set PTAR_TREE to a directory relative to PTAR_BASE}"
base=${PTAR_BASE:-$PWD}
tree=$PTAR_TREE
batch=${PTAR_BATCH:-32}
level=${PTAR_LEVEL:-2}
[[ $level == [1-9] ]] || { print -u2 'Use a zstd level from 1 to 9.'; exit 1; }
[[ $tree != /* && "/$tree/" != */../* && -d "$base/$tree" ]] || {
  print -u2 'Choose an existing relative directory without ..'; exit 1
}
source_dir="$base/$tree"
root=${0:A:h:h}
bin=$root/target/release/examples
if [[ $mode == backup ]]; then
  (( $# <= 1 )) || { print -u2 'Choose one worker count per backup.'; exit 1; }
  : "${PTAR_DISK:?Set PTAR_DISK to an existing output directory}"
  disk=$PTAR_DISK
  [[ -d $disk ]] || { print -u2 "Missing destination: $disk"; exit 1; }
  if [[ ${source_dir:A} == / || "${disk:A}/" == "${source_dir:A}/"* ]]; then
    print -u2 'Choose a destination outside the source tree.'; exit 1
  fi
fi

cargo build --locked --release --examples --manifest-path "$root/Cargo.toml" --target-dir "$root/target"
keepawake=()
if [[ -x /usr/bin/caffeinate ]]; then keepawake=(/usr/bin/caffeinate -i); fi
case $mode in
  readers|compress)
    if (( ! $# )); then set -- 1 4 8; fi
    for j in "$@"; do
      print -u2 "== $mode  jobs=$j  batch=$batch  source=$source_dir =="
      if [[ $mode == readers ]]; then
        time "${keepawake[@]}" "$bin/ptar" -j "$j" --batch "$batch" -C "$base" "$tree" > /dev/null
      else
        time "${keepawake[@]}" "$bin/ptar" -j "$j" --batch "$batch" -C "$base" "$tree" \
          | zstd "-$level" -T0 -c > /dev/null
      fi
    done ;;
  backup)
    j=${1:-8}
    dest=$(mktemp -d "$disk/whisk.XXXXXXXX")
    file="$dest/backup.tar.zst"
    print -u2 "Destination: $file"
    time "${keepawake[@]}" "$bin/ptar" -j "$j" --batch "$batch" -C "$base" "$tree" \
      | zstd "-$level" -T0 -c | "$bin/ring" -b 1m -m 2g -p > "$file.partial"
    print -u2 'Checking zstd integrity and listing the archive outside the timer.'
    zstd -t "$file.partial"
    zstd -dc "$file.partial" | /usr/bin/tar -tf - > /dev/null
    mv "$file.partial" "$file"
    print -r -- "Checked archive: $file" ;;
esac
