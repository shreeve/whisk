#!/bin/zsh
# Time Whisk against rsync: scripts/bench.zsh [HOST]
#
# Without HOST, both copies stay on this disk. With it, they go to and from a
# new folder in that computer's home folder. ROUNDS (3) runs alternate, and
# the median counts. MB (2000) sizes the large files, FILES (60000) the small
# ones. WHISK and RSYNC name other programs than target/release/whisk and rsync.
emulate -L zsh
set -euo pipefail
zmodload zsh/datetime
cd "${0:A:h:h}"
host=${1:-} rounds=${ROUNDS:-3} mb=${MB:-2000} files=${FILES:-60000} rsync=${RSYNC:-rsync}
whisk=${WHISK:-$PWD/target/release/whisk}
here=$(mktemp -d "${TMPDIR:-/tmp}/whisk-bench.XXXXXXXX") here=${here:A}
there=whisk-bench-$$ far=
[[ -n "$host" ]] && far=$host: || there=$here/there
on() { if [[ -n "$host" ]]; then ssh "$host" "$@"; else sh -c "$*"; fi }
trap 'on "rm -rf $there"; rm -rf "$here"' EXIT INT TERM
on "mkdir $there"

small=$here/small large=$here/large
mkdir $small $large
python3 - $small $files <<'P'
import os, sys
root, count = sys.argv[1], int(sys.argv[2])
for i in range(count):
    d = f"{root}/{i // 2500}/{i // 50 % 50}"
    if i % 50 == 0: os.makedirs(d, exist_ok=True)
    with open(f"{d}/{i}.txt", "wb") as f: f.write(os.urandom(200 + i * 7919 % 12000))
P
for n in 1 2 3 4; do dd if=/dev/urandom of=$large/$n bs=1000000 count=$((mb / 4)) 2>/dev/null; done

timed() { local t=$EPOCHREALTIME; "$@" >/dev/null; REPLY=$((EPOCHREALTIME - t)) }
median() { print -l "$@" | sort -n | sed -n "$((($# + 1) / 2))p" }
report() { printf '%-34s %8.2f s %8.2f s %6.1fx\n' "$1" $2 $3 $(($3 / $2)) }
printf '%-34s %10s %10s\n' '' whisk rsync
for set in small large; do
  typeset -A w r
  for n in {1..$rounds}; do
    for way in ${host:+out} ${host:+back} ${${host:-here}/$host/}; do
      [[ -n "$way" ]] || continue
      if [[ $way == back ]]; then from=$far$there/data-$set to=$here/back; else from=$here/$set to=$far$there/$set; fi
      [[ $way == back ]] && on "test -d $there/data-$set || mv $there/$set.w $there/data-$set"
      for step in first again; do
        order=(whisk rsync); ((n % 2)) || order=(rsync whisk)
        for tool in $order; do
          if [[ $tool == whisk ]]; then
            [[ $step == first ]] && make=($whisk -q $from $to.w) || make=($whisk sync -q $from $to.w)
            timed $make; w[$way-$step]+=" $REPLY"
          else
            timed $rsync -a $from/ $to.r/; r[$way-$step]+=" $REPLY"
          fi
        done
      done
      if [[ $way == back ]]; then
        diff -rq $here/$set $to.w; rm -rf $to.w $to.r
      else
        [[ -n "$host" ]] || diff -rq $here/$set $to.w
        if [[ -n "$host" && $n == 1 ]]; then on "mv $there/$set.w $there/data-$set; rm -rf $there/$set.r"
        else on "rm -rf $there/$set.w $there/$set.r"; fi
      fi
    done
  done
  for way in out back here; do for step in first again; do
    [[ -n "${w[$way-$step]:-}" ]] || continue
    report "$set $way $step" $(median ${=w[$way-$step]}) $(median ${=r[$way-$step]})
  done; done
  unset w r
done
