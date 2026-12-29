#!/bin/bash
# Phase times of rattlezip, best of N, for extracting and testing. Usage: phases.sh [-n N] [-j THREADS] [-b BINARY] NAME...
N=5; J=""; B="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/bin/rattlezip"; O=/dev/shm/rz/phases_out
while getopts n:j:b: o; do case $o in n) N=$OPTARG;; j) J="-j $OPTARG";; b) B=$OPTARG;; *) exit 1;; esac; done; shift $((OPTIND-1))
[ $# -eq 0 ] && set -- silesia_zip9 toolchain_zip6 mixed_zip6 enwik9_orig rattle_src_zip6 many_small_zip64
for z in "$@"; do
  for i in $(seq $N); do rm -rf $O; $B x /dev/shm/rz/zips/$z.zip -o $O $J -v 2>&1 | awk '{s+=$2; a[$1]=$2/1000} END{printf "%.1f dir %.1f plan %.1f entries %.1f finish %.1f\n", s/1000, a["directory"], a["plan"], a["entries"], a["finish"]}'; done | sort -n | head -1 | awk -v z=$z '{printf "%-18s x %6.1f ms (%s %s, %s %s, %s %s, %s %s)", z, $1, $2,$3,$4,$5,$6,$7,$8,$9}'
  for i in $(seq $N); do $B t /dev/shm/rz/zips/$z.zip $J -v 2>&1 | awk '{s+=$2} END{printf "%.1f\n", s/1000}'; done | sort -n | head -1 | awk '{printf "   t %6.1f ms\n", $1}'
done; rm -rf $O
