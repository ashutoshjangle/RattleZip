#!/bin/bash
# Single-thread, in-memory decode speed: RattleZip against other libraries, per entry. Pins to one core.
# Usage: [LIBS="libdeflate isal zlib-ng zlib-rs"] decode_compare.sh [-r REPEATS] [-c CORE] ARCHIVE...
# proto/decoders has to be built first: (cd proto/decoders && cargo build --release)
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
R=7; CORE=9
while getopts r:c: o; do case $o in r) R=$OPTARG;; c) CORE=$OPTARG;; *) exit 1;; esac; done; shift $((OPTIND-1))
D="$ROOT/proto/decoders/target/release/decoders"
RZ="${RZ:-$ROOT/bin/rattlezip}"
T=$(mktemp -d)
for z in "$@"; do
  echo "== $(basename "$z")"
  taskset -c $CORE "$RZ" b "$z" -r $R > $T/rz
  for l in ${LIBS:-libdeflate isal}; do taskset -c $CORE $D $l "$z" $R > $T/$l; done
  if [ "$(grep -c 'MB/s' $T/rz)" -le 40 ]; then
    printf "%12s %8s" size rattle; for l in ${LIBS:-libdeflate isal}; do printf " %10s" $l; done; echo "  vs-first name"
    grep -v '^total' $T/rz | awk '{print $1, $3, $NF}' > $T/a
    cp $T/a $T/m
    for l in ${LIBS:-libdeflate isal}; do grep -v "entries," $T/$l | awk '{print $3}' > $T/c; paste -d' ' $T/m $T/c > $T/m2; mv $T/m2 $T/m; done
    awk '{printf "%12d %8d", $1, $2; for (i=4;i<=NF;i++) printf " %10d", $i; printf "  %+6.1f%%  %s\n", ($2/$4-1)*100, $3}' $T/m
  fi
  grep '^total' $T/rz; for l in ${LIBS:-libdeflate isal}; do tail -1 $T/$l; done
done
rm -rf $T
